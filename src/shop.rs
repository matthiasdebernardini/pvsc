//! Trip 1, the PCSV list: the smallest shopping list that covers the planned
//! meals from the trip's date to the next trip.
//!
//! Demand is every planned meal in that window: each dish's `NEEDS` times the
//! people eating. Supply is what is in stock on the trip's day, leftovers
//! included: a lot serves a meal only while it is in the kitchen and in date
//! on the meal's date. `allocate` gives stock to needs as a maximum flow in
//! servings: named needs first, then "any ingredient of a slot" needs, meals
//! in date order, lots due first, and a later need may take a lot an earlier
//! need can replace with another. A named need takes only bought lots of its
//! ingredient, never a leftover that provides it.
//!
//! The same allocation over every planned meal, each judged on its own date,
//! is kept in the graph as `(Meal)-[:PLANS_TO_USE {servings, slot, need}]->(Lot)`
//! (`reserve`), rewritten after every command that changes stock or plans,
//! from that command's day on; there the meals of an earlier trip's window
//! (`window_end`) come before a later one's. A need `pvsc swap --use`
//! swapped (`(Meal)-[:SWAP {need}]->(Lot)`) takes that lot first, first in
//! its window, while the lot can serve the meal and fits as a slot need would.
//! A lot that changes place on first use (a Pantry can opens, a Freezer lot
//! thaws) serves only the meals inside its open window (`open_until`).
//!
//! What stock leaves uncovered is bought in whole packs at the trip's store,
//! each pack its own lot, counted per open window (`open_windows`): fewest
//! lines, then lowest cost, then fewest packs. A meal with a need the trip
//! cannot buy is `unstocked`: nothing is bought for it. A named need buys its
//! ingredient. A slot need may take any ingredient of its slot that fits the
//! diet, the dislikes, what the person is bored of, and the dish's minutes;
//! an exact search (bounded) picks them, joining a line already on the list
//! when it can, and on ties prefers what is liked, on sale, and strongly
//! paired with the rest of the plan. A disliked ingredient, or one the diet
//! leaves out, is never bought, even for a dish that names it. Every list
//! shows what the same lines cost at the premium store, and the week's
//! budget.
//!
//! With nothing planned in the window, the list falls back to the video's
//! slot targets (2 proteins, 2 carbs, 3 vegetables, 2 sauces), less what is
//! in stock until the next trip: strongly paired ingredients first, then on
//! sale, then cheapest.
//!
//! Trip 2, the weekend list, answers three questions first and then builds
//! the same list over the meals from the trip to the first shop day after
//! Sunday, so it never shops for one recipe alone. What is on this weekend:
//! a busy weekend day keeps no high-effort meal (each becomes an everyday
//! dish). The one meal to look forward to: the fun dish, planned on a free
//! weekend day unless it is already. What must be used up: the lots due
//! before the next trip, with the planned meals that take them. A line is
//! overlap only when it feeds the fun dish and a planned meal after it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Value as Json, json};

use crate::catalog::{STORES, slug};
use crate::error::{Error, Result};
use crate::kitchen::{self, LOT_INGREDIENT, NewLot, store_name};
use crate::learning;
use crate::plan::{self, TIME_ORDER};
use crate::profile::{self, DAYS, PERSON, Profile, Weights};
use crate::store::{Row, Store};

/// Distinct ingredients per slot a trip with nothing planned aims for.
pub const TARGETS: &[(&str, usize)] =
    &[("protein", 2), ("carb", 2), ("vegetable", 3), ("sauce", 2)];

/// Search nodes per slot before the search keeps the best list found so far.
pub const SEARCH_LIMIT: usize = 200_000;

/// The order lines are listed in.
const SLOT_ORDER: &[&str] = &["protein", "carb", "vegetable", "sauce", "seasoning"];

const EPS: f64 = 1e-9;

/// The premium store: the one every list prices the same lines at.
fn premium_store() -> &'static str {
    STORES
        .iter()
        .find(|(_, tier)| *tier == "premium")
        .map(|(s, _)| *s)
        .unwrap_or("Whole Foods")
}

fn slot_rank(slot: &str) -> usize {
    SLOT_ORDER
        .iter()
        .position(|s| *s == slot)
        .unwrap_or(SLOT_ORDER.len())
}

fn to_cents(dollars: f64) -> i64 {
    (dollars * 100.0).round() as i64
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

fn packs_for(servings: f64, pack: f64) -> i64 {
    if servings <= EPS || pack <= 0.0 {
        0
    } else {
        (servings / pack - EPS).ceil() as i64
    }
}

fn text(row: &Row, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

/// `date` plus `n` days, as `YYYY-MM-DD`.
fn add_days(date: &str, n: i64) -> String {
    let z = plan::day_number(date) + n;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The last day a lot that changes place on its first use stays good for
/// meals, when the first meal that takes it is on `first` and the
/// allocation runs on `today`: an unopened Pantry or Ferments jar or can
/// opens into the Fridge at that meal and keeps its fridge days from then;
/// a Freezer lot thaws the day before that meal (not before `today`) and
/// keeps its fridge days from the thaw. `None` for any other lot: its
/// use-by is its limit.
fn open_until(lot: &Lot, first: &str, today: &str) -> Option<String> {
    let days = lot.fridge_days?;
    match lot.location.as_str() {
        "Freezer" => Some(add_days(&thaw_day(first, today), days)),
        "Pantry" | "Ferments" if lot.kind == "bought" && !lot.opened => Some(add_days(first, days)),
        _ => None,
    }
}

/// The day a frozen lot for a meal on `first` thaws: the day before, but
/// not before `today`.
fn thaw_day(first: &str, today: &str) -> String {
    add_days(first, -1).max(today.to_string())
}

fn num(row: &Row, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(0.0)
}

/// One need of one planned meal, servings for the whole household (and, for
/// an ingredient the dish's own leftover is made from, the leftover's).
#[derive(Debug, Clone)]
pub(crate) struct Need {
    pub(crate) meal: usize,
    pub(crate) slot: String,
    /// `None`: any ingredient of the slot.
    pub(crate) ingredient: Option<String>,
    pub(crate) servings: f64,
    /// The dish's minutes: an ingredient for a slot need must fit in them.
    pub(crate) minutes: i64,
    /// Days from the trip to the meal.
    pub(crate) days: i64,
    /// A named ingredient the diet leaves out: never taken nor bought.
    pub(crate) off_diet: bool,
    /// The trip the meal is shopped for, as the day of the trip after it:
    /// needs of an earlier trip's meals come first. Empty within one list.
    pub(crate) window: String,
    /// The lot `pvsc swap --use` put in this need's place (`(Meal)-[:SWAP {need}]->(Lot)`):
    /// while it can serve the meal and fits as a slot need would (diet,
    /// dislikes, minutes, bored-of), the need takes that lot first, and
    /// before the other needs of its window; then what else fits it.
    pub(crate) pin: Option<String>,
}

impl Need {
    /// The need as the graph names it: the ingredient, or `any <slot>`.
    fn label(&self) -> String {
        self.ingredient
            .clone()
            .unwrap_or_else(|| format!("any {}", self.slot))
    }
}

/// A lot in stock.
#[derive(Debug, Clone)]
pub(crate) struct Lot {
    pub(crate) id: String,
    /// `bought` or `leftover`.
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) ingredient: String,
    pub(crate) slot: String,
    pub(crate) use_by: String,
    /// The day it came into the kitchen: bought or made.
    pub(crate) since: String,
    pub(crate) left: f64,
    pub(crate) minutes: i64,
    /// Fits the diet and the dislikes (down a leftover's `MADE_FROM` chain),
    /// so a slot need may take it.
    pub(crate) allowed: bool,
    /// The last day the person is bored of its ingredient: a slot need of a
    /// meal on or before it does not take the lot. The latest over every
    /// ingredient down a leftover's `MADE_FROM` chain.
    pub(crate) bored_until: Option<String>,
    /// Where it is kept now.
    pub(crate) location: String,
    /// A meal already opened it.
    pub(crate) opened: bool,
    /// Days it keeps in the Fridge once opened or thawed; `None` when it
    /// does not keep there.
    pub(crate) fridge_days: Option<i64>,
}

/// A store's product for one ingredient.
#[derive(Debug, Clone)]
struct Product {
    ingredient: String,
    slot: String,
    minutes: i64,
    id: String,
    brand: String,
    unit: String,
    pack: f64,
    cents: i64,
    on_sale: bool,
    /// Fits the diet, the dislikes and is not something the person is bored of.
    allowed: bool,
    /// The person dislikes it: never bought, not even for a dish naming it.
    disliked: bool,
    /// Liking over the person's mean rating, in thousandths (0 when unrated).
    lift: i64,
    links: Vec<String>,
    /// Where it is kept at home and for how many days.
    home: String,
    home_days: i64,
    /// Days it keeps frozen; `None` when it does not freeze.
    freezer_days: Option<i64>,
    /// Days it keeps in the Fridge once opened or thawed; `None` when it
    /// does not keep there.
    fridge_days: Option<i64>,
}

/// Where a purchase keeps until a meal `days` after the trip.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Keep {
    Home,
    Freezer,
    /// It spoils before the meal at home and does not freeze for that long.
    Spoils,
}

impl Product {
    fn keep(&self, days: i64) -> Keep {
        if days <= self.home_days {
            Keep::Home
        } else if self.freezer_days.is_some_and(|f| days <= f) {
            Keep::Freezer
        } else {
            Keep::Spoils
        }
    }
}

/// The ISO day of the week of `date` (`YYYY-MM-DD`): 1 for Monday to 7 for
/// Sunday. Day 0 of `plan::day_number` (0000-03-01) was a Wednesday.
pub(crate) fn day_of_week(date: &str) -> i64 {
    (plan::day_number(date) + 2).rem_euclid(7) + 1
}

/// The day of the next trip after `date`: the next of the profile's shop
/// days, a week later when it has none.
pub fn next_trip(date: &str, shop_days: &[String]) -> String {
    let dow = day_of_week(date);
    let gap = (1..=7i64)
        .find(|n| {
            shop_days
                .iter()
                .any(|d| d == DAYS[((dow - 1 + n) % 7) as usize])
        })
        .unwrap_or(7);
    add_days(date, gap)
}

/// The trip's store: the one given, else the premium store when a home meal
/// the trip buys for is in a premium week (the trip's own week when it buys
/// for none), else the profile's.
pub(crate) fn trip_store(
    store: &mut Store,
    date: &str,
    meals: &[Row],
    given: Option<&str>,
    w: &Weights,
) -> Result<&'static str> {
    if let Some(s) = given {
        return store_name(s);
    }
    let home: Vec<&str> = meals
        .iter()
        .filter(|m| m["out"] != true)
        .filter_map(|m| m["date"].as_str())
        .collect();
    let dates = if home.is_empty() { vec![date] } else { home };
    let premium = store.scalar(
        "UNWIND $dates AS d
         OPTIONAL MATCH (w:Week {start: date.truncate('week', date(d))})
         RETURN count(CASE WHEN w.mode = 'premium' THEN 1 END) > 0",
        json!({"dates": dates}),
    )?;
    if premium == true {
        Ok(premium_store())
    } else {
        store_name(&w.store)
    }
}

/// The planned meals from `from` up to (not including) `to` (every planned
/// meal when both are absent), in order, with one row per need (none for a
/// meal out).
fn demand(
    store: &mut Store,
    from: Option<&str>,
    to: Option<&str>,
    w: &Weights,
) -> Result<(Vec<Row>, Vec<Need>)> {
    let people = w.servings;
    let rows = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}})
             WHERE ($from IS NULL OR m.date >= date($from)) AND ($to IS NULL OR m.date < date($to))
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             OPTIONAL MATCH (d)-[r:NEEDS]->(x)
             RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, coalesce(m.out, false) AS out,
                    d.name AS dish, d.minutes AS minutes, r.slot AS slot,
                    CASE WHEN x:Slot THEN null ELSE x.name END AS ingredient, r.servings AS servings,
                    CASE WHEN x:Slot THEN 0.0 WHEN x.name IN coalesce(d.leftover_from, []) THEN d.leftover_servings ELSE 0.0 END AS extra,
                    CASE WHEN x:Slot THEN false ELSE coalesce(x.animal IN $excluded, false) END AS off_diet,
                    CASE WHEN $from IS NULL THEN 0 ELSE duration.inDays(date($from), m.date).days END AS days,
                    head([(m)-[s:SWAP]->(p:Lot) WHERE s.need = CASE WHEN x:Slot THEN 'any ' + r.slot ELSE x.name END | p.id]) AS pin
             ORDER BY date, {TIME_ORDER}, meal, slot, ingredient"
        ),
        json!({"from": from, "to": to, "excluded": w.excluded}),
    )?;
    let mut meals: Vec<Row> = Vec::new();
    let mut needs = Vec::new();
    for r in rows {
        if meals.last().is_none_or(|m| m["meal"] != r["meal"]) {
            let mut meal = Row::new();
            for k in ["meal", "date", "time", "dish", "out"] {
                meal.insert(k.into(), r[k].clone());
            }
            meals.push(meal);
        }
        if r["slot"].is_string() {
            needs.push(Need {
                meal: meals.len() - 1,
                slot: text(&r, "slot"),
                ingredient: r["ingredient"].as_str().map(str::to_string),
                servings: num(&r, "servings") * people + num(&r, "extra"),
                minutes: r["minutes"].as_i64().unwrap_or(0),
                days: r["days"].as_i64().unwrap_or(0),
                off_diet: r["off_diet"] == true,
                window: String::new(),
                pin: r["pin"].as_str().map(str::to_string),
            });
        }
    }
    Ok((meals, needs))
}

/// Every lot with servings left, due first first; with `on`, only those in
/// the kitchen and in date on that day.
pub(crate) fn stock(store: &mut Store, on: Option<&str>, w: &Weights) -> Result<Vec<Lot>> {
    let rows = store.rows(
        &format!(
            "MATCH (l:Lot)-[:IN]->(loc:Location), {LOT_INGREDIENT}
             WHERE l.servings_left > 0
               AND ($on IS NULL OR (l.use_by >= date($on) AND coalesce(l.bought, l.made) <= date($on)))
             RETURN l.id AS lot, l.kind AS kind, coalesce(l.name, i.name) AS name, i.name AS ingredient, coalesce(l.slot, i.slot) AS slot,
                    toString(l.use_by) AS use_by, toString(coalesce(l.bought, l.made)) AS since,
                    l.servings_left AS left, coalesce(l.minutes, i.minutes) AS minutes,
                    NOT i.animal IN $excluded
                    AND NOT EXISTS {{ MATCH (l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }}
                    AND NOT EXISTS {{ MATCH (l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person {{name: $person}}) }} AS allowed,
                    [(l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[b:BORED_OF]-(:Person {{name: $person}}) | toString(b.until)] AS bored,
                    loc.name AS location, l.opened IS NOT NULL AS opened,
                    CASE WHEN l.kind = 'leftover' THEN $leftover_days ELSE i.fridge_days END AS fridge_days
             ORDER BY use_by, lot"
        ),
        json!({"on": on, "excluded": w.excluded, "person": PERSON, "leftover_days": kitchen::leftover_fridge_days()}),
    )?;
    Ok(rows
        .iter()
        .map(|r| Lot {
            id: text(r, "lot"),
            kind: text(r, "kind"),
            name: text(r, "name"),
            ingredient: text(r, "ingredient"),
            slot: text(r, "slot"),
            use_by: text(r, "use_by"),
            since: text(r, "since"),
            left: num(r, "left"),
            minutes: r["minutes"].as_i64().unwrap_or(0),
            allowed: r["allowed"] == true,
            bored_until: r["bored"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| b.as_str().map(str::to_string))
                .max(),
            location: text(r, "location"),
            opened: r["opened"] == true,
            fridge_days: r["fridge_days"].as_i64(),
        })
        .collect())
}

/// Every product of one store, with whether the person may be sold it on
/// `date` and the ingredients it has strong pairing links to. `lifts` is
/// `learning::lifts`, read once by the list that asks for both stores.
fn products(
    store: &mut Store,
    shop: &str,
    date: &str,
    w: &Weights,
    lifts: &BTreeMap<String, f64>,
) -> Result<BTreeMap<String, Product>> {
    let rows = store.rows(
        "MATCH (:Store {name: $store})-[:SELLS]->(p:Product)-[:OF]->(i:Ingredient)
         RETURN i.name AS ingredient, i.slot AS slot, i.minutes AS minutes, p.id AS product, p.brand AS brand,
                p.unit AS unit, p.servings AS pack, p.price AS price, p.on_sale AS on_sale,
                NOT i.animal IN $excluded
                AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(i) }
                AND NOT EXISTS { MATCH (:Person {name: $person})-[b:BORED_OF]->(i) WHERE b.until >= date($date) } AS allowed,
                EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(i) } AS disliked,
                [(i)-[:PAIRS_WITH]-(o:Ingredient) | o.name] AS links,
                i.home AS home,
                CASE i.home WHEN 'Freezer' THEN i.freezer_days WHEN 'Fridge' THEN i.fridge_days
                            WHEN 'Pantry' THEN i.pantry_days ELSE i.ferments_days END AS home_days,
                i.freezer_days AS freezer_days, i.fridge_days AS fridge_days
         ORDER BY ingredient",
        json!({"store": shop, "date": date, "excluded": w.excluded, "person": PERSON}),
    )?;
    Ok(rows
        .iter()
        .map(|r| {
            let p = Product {
                ingredient: text(r, "ingredient"),
                slot: text(r, "slot"),
                minutes: r["minutes"].as_i64().unwrap_or(0),
                id: text(r, "product"),
                brand: text(r, "brand"),
                unit: text(r, "unit"),
                pack: num(r, "pack"),
                cents: to_cents(num(r, "price")),
                on_sale: r["on_sale"] == true,
                allowed: r["allowed"] == true,
                disliked: r["disliked"] == true,
                lift: lifts
                    .get(r["ingredient"].as_str().unwrap_or_default())
                    .map_or(0, |l| (l * 1000.0).round() as i64),
                links: r["links"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
                home: text(r, "home"),
                home_days: r["home_days"].as_i64().unwrap_or(0),
                freezer_days: r["freezer_days"].as_i64(),
                fridge_days: r["fridge_days"].as_i64(),
            };
            (p.ingredient.clone(), p)
        })
        .collect())
}

/// Whether a lot can fill a need of a meal on `date`: its slot, in the
/// kitchen and in date that day; for a named need a bought lot of that
/// ingredient (never a leftover that provides it, nor one the diet leaves
/// out); for a slot need one that fits the diet, the dislikes, the dish's
/// minutes and is not something the person is bored of that day.
pub(crate) fn fits(need: &Need, date: &str, lot: &Lot) -> bool {
    match &need.ingredient {
        Some(name) => {
            in_slot_and_date(need, date, lot)
                && !need.off_diet
                && lot.kind == "bought"
                && lot.ingredient == *name
        }
        None => fits_slot(need, date, lot),
    }
}

/// Its slot, in the kitchen and in date on `date`.
fn in_slot_and_date(need: &Need, date: &str, lot: &Lot) -> bool {
    lot.slot == need.slot && lot.use_by.as_str() >= date && lot.since.as_str() <= date
}

/// Whether a lot can fill the need as any ingredient of its slot would: in
/// date, within the diet, the dislikes and the dish's minutes, and not
/// something the person is bored of on `date`. A swapped-in lot must pass
/// this too.
fn fits_slot(need: &Need, date: &str, lot: &Lot) -> bool {
    in_slot_and_date(need, date, lot)
        && lot.allowed
        && lot.minutes <= need.minutes
        && lot.bored_until.as_deref().is_none_or(|u| u < date)
}

/// A node of the allocation's flow network.
#[derive(Clone, Copy)]
enum Node {
    Need(usize),
    Lot(usize),
}

/// Give stock to needs as a maximum flow in servings, needs × lots. Needs
/// are served in priority order (the meals of an earlier trip first; then
/// named needs, then slot needs; meals in date order, as `needs` comes) and
/// each takes all it can before the
/// next: by the shortest augmenting path, so a lot due first goes first and
/// a need may take a lot an earlier need gives up for another that fits it,
/// never leaving that earlier need shorter.
///
/// A lot that changes place on its first use (`open_until`: a Pantry can
/// opens, a Freezer lot thaws) serves a meal only inside its open window,
/// judged from the first meal it serves and `today`: the flow is run again
/// with every (need, lot) pair past that window forbidden, until no pair is
/// (the forbidden set only grows, so this ends). Returns the allocation
/// rows and what each need still lacks.
fn allocate(meals: &[Row], needs: &[Need], lots: &[Lot], today: &str) -> (Vec<Json>, Vec<f64>) {
    let date = |k: usize| meals[needs[k].meal]["date"].as_str().unwrap_or_default();
    let mut forbidden: BTreeSet<(usize, usize)> = BTreeSet::new();
    loop {
        let (flow, lacking, order) = max_flow(needs, lots, &date, &forbidden);
        let mut grew = false;
        for (j, lot) in lots.iter().enumerate() {
            let Some(first) = (0..needs.len())
                .filter(|&k| flow[k][j] > EPS)
                .map(date)
                .min()
            else {
                continue;
            };
            let Some(until) = open_until(lot, first, today) else {
                continue;
            };
            for (k, need) in needs.iter().enumerate() {
                if date(k) > until.as_str()
                    && fits_slot_or_named(need, date(k), lot)
                    && forbidden.insert((k, j))
                {
                    grew = true;
                }
            }
        }
        if grew {
            continue;
        }
        let mut rows = Vec::new();
        for &k in &order {
            let need = &needs[k];
            let used_lots = lots.iter().enumerate().filter(|(j, _)| flow[k][*j] > EPS);
            for (j, lot) in used_lots {
                rows.push(json!({
                    "meal": meals[need.meal]["meal"], "date": date(k), "slot": need.slot, "need": need.label(),
                    "lot": lot.id, "name": lot.name, "ingredient": lot.ingredient, "use_by": lot.use_by, "servings": flow[k][j],
                }));
            }
        }
        return (rows, lacking);
    }
}

/// Whether a lot could serve the need at all, named or swapped in.
fn fits_slot_or_named(need: &Need, date: &str, lot: &Lot) -> bool {
    fits(need, date, lot)
        || (need.pin.as_deref() == Some(lot.id.as_str()) && fits_slot(need, date, lot))
}

/// The flow behind `allocate`, without the `forbidden` (need, lot) pairs:
/// per need and lot the servings given, what each need lacks, and the order
/// the needs were served in.
fn max_flow<'a>(
    needs: &[Need],
    lots: &[Lot],
    date: &impl Fn(usize) -> &'a str,
    forbidden: &BTreeSet<(usize, usize)>,
) -> (Vec<Vec<f64>>, Vec<f64>, Vec<usize>) {
    // A swapped need takes its pinned lot first, while that lot can serve
    // the meal as any ingredient of the slot would; then what fits it as usual.
    let pinned = |k: usize| -> Option<usize> {
        let pin = needs[k].pin.as_ref()?;
        let j = lots.iter().position(|l| l.id == *pin)?;
        (fits_slot(&needs[k], date(k), &lots[j]) && !forbidden.contains(&(k, j))).then_some(j)
    };
    let fit: Vec<Vec<usize>> = (0..needs.len())
        .map(|k| {
            let pin = pinned(k);
            pin.into_iter()
                .chain((0..lots.len()).filter(|&j| {
                    Some(j) != pin
                        && !forbidden.contains(&(k, j))
                        && fits(&needs[k], date(k), &lots[j])
                }))
                .collect()
        })
        .collect();
    let mut order: Vec<usize> = (0..needs.len()).collect();
    order.sort_by_key(|&k| {
        (
            needs[k].window.clone(),
            pinned(k).is_none(),
            needs[k].ingredient.is_none(),
            k,
        )
    });
    let mut flow = vec![vec![0.0; lots.len()]; needs.len()];
    let mut left: Vec<f64> = lots.iter().map(|l| l.left).collect();
    let mut lacking: Vec<f64> = needs.iter().map(|n| n.servings).collect();
    for &k in &order {
        while lacking[k] > EPS {
            // Breadth first from the need: to a lot that fits it, from a lot
            // back to a need that holds some of it.
            let mut came_to_lot: Vec<Option<usize>> = vec![None; lots.len()];
            let mut came_to_need: Vec<Option<usize>> = vec![None; needs.len()];
            let mut seen_need = vec![false; needs.len()];
            seen_need[k] = true;
            let mut queue = VecDeque::from([Node::Need(k)]);
            let mut end = None;
            while let Some(node) = queue.pop_front() {
                match node {
                    Node::Need(n) => {
                        for &j in &fit[n] {
                            if came_to_lot[j].is_none() {
                                came_to_lot[j] = Some(n);
                                queue.push_back(Node::Lot(j));
                            }
                        }
                    }
                    Node::Lot(j) if left[j] > EPS => {
                        end = Some(j);
                        break;
                    }
                    Node::Lot(j) => {
                        for &m in &order {
                            if !seen_need[m] && flow[m][j] > EPS {
                                seen_need[m] = true;
                                came_to_need[m] = Some(j);
                                queue.push_back(Node::Need(m));
                            }
                        }
                    }
                }
            }
            let Some(end) = end else { break };
            // The path back from the free lot: (need, lot) edges that gain,
            // and the edges the needs on the way give up.
            let mut path = Vec::new();
            let mut j = end;
            loop {
                let n = came_to_lot[j].unwrap_or(k);
                path.push((n, j));
                if n == k {
                    break;
                }
                j = came_to_need[n].unwrap_or(j);
            }
            let mut push = lacking[k].min(left[end]);
            for &(n, _) in &path {
                if n != k {
                    push = push.min(flow[n][came_to_need[n].unwrap_or(0)]);
                }
            }
            for &(n, j) in &path {
                flow[n][j] += push;
                if n != k {
                    flow[n][came_to_need[n].unwrap_or(0)] -= push;
                }
            }
            left[end] -= push;
            lacking[k] -= push;
        }
    }
    (flow, lacking, order)
}

/// The day of the trip after the one that shops for a meal on `date`, seen
/// from `today`: the next of the profile's shop days after `date`; with no
/// shop days, the trips are a week apart from `today` (the list's "a week
/// when it names none"). Both `reserve` and the lists window meals by it.
pub fn window_end(today: &str, date: &str, shop_days: &[String]) -> String {
    if shop_days.is_empty() {
        let weeks = (plan::day_number(date) - plan::day_number(today)).div_euclid(7);
        return add_days(today, 7 * (weeks + 1));
    }
    next_trip(date, shop_days)
}

/// Rewrite every reservation: the allocation over every planned meal from
/// `today` on, each judged on its own date, as
/// `(Meal)-[:PLANS_TO_USE {servings, slot, need}]->(Lot)`. A meal planned
/// before `today` holds nothing (`overdue` lists them). The meals a trip
/// shops for come before the next trip's (`window_end`), as the lists see
/// them: a later trip can still buy for its own meals. Run after every
/// command that changes stock or plans, with that command's date.
pub fn reserve(store: &mut Store, today: &str) -> Result<()> {
    let (profile, _) = profile::get(store)?;
    let w = profile.weights();
    let (meals, mut needs) = demand(store, Some(today), None, &w)?;
    let mut windows: BTreeMap<String, String> = BTreeMap::new();
    for need in &mut needs {
        let date = text(&meals[need.meal], "date");
        if !windows.contains_key(&date) {
            let next = window_end(today, &date, &profile.shop_days);
            windows.insert(date.clone(), next);
        }
        need.window = windows[&date].clone();
    }
    let lots = stock(store, None, &w)?;
    let (rows, _) = allocate(&meals, &needs, &lots, today);
    store.run(
        "MATCH (:Meal)-[r:PLANS_TO_USE]->(:Lot) DELETE r",
        Json::Null,
    )?;
    store.run(
        "UNWIND $rows AS r
         MATCH (m:Meal {id: r.meal}), (l:Lot {id: r.lot})
         CREATE (m)-[:PLANS_TO_USE {servings: r.servings, slot: r.slot, need: r.need}]->(l)",
        json!({"rows": rows}),
    )
}

/// The meals still planned on a day before `today`: they hold no stock and
/// no list buys for them.
pub fn overdue(store: &mut Store, today: &str) -> Result<Vec<Row>> {
    store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}}) WHERE m.date < date($today)
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, d.name AS dish
             ORDER BY date, {TIME_ORDER}, meal"
        ),
        json!({"today": today}),
    )
}

/// Per planned meal id: the lots reserved for it and its uncovered needs.
pub type Held = BTreeMap<String, (Vec<Json>, Vec<Json>)>;

/// What each planned dish from `from` to `to` (inclusive, either open) holds
/// in the graph: per meal id, the lots reserved for it (`{lot, name, slot,
/// need, servings, use_by}`, any-ingredient needs first, then due first)
/// and its uncovered needs (`{slot, need, servings}`: what the meal itself
/// lacks for the household, beyond the reservations).
pub fn held(store: &mut Store, from: Option<&str>, to: Option<&str>) -> Result<Held> {
    let people = profile::weights(store)?.servings;
    let rows = store.rows(
        "MATCH (m:Meal {status: 'planned'})-[:OF_DISH]->(:Dish)-[n:NEEDS]->(x)
         WHERE ($from IS NULL OR m.date >= date($from)) AND ($to IS NULL OR m.date <= date($to))
         WITH m, n, CASE WHEN x:Slot THEN 'any ' + n.slot ELSE x.name END AS need
         OPTIONAL MATCH (m)-[r:PLANS_TO_USE]->(l:Lot) WHERE r.need = need
         WITH m, n, need, r, l ORDER BY l.use_by, l.id
         RETURN m.id AS meal, n.slot AS slot, need, n.servings AS per_person,
                collect(CASE WHEN l IS NULL THEN null ELSE {
                  lot: l.id, name: coalesce(l.name, head([(l)-[:IS]->(:Product)-[:OF]->(i:Ingredient) | i.name])),
                  slot: r.slot, need: r.need, servings: r.servings, use_by: toString(l.use_by)} END) AS lots,
                sum(coalesce(r.servings, 0.0)) AS held
         ORDER BY meal, need STARTS WITH 'any ' DESC, slot, need",
        json!({"from": from, "to": to}),
    )?;
    let mut out = Held::new();
    for r in rows {
        let entry = out.entry(text(&r, "meal")).or_default();
        entry
            .0
            .extend(r["lots"].as_array().cloned().unwrap_or_default());
        let short = num(&r, "per_person") * people - num(&r, "held");
        if short > EPS {
            entry
                .1
                .push(json!({"slot": r["slot"], "need": r["need"], "servings": short}));
        }
    }
    Ok(out)
}

/// The exact search for one slot's needs: which ingredient each takes.
struct SlotSearch<'search> {
    candidates: Vec<&'search Product>,
    /// Servings already on the list for each candidate (named lines).
    base: Vec<f64>,
    /// `(servings, the candidates it may take, best first)`.
    needs: Vec<(f64, Vec<usize>)>,
    plan: &'search BTreeSet<String>,
    assign: Vec<usize>,
    best: Option<(Key, Vec<usize>)>,
    nodes: usize,
}

/// New lines, cents, packs, then more liked, fewer not on sale, more links
/// to the plan, then by name: smaller is better.
type Key = (usize, i64, i64, i64, i64, i64, Vec<String>);

impl SlotSearch<'_> {
    fn bound(&self, serv: &[f64]) -> (usize, i64) {
        let mut lines = 0;
        let mut cents = 0;
        for (c, p) in self.candidates.iter().enumerate() {
            if serv[c] > EPS {
                lines += usize::from(self.base[c] <= EPS);
                cents += packs_for(serv[c], p.pack) * p.cents;
            }
        }
        (lines, cents)
    }

    fn key(&self, serv: &[f64]) -> Key {
        let (lines, cents) = self.bound(serv);
        let (mut packs, mut disliking, mut not_sale, mut links, mut names) =
            (0, 0, 0, 0, Vec::new());
        for (c, p) in self.candidates.iter().enumerate() {
            if serv[c] <= EPS {
                continue;
            }
            packs += packs_for(serv[c], p.pack);
            if self.base[c] <= EPS {
                disliking -= p.lift;
                not_sale += i64::from(!p.on_sale);
                links -= p.links.iter().filter(|l| self.plan.contains(*l)).count() as i64;
                names.push(p.ingredient.clone());
            }
        }
        (lines, cents, packs, disliking, not_sale, links, names)
    }

    fn go(&mut self, k: usize, serv: &mut [f64]) {
        if self.nodes >= SEARCH_LIMIT {
            return;
        }
        self.nodes += 1;
        if let Some((best, _)) = &self.best
            && self.bound(serv) > (best.0, best.1)
        {
            return;
        }
        if k == self.needs.len() {
            let key = self.key(serv);
            if self.best.as_ref().is_none_or(|(best, _)| key < *best) {
                self.best = Some((key, self.assign.clone()));
            }
            return;
        }
        let (servings, domain) = self.needs[k].clone();
        for c in domain {
            serv[c] += servings;
            self.assign[k] = c;
            self.go(k + 1, serv);
            serv[c] -= servings;
        }
    }
}

/// A line on the list, before it is priced.
#[derive(Default)]
struct Line {
    servings: f64,
    serves: Vec<Json>,
    why: &'static str,
    /// A meal it serves comes after it would spoil at home: it goes in the freezer.
    freeze: bool,
}

/// The meals one opened (or thawed) pack can serve: packs are bought per
/// window, never shared across two.
struct Window {
    servings: f64,
    /// For a line kept in the Freezer: the day its packs move to the Fridge.
    thaw_on: Option<String>,
    serves: Vec<Json>,
}

/// A line's serves in date order, grouped into open windows. A window
/// starts at its first meal and holds the meals up to the day its packs
/// spoil once opened: for a line kept in the Pantry or Ferments, that meal
/// plus the fridge days; kept in the Freezer, the thaw day (the day before
/// that meal, not before the trip on `trip`) plus the fridge days. Any other
/// line, or one that does not keep in the Fridge, is one window.
fn open_windows(line: &Line, keep_in: &str, fridge_days: Option<i64>, trip: &str) -> Vec<Window> {
    let mut serves = line.serves.clone();
    serves.sort_by(|a, b| a["date"].as_str().cmp(&b["date"].as_str()));
    if serves.is_empty() {
        return vec![Window {
            servings: line.servings,
            thaw_on: None,
            serves,
        }];
    }
    let mut out: Vec<(Window, Option<String>)> = Vec::new();
    for s in serves {
        let day = s["date"].as_str().unwrap_or(trip).to_string();
        let servings = s["servings"].as_f64().unwrap_or(0.0);
        if let Some((w, until)) = out.last_mut()
            && until.as_deref().is_none_or(|u| day.as_str() <= u)
        {
            w.servings += servings;
            w.serves.push(s);
            continue;
        }
        let thaw_on = (keep_in == "Freezer")
            .then(|| thaw_day(&day, trip))
            .filter(|_| fridge_days.is_some());
        let until = match (keep_in, fridge_days, &thaw_on) {
            ("Freezer", Some(d), Some(thaw)) => Some(add_days(thaw, d)),
            ("Pantry" | "Ferments", Some(d), _) => Some(add_days(&day, d)),
            _ => None,
        };
        out.push((
            Window {
                servings,
                thaw_on,
                serves: vec![s],
            },
            until,
        ));
    }
    out.into_iter().map(|(w, _)| w).collect()
}

/// Whether a shopping list only answers its lines or also buys them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListMode {
    /// Answer the list and write nothing.
    Preview,
    /// Buy every line on the trip, each pack as a lot.
    Buy,
}

/// The PCSV list for a trip on `date` at `shop` (the default store when
/// absent). With `ListMode::Buy`, the lines are bought on the trip of that
/// date and store, which becomes a `pcsv` trip.
pub fn pcsv(store: &mut Store, date: &str, shop: Option<&str>, mode: ListMode) -> Result<Json> {
    pcsv_list(store, date, shop, mode == ListMode::Buy, true)
}

/// The PCSV list; with nothing planned it falls back to the slot targets
/// only when `targets`, else it is empty.
fn pcsv_list(
    store: &mut Store,
    date: &str,
    shop: Option<&str>,
    buy: bool,
    targets: bool,
) -> Result<Json> {
    let (profile, _) = profile::get(store)?;
    let next = next_trip(date, &profile.shop_days);
    build(store, &profile, date, &next, shop, buy, "pcsv", targets)
}

/// The list for a trip on `date` covering the planned meals up to (not
/// including) `next`; `kind` is the trip kind `buy` marks. With nothing
/// planned it buys toward the slot targets when `fallback`, else nothing.
#[allow(clippy::too_many_arguments)]
fn build(
    store: &mut Store,
    profile: &Profile,
    date: &str,
    next: &str,
    shop: Option<&str>,
    buy: bool,
    kind: &str,
    fallback: bool,
) -> Result<Json> {
    let w = profile.weights();
    let last_day = add_days(next, -1);
    let (meals, all_needs) = demand(store, Some(date), Some(next), &w)?;
    let shop = trip_store(store, date, &meals, shop, &w)?;
    let lots = stock(store, Some(date), &w)?;
    let lifts = learning::lifts(store)?;
    let catalogue = products(store, shop, date, &w, &lifts)?;
    let premium = products(store, premium_store(), date, &w, &lifts)?;

    let mut lines: BTreeMap<String, Line> = BTreeMap::new();
    let mut allocation = Vec::new();
    let mut targets = Json::Null;
    let (mut exact, mut nodes) = (true, 0);
    // Per meal that has a need this trip cannot buy: those needs, as
    // `(need label, {need, why})`. Its other needs are bought for none.
    let mut unstocked: BTreeMap<usize, Vec<(String, Json)>> = BTreeMap::new();
    let serve = |need: &Need, servings: f64| {
        let m = &meals[need.meal];
        json!({"meal": m["meal"], "date": m["date"], "time": m["time"], "dish": m["dish"], "slot": need.slot, "servings": servings})
    };
    let spoils = |need: &Need, what: String| {
        let when = meals[need.meal]["date"].as_str().unwrap_or_default();
        format!(
            "{what}, so bought on {date} it would spoil before the meal on {when}: buy it on a trip nearer the meal"
        )
    };

    // A meal with an unmet need leaves the demand, and the allocation and the
    // search run again without it, so its stock goes to the other meals and
    // nothing is bought for a dish that cannot be made.
    while !meals.is_empty() {
        let needs: Vec<Need> = all_needs
            .iter()
            .filter(|n| !unstocked.contains_key(&n.meal))
            .cloned()
            .collect();
        let (rows, lacking) = allocate(&meals, &needs, &lots, date);
        lines.clear();
        let mut unmet: Vec<(usize, String, Json)> = Vec::new();
        let mut miss = |need: &Need, lacking: f64, why: String| {
            unmet.push((
                need.meal,
                need.label(),
                json!({"need": serve(need, lacking), "why": why}),
            ));
        };
        // Named needs buy their ingredient.
        let mut by_slot: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        let short_needs = needs.iter().enumerate().filter(|(k, _)| lacking[*k] > EPS);
        for (k, need) in short_needs {
            match &need.ingredient {
                Some(name) if need.off_diet => miss(
                    need,
                    lacking[k],
                    format!(
                        "a {} diet leaves out {name}, so it is never bought",
                        profile.diet
                    ),
                ),
                Some(name) if catalogue.get(name).is_some_and(|p| p.disliked) => miss(
                    need,
                    lacking[k],
                    format!("you dislike {name}, so it is never bought"),
                ),
                Some(name) if catalogue.contains_key(name) => {
                    let p = &catalogue[name];
                    let keep = p.keep(need.days);
                    if keep == Keep::Spoils {
                        let what = format!(
                            "{name} keeps {} days in the {} and {}",
                            p.home_days,
                            p.home,
                            match p.freezer_days {
                                Some(f) => format!("{f} frozen"),
                                None => "does not freeze".to_string(),
                            }
                        );
                        miss(need, lacking[k], spoils(need, what));
                        continue;
                    }
                    let line = lines.entry(name.clone()).or_insert_with(|| Line {
                        why: "named by a planned dish",
                        ..Default::default()
                    });
                    line.servings += lacking[k];
                    line.freeze |= keep == Keep::Freezer;
                    line.serves.push(serve(need, lacking[k]));
                }
                Some(name) => miss(need, lacking[k], format!("{shop} sells no {name}")),
                None => by_slot.entry(need.slot.as_str()).or_default().push(k),
            }
        }
        // Slot needs: the exact search, one slot at a time (lines, cost and
        // packs add up across slots, so each slot's best is the list's best).
        let plan_names: BTreeSet<String> = needs
            .iter()
            .filter_map(|n| n.ingredient.clone())
            .chain(
                rows.iter()
                    .filter_map(|a| a["ingredient"].as_str().map(str::to_string)),
            )
            .collect();
        let mut searches = Vec::new();
        for (slot, ks) in by_slot {
            let candidates: Vec<&Product> = catalogue.values().filter(|p| p.slot == slot).collect();
            let base: Vec<f64> = candidates
                .iter()
                .map(|p| lines.get(&p.ingredient).map_or(0.0, |l| l.servings))
                .collect();
            let mut search_needs = Vec::new();
            let mut searched = Vec::new();
            for k in ks {
                let mut domain: Vec<usize> = (0..candidates.len())
                    .filter(|&c| candidates[c].allowed && candidates[c].minutes <= needs[k].minutes)
                    .collect();
                if domain.is_empty() {
                    let why = format!(
                        "no {slot} at {shop} fits the diet, dislikes and the dish's {} minutes",
                        needs[k].minutes
                    );
                    miss(&needs[k], lacking[k], why);
                    continue;
                }
                domain.retain(|&c| candidates[c].keep(needs[k].days) != Keep::Spoils);
                if domain.is_empty() {
                    let what =
                        format!("no {slot} at {shop} that fits keeps that long, at home or frozen");
                    miss(&needs[k], lacking[k], spoils(&needs[k], what));
                    continue;
                }
                // The search order: lines already on the list first, then
                // liked, then on sale, then cheapest a serving. Liking only
                // breaks ties: fewest lines and lowest cost come first.
                domain.sort_by(|&a, &b| {
                    let (pa, pb) = (candidates[a], candidates[b]);
                    (base[a] <= EPS, -pa.lift, !pa.on_sale)
                        .cmp(&(base[b] <= EPS, -pb.lift, !pb.on_sale))
                        .then((pa.cents as f64 / pa.pack).total_cmp(&(pb.cents as f64 / pb.pack)))
                });
                search_needs.push((lacking[k], domain));
                searched.push(k);
            }
            searches.push((candidates, base, search_needs, searched));
        }
        if !unmet.is_empty() {
            for (meal, label, u) in unmet {
                unstocked.entry(meal).or_default().push((label, u));
            }
            continue;
        }
        (exact, nodes) = (true, 0);
        for (candidates, base, search_needs, searched) in searches {
            let mut search = SlotSearch {
                candidates,
                base: base.clone(),
                assign: vec![0; search_needs.len()],
                needs: search_needs,
                plan: &plan_names,
                best: None,
                nodes: 0,
            };
            search.go(0, &mut base.clone());
            exact &= search.nodes < SEARCH_LIMIT;
            nodes += search.nodes;
            if let Some((_, assign)) = search.best {
                for (n, k) in searched.into_iter().enumerate() {
                    let p = search.candidates[assign[n]];
                    let line = lines.entry(p.ingredient.clone()).or_insert_with(|| Line {
                        why: "fills a planned dish's open slot",
                        ..Default::default()
                    });
                    line.servings += lacking[k];
                    line.freeze |= p.keep(needs[k].days) == Keep::Freezer;
                    line.serves.push(serve(&needs[k], lacking[k]));
                }
            }
        }
        allocation = rows;
        break;
    }
    if meals.is_empty() && fallback {
        // Nothing planned: the slot targets, less what is in stock until the
        // next trip that the person would eat: it fits the diet and the
        // dislikes, the profile's minutes, is not bored-of on the trip's
        // date, and holds a meal's servings.
        let lasting: Vec<&Lot> = lots
            .iter()
            .filter(|l| {
                l.use_by >= last_day
                    && l.allowed
                    && l.minutes <= w.max_minutes
                    && l.left >= w.servings - EPS
            })
            .filter(|l| l.bored_until.as_deref().is_none_or(|u| u < date))
            .collect();
        let mut anchor: BTreeSet<String> = lasting.iter().map(|l| l.ingredient.clone()).collect();
        let mut report = serde_json::Map::new();
        for (slot, target) in TARGETS {
            let have: BTreeSet<&str> = lasting
                .iter()
                .filter(|l| l.slot == *slot)
                .map(|l| l.ingredient.as_str())
                .collect();
            let want = target.saturating_sub(have.len());
            let mut picked = Vec::new();
            for _ in 0..want {
                let pick = catalogue
                    .values()
                    .filter(|p| {
                        p.slot == *slot
                            && p.allowed
                            && p.minutes <= w.max_minutes
                            && !anchor.contains(&p.ingredient)
                    })
                    .min_by_key(|p| {
                        (
                            !p.links.iter().any(|l| anchor.contains(l)),
                            -p.lift,
                            !p.on_sale,
                            p.cents,
                            p.ingredient.clone(),
                        )
                    });
                let Some(p) = pick else { break };
                anchor.insert(p.ingredient.clone());
                picked.push(p.ingredient.clone());
                lines.insert(
                    p.ingredient.clone(),
                    Line {
                        servings: p.pack,
                        why: "slot target",
                        ..Default::default()
                    },
                );
            }
            report.insert(
                (*slot).into(),
                json!({"target": target, "in_stock": have, "buy": picked}),
            );
        }
        targets = Json::Object(report);
    }

    // Price the lines at the trip's store and at the premium store.
    let mut ordered: Vec<(&String, &Line)> = lines.iter().collect();
    ordered.sort_by_key(|(name, _)| (slot_rank(&catalogue[*name].slot), name.to_string()));
    let (mut total, mut packs_total, mut premium_total) = (0i64, 0i64, 0i64);
    let mut out_lines = Vec::new();
    let mut premium_lines = Vec::new();
    for (name, line) in &ordered {
        let p = &catalogue[*name];
        let keep_in = if line.freeze {
            "Freezer"
        } else {
            p.home.as_str()
        };
        // Packs are counted per open window: a can opened for one meal, or a
        // pack thawed for one, keeps only so long.
        let windows = open_windows(line, keep_in, p.fridge_days, date);
        let packs: i64 = windows.iter().map(|w| packs_for(w.servings, p.pack)).sum();
        total += packs * p.cents;
        packs_total += packs;
        let windows_json: Vec<Json> = windows
            .iter()
            .map(|w| {
                let mut out = json!({"packs": packs_for(w.servings, p.pack), "servings": w.servings, "thaw_on": w.thaw_on, "serves": w.serves});
                if let Some(thaw_on) = &w.thaw_on {
                    out["thaw"] = json!(format!("pvsc kitchen move <lot> --to=Fridge --date={thaw_on}"));
                }
                out
            })
            .collect();
        out_lines.push(json!({
            "ingredient": name, "slot": p.slot, "product": p.id, "brand": p.brand, "unit": p.unit,
            "packs": packs, "pack_servings": p.pack, "price": dollars(p.cents), "cost": dollars(packs * p.cents),
            "on_sale": p.on_sale, "servings_needed": line.servings, "spare_servings": packs as f64 * p.pack - line.servings,
            "why": line.why, "serves": line.serves, "keep_in": keep_in, "windows": windows_json,
        }));
        if let Some(q) = premium.get(*name) {
            let packs: i64 = windows.iter().map(|w| packs_for(w.servings, q.pack)).sum();
            premium_total += packs * q.cents;
            premium_lines.push(json!({"ingredient": name, "product": q.id, "packs": packs, "cost": dollars(packs * q.cents)}));
        }
    }

    // The week's budget: the trips already bought from the trip's Monday to
    // its Sunday, and this list.
    let spent_before = store
        .scalar(
            "MATCH (t:Trip) WHERE date.truncate('week', t.date) = date.truncate('week', date($d)) RETURN coalesce(sum(t.total), 0.0)",
            json!({"d": date}),
        )?
        .as_f64()
        .unwrap_or(0.0);
    let left = profile.budget - spent_before - dollars(total);
    let mut warnings = Vec::new();
    if left < -EPS {
        warnings.push(format!(
            "This list takes the week's groceries to ${:.2}, ${:.2} past the ${:.2} budget.",
            spent_before + dollars(total),
            -left,
            profile.budget
        ));
    }
    let budget = json!({
        "week": profile.budget, "spent_before": kitchen::cents(spent_before), "this_list": dollars(total), "left": kitchen::cents(left),
    });

    // The meals this trip cannot stock, each with what it lacks and what to do.
    let unmet: Vec<Json> = unstocked
        .values()
        .flatten()
        .map(|(_, u)| u.clone())
        .collect();
    let unstocked: Vec<Json> = unstocked
        .iter()
        .map(|(m, missing)| {
            let meal = &meals[*m];
            let id = meal["meal"].as_str().unwrap_or_default();
            let first = missing.first().map_or("", |(label, _)| label.as_str());
            json!({
                "meal": meal["meal"], "date": meal["date"], "time": meal["time"], "dish": meal["dish"],
                "unmet": missing.iter().map(|(label, u)| json!({
                    "need": label, "slot": u["need"]["slot"], "servings": u["need"]["servings"], "why": u["why"],
                })).collect::<Vec<_>>(),
                "next": [format!("pvsc plan cancel {id}"), format!("pvsc swap {id} {first:?}")],
            })
        })
        .collect();
    let home = meals.iter().filter(|m| m["out"] != true).count();
    let mut message = match (meals.is_empty(), out_lines.is_empty()) {
        (true, true) if !fallback => {
            format!("Nothing is planned before the next trip on {next}: nothing to buy.")
        }
        (true, true) => format!(
            "Nothing is planned before the next trip on {next}, and stock meets the slot targets: nothing to buy."
        ),
        (true, false) => format!(
            "Nothing is planned before the next trip on {next}: the list fills the PCSV slot targets."
        ),
        (false, true) if home == 0 => {
            format!("Every planned meal before {next} is out: nothing to buy.")
        }
        (false, true) if home == unstocked.len() => format!(
            "No planned meal before the next trip on {next} can be stocked by this trip: nothing to buy."
        ),
        (false, true) => format!(
            "Stock covers every planned meal before the next trip on {next} that this trip can stock: nothing to buy."
        ),
        (false, false) => format!(
            "{} lines cover the planned meals before the next trip on {next}.",
            out_lines.len()
        ),
    };
    if !unstocked.is_empty() {
        message.push_str(&format!(
            " {} planned meal(s) need what this trip cannot buy, so nothing is bought for them (see unstocked): cancel each with `pvsc plan cancel`, or swap the need with `pvsc swap`.",
            unstocked.len()
        ));
    }
    let trip_id = format!("trip-{date}-{}", slug(shop));
    let mut answer = json!({
        "trip": {"id": trip_id, "date": date, "store": shop, "kind": kind, "next_trip": next, "covers": {"from": date, "to": last_day}},
        "basis": if meals.is_empty() && fallback { "targets" } else { "planned" },
        "meals": meals,
        "lines": out_lines,
        "count": ordered.len(),
        "packs": packs_total,
        "total": dollars(total),
        "premium": {"store": premium_store(), "total": dollars(premium_total), "lines": premium_lines},
        "empty": ordered.is_empty(),
        "message": message,
        "allocation": allocation,
        "unmet": unmet,
        "unstocked": unstocked,
        "targets": targets,
        "budget": budget,
        "warnings": warnings,
        "search": {"exact": exact, "nodes": nodes, "limit_per_slot": SEARCH_LIMIT},
        "rules": {
            "window": "planned meals from the trip's date up to the next trip: for pcsv the next shop day in the profile, for weekend the first shop day after Sunday (a week when the profile names none)",
            "stock": "lots in the kitchen on the trip's date, leftovers included, still in date on each meal's date; a maximum flow in servings: named needs first, then any-ingredient needs, meals in date order, lots due first, and a later need may take a lot an earlier need can replace; a named need takes only bought lots of its ingredient; a swapped-in lot goes first for its need when it fits the diet, dislikes, bored-of and minutes",
            "open_window": "a lot that changes place on first use serves a meal only while it is still good then: an unopened Pantry or Ferments can or jar opens into the Fridge at the first meal that takes it and keeps its fridge days from that meal; a Freezer lot thaws the day before its first meal (not before the trip) and keeps its fridge days from the thaw",
            "demand": "each planned dish's needs per person times the household, plus its own leftover's servings for each ingredient the leftover is made from",
            "keep": "a line that would spoil at home before a meal it serves is kept in the freezer when it keeps that long frozen (keep_in); a need nothing keeps for is unmet: buy it on a trip nearer the meal",
            "windows": "a pack is a lot, and packs are counted per open window: a line's meals in date order, each window from its first meal to the day a pack opened (or thawed) for it spoils; a line kept in the Freezer thaws per window, on thaw_on, the day before the window's first meal (not before the trip)",
            "unstocked": "a planned meal with a need this trip cannot buy (unmet) leaves the list: nothing is bought for it and its stock goes to the other meals; cancel it with `pvsc plan cancel` or swap the need with `pvsc swap`",
            "store": "--store, else the premium store when a home meal the list covers is in a premium week, else the profile's",
            "buy": "whole packs, each bought as its own lot; fewest lines, then lowest cost, then fewest packs; ties prefer liked ingredients, then on sale, then strong pairing links to the plan's ingredients; a disliked ingredient, or one the diet leaves out, is never bought, even for a dish that names it",
            "slot_needs": "any ingredient of the slot that fits the diet, dislikes (down a leftover's MADE_FROM chain), bored-of on the meal's date and the dish's minutes",
            "budget": "the profile's weekly budget, less the trips already bought from the trip's Monday to its Sunday and this list; a warning when it goes past",
            "targets": TARGETS.iter().map(|(s, n)| json!({"slot": s, "ingredients": n})).collect::<Vec<_>>(),
            "targets_stock": "stock counts toward a target when it lasts to the next trip, fits the diet, dislikes (down a leftover's MADE_FROM chain) and the profile's minutes, is not bored-of on the trip's date, and holds a meal's servings",
            "targets_pick": "strong pairing links to stock and earlier picks first, then liked, then on sale, then cheapest; within the profile's minutes",
        },
        "bought": Json::Null,
    });
    if buy && !ordered.is_empty() {
        let mut bought = Vec::new();
        for line in answer["lines"].as_array().cloned().unwrap_or_default() {
            for window in line["windows"].as_array().cloned().unwrap_or_default() {
                let thaw_on = window["thaw_on"].as_str();
                let lots = kitchen::add(
                    store,
                    NewLot {
                        ingredient: line["ingredient"].as_str().unwrap_or_default(),
                        store: Some(shop),
                        qty: window["packs"].as_f64(),
                        location: line["keep_in"].as_str(),
                        date: Some(date),
                        thaw_on,
                        ..Default::default()
                    },
                )?;
                for lot in lots {
                    let mut got = json!({
                        "lot": lot["lot"], "ingredient": lot["ingredient"], "servings": lot["servings"], "cost": lot["cost"],
                        "location": lot["location"], "use_by": lot["use_by"],
                    });
                    if let Some(thaw_on) = thaw_on {
                        got["thaw_on"] = json!(thaw_on);
                        got["thaw"] = json!(format!(
                            "pvsc kitchen move {} --to=Fridge --date={thaw_on}",
                            text_of(&lot["lot"])
                        ));
                    }
                    bought.push(got);
                }
            }
        }
        store.run(
            "MATCH (t:Trip {id: $id}) SET t.kind = $kind",
            json!({"id": trip_id, "kind": kind}),
        )?;
        answer["bought"] = json!(bought);
    }
    Ok(answer)
}

/// A list's lines as `ingredient -> (packs, cost)`.
fn packs_by_line(list: &Json) -> BTreeMap<String, (i64, f64)> {
    list["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            (
                text_of(&l["ingredient"]),
                (
                    l["packs"].as_i64().unwrap_or(0),
                    l["cost"].as_f64().unwrap_or(0.0),
                ),
            )
        })
        .collect()
}

fn text_of(v: &Json) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Cancel a planned meal and show what it does to the PCSV list of the trip
/// on `date`: the lines that drop off or shrink, any that come on instead,
/// the dollars saved, and the stock no planned meal takes any more. The
/// list after the cancel never falls back to the slot targets: with nothing
/// left planned it is empty.
pub fn cancel_with_list(
    store: &mut Store,
    meal: &str,
    date: &str,
    shop: Option<&str>,
) -> Result<Json> {
    plan::planned(store, meal)?;
    let before = pcsv(store, date, shop, ListMode::Preview)?;
    let cancelled = plan::cancel(store, meal)?;
    let after = pcsv_list(store, date, shop, false, false)?;
    let mut answer = list_change(&before, &after);
    answer["meal"] = json!(cancelled);
    answer["trip"] = after["trip"].clone();
    Ok(answer)
}

/// The PCSV list of the trip on `date` (never the slot targets: with
/// nothing planned it is empty), for `list_change` around a change to the
/// plan.
pub(crate) fn planned_list(store: &mut Store, date: &str, shop: Option<&str>) -> Result<Json> {
    pcsv_list(store, date, shop, false, false)
}

/// What a change to the plan did to one trip's list: the lines that dropped
/// off or shrank (`dropped`, dollars saved) and came on or grew (`added`),
/// the dollars `saved` in all, the stock no planned meal in the list's
/// window takes any more (`freed`), and both lists in short.
pub(crate) fn list_change(before: &Json, after: &Json) -> Json {
    let (was, now) = (packs_by_line(before), packs_by_line(after));
    // Lines whose packs went down (`dropped`, dollars saved) or up (`added`,
    // dollars added), each with its packs before and after the cancel.
    let changed = |fewer: bool| -> Vec<Json> {
        let names: BTreeSet<&String> = was.keys().chain(now.keys()).collect();
        names
            .into_iter()
            .filter_map(|name| {
                let (packs_before, cost_before) = was.get(name).copied().unwrap_or((0, 0.0));
                let (packs_after, cost_after) = now.get(name).copied().unwrap_or((0, 0.0));
                let dollars = if fewer { cost_before - cost_after } else { cost_after - cost_before };
                (if fewer { packs_after < packs_before } else { packs_after > packs_before }).then(|| {
                    json!({"ingredient": name, "packs_before": packs_before, "packs_after": packs_after, "dollars": kitchen::cents(dollars)})
                })
            })
            .collect()
    };
    let summary = |list: &Json| {
        json!({
            "basis": list["basis"], "total": list["total"], "message": list["message"],
            "lines": list["lines"].as_array().into_iter().flatten()
                .map(|l| json!({"ingredient": l["ingredient"], "packs": l["packs"], "cost": l["cost"]}))
                .collect::<Vec<_>>(),
        })
    };
    // Per lot: the servings the planned meals took before, less after.
    let taken = |list: &Json| -> BTreeMap<String, (f64, Json)> {
        let mut by_lot: BTreeMap<String, (f64, Json)> = BTreeMap::new();
        for a in list["allocation"].as_array().into_iter().flatten() {
            let entry = by_lot.entry(text_of(&a["lot"])).or_insert_with(|| {
                (0.0, json!({"lot": a["lot"], "name": a["name"], "ingredient": a["ingredient"], "use_by": a["use_by"]}))
            });
            entry.0 += a["servings"].as_f64().unwrap_or(0.0);
        }
        by_lot
    };
    let after_taken = taken(after);
    let freed: Vec<Json> = taken(before)
        .into_iter()
        .filter_map(|(lot, (servings, mut row))| {
            let free = servings - after_taken.get(&lot).map_or(0.0, |a| a.0);
            (free > EPS).then(|| {
                row["servings"] = json!(round3(free));
                row
            })
        })
        .collect();
    json!({
        "dropped": changed(true),
        "added": changed(false),
        "saved": kitchen::cents(before["total"].as_f64().unwrap_or(0.0) - after["total"].as_f64().unwrap_or(0.0)),
        "freed": freed,
        "before": summary(before),
        "after": summary(after),
    })
}

/// The weekend's days, in order.
pub const WEEKEND: &[&str] = &["sat", "sun"];

/// The busy weekend days: the ones given (comma-separated, may be empty),
/// else the profile's busy days that fall on the weekend.
fn busy_weekend(given: Option<&str>, profile: &Profile) -> Result<Vec<&'static str>> {
    let days: Vec<String> = match given {
        Some(s) => s
            .split(',')
            .map(|d| d.trim().to_lowercase())
            .filter(|d| !d.is_empty())
            .collect(),
        None => profile.busy_days.clone(),
    };
    let mut busy = Vec::new();
    for d in &days {
        match WEEKEND.iter().find(|w| **w == d.as_str()) {
            Some(w) => busy.push(*w),
            None if given.is_none() => {}
            None => {
                return Err(Error::invalid(
                    format!("--busy {d:?} is not a weekend day"),
                    "Pass --busy as sat, sun or sat,sun, or --busy= for neither.",
                ));
            }
        }
    }
    Ok(busy)
}

/// Every meal from `from` to `to` (inclusive) that is not cancelled, in order.
fn meals_between(store: &mut Store, from: &str, to: &str) -> Result<Vec<Row>> {
    store.rows(
        &format!(
            "MATCH (m:Meal) WHERE m.date >= date($from) AND m.date <= date($to) AND m.status <> 'cancelled'
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, m.status AS status,
                    coalesce(m.out, false) AS out, m.effort AS effort, d.name AS dish
             ORDER BY date, {TIME_ORDER}, meal"
        ),
        json!({"from": from, "to": to}),
    )
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Trip 2, the weekend list for a trip on `date`. First the weekend's plan:
/// on each busy weekend day (`busy`, else the profile's), a planned
/// high-effort meal becomes an everyday dish; the fun dish is planned on a
/// free weekend day unless it already is (a free time first, dinner first,
/// else in place of a planned home meal, high effort first). These changes
/// are written: rerunning changes nothing more. Then the list, built as
/// trip 1's over the planned meals from `date` to the first shop day after
/// Sunday, with the lots due before that trip and the meals that take them,
/// and which lines are overlap: bought for the fun dish and a planned meal
/// after it. With `ListMode::Buy`, the lines are bought on a `weekend` trip.
pub fn weekend(
    store: &mut Store,
    date: &str,
    busy: Option<&str>,
    fun: Option<&str>,
    shop: Option<&str>,
    mode: ListMode,
) -> Result<Json> {
    let buy = mode == ListMode::Buy;
    let (profile, _) = profile::get(store)?;
    let w = profile.weights();
    // Every argument is checked before the first write.
    let busy = busy_weekend(busy, &profile)?;
    if let Some(f) = fun {
        crate::dishes::get(store, f)?;
    }
    if let Some(s) = shop {
        store_name(s)?;
    }
    let row = &store.rows(
        "WITH date.truncate('week', date($d)) AS w
         RETURN toString(w + duration({days: 5})) AS sat, toString(w + duration({days: 6})) AS sun,
                toString(w + duration({days: 7})) AS monday",
        json!({"d": date}),
    )?[0];
    // The weekend days still ahead of the trip (Sunday always is).
    let days: Vec<(&str, String)> = WEEKEND
        .iter()
        .map(|d| (*d, text(row, d)))
        .filter(|(_, day)| day.as_str() >= date)
        .collect();
    let (first, sunday) = (days[0].1.clone(), days[days.len() - 1].1.clone());
    let free: Vec<String> = days
        .iter()
        .filter(|(d, _)| !busy.contains(d))
        .map(|(_, day)| day.clone())
        .collect();
    let is_free = |m: &Row| free.iter().any(|d| m["date"] == json!(d));
    let home_planned = |m: &Row| m["status"] == "planned" && m["out"] != true;
    let at = |m: &Row| json!({"date": m["date"], "time": m["time"]});
    let mut changes = Vec::new();

    // The fun dish: where it is planned on a free day, else placed. A busy
    // day it leaves gets an everyday dish in its time (`vacated`).
    let mut fun_meal = None;
    let mut vacated: Vec<Row> = Vec::new();
    if let Some(f) = fun {
        let meals = meals_between(store, &first, &sunday)?;
        let planned: Vec<&Row> = meals
            .iter()
            .filter(|m| m["dish"] == f && m["status"] == "planned")
            .collect();
        if let Some(m) = planned.iter().find(|m| is_free(m)) {
            fun_meal = Some(m["meal"].clone());
        } else {
            // (rank, date, time, the meal it replaces): a free time, then a
            // planned home meal of high effort, then of low; day, then dinner first.
            let mut spots = Vec::new();
            for day in &free {
                for time in plan::times(profile.meals_per_day).iter().rev() {
                    match meals
                        .iter()
                        .find(|m| m["date"] == json!(day) && m["time"] == *time)
                    {
                        None => spots.push((0, day.clone(), *time, None)),
                        Some(m) if home_planned(m) => spots.push((
                            if m["effort"] == "high" { 1 } else { 2 },
                            day.clone(),
                            *time,
                            Some(m),
                        )),
                        Some(_) => {}
                    }
                }
            }
            spots.sort_by_key(|s| s.0);
            let Some((_, day, time, replaces)) = spots.into_iter().next() else {
                return Err(Error::invalid(
                    format!("no free weekend day has a meal time for {f}"),
                    "Drop a day from --busy, or cancel a meal on a free weekend day with `pvsc plan cancel`.",
                ));
            };
            for m in &planned {
                plan::cancel(store, &text(m, "meal"))?;
                changes.push(json!({"change": "moved", "meal": m["meal"], "dish": f, "from": at(m), "why": "the fun dish was on a busy day"}));
                vacated.push((*m).clone());
            }
            if let Some(m) = replaces {
                plan::cancel(store, &text(m, "meal"))?;
                changes.push(json!({"change": "replaced", "meal": m["meal"], "dish": m["dish"], "at": at(m), "why": format!("{f} takes its time")}));
            }
            let added = plan::add(store, f, &day, Some(time))?;
            changes.push(json!({"change": "planned", "meal": added["meal"], "dish": f, "at": {"date": day, "time": time}, "why": "the one meal to look forward to"}));
            fun_meal = Some(added["meal"].clone());
        }
    }

    // Busy days: no high-effort meal; each becomes the everyday dish the
    // graph ranks best for its day, as `plan week` picks.
    let heavy: Vec<Row> = meals_between(store, &first, &sunday)?
        .into_iter()
        .filter(|m| home_planned(m) && m["effort"] == "high" && !is_free(m))
        .collect();
    for m in &heavy {
        plan::cancel(store, &text(m, "meal"))?;
    }
    // The fun dish holds its stock before the replacements are ranked, so
    // none of them counts it as free.
    reserve(store, date)?;
    let mut ranker = plan::Ranker::load(store, &w)?;
    let swaps = heavy
        .iter()
        .map(|m| (m, "swapped", "a busy day gets an everyday dish"));
    let fills = vacated.iter().map(|m| {
        (
            m,
            "filled",
            "the fun dish left a busy day: an everyday dish takes its time",
        )
    });
    for (m, change, why) in swaps.chain(fills) {
        let day = text(m, "date");
        let week = plan::week_dishes(store, &day)?;
        let by = match ranker.best("low", &day, &week) {
            Some(pick) => {
                ranker.take(&pick, &day);
                let added = plan::add(store, &pick.dish, &day, m["time"].as_str())?;
                let mut by = pick.to_json();
                by["meal"] = added["meal"].clone();
                by
            }
            None => Json::Null,
        };
        changes.push(json!({"change": change, "meal": m["meal"], "dish": m["dish"], "at": at(m), "by": by, "why": why}));
    }

    let on = meals_between(store, &first, &sunday)?;
    let fun_row = match &fun_meal {
        Some(id) => on.iter().find(|m| m["meal"] == *id),
        None => on
            .iter()
            .find(|m| home_planned(m) && m["effort"] == "high" && is_free(m)),
    }
    .cloned();

    let next = next_trip(&sunday, &profile.shop_days);
    let due: Vec<Lot> = stock(store, Some(date), &w)?
        .into_iter()
        .filter(|l| l.use_by < next)
        .collect();
    let mut answer = build(store, &profile, date, &next, shop, buy, "weekend", true)?;

    let meals = answer["meals"].as_array().cloned().unwrap_or_default();
    let pos = |id: &Json| meals.iter().position(|m| m["meal"] == *id);
    let use_up: Vec<Json> = due
        .iter()
        .map(|l| {
            let taken: Vec<Json> = answer["allocation"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["lot"] == json!(l.id))
                .map(|a| {
                    let m = pos(&a["meal"]).map_or(Json::Null, |p| meals[p].clone());
                    json!({"meal": a["meal"], "date": a["date"], "time": m["time"], "dish": m["dish"], "servings": a["servings"]})
                })
                .collect();
            let used: f64 = taken.iter().filter_map(|t| t["servings"].as_f64()).sum();
            json!({
                "lot": l.id, "name": l.name, "ingredient": l.ingredient, "slot": l.slot, "use_by": l.use_by,
                "servings_left": l.left, "taken_by": taken, "untaken": round3(l.left - used),
            })
        })
        .collect();

    let (mut overlap, mut fun_only) = (Vec::new(), Vec::new());
    let mut later_meals = 0;
    if let Some(f) = &fun_row {
        let at_fun = pos(&f["meal"]);
        later_meals = meals
            .iter()
            .enumerate()
            .filter(|(p, m)| Some(*p) > at_fun && m["out"] != true)
            .count();
        for line in answer["lines"].as_array().into_iter().flatten() {
            let serves = line["serves"].as_array().cloned().unwrap_or_default();
            let for_fun: f64 = serves
                .iter()
                .filter(|s| s["meal"] == f["meal"])
                .filter_map(|s| s["servings"].as_f64())
                .sum();
            if for_fun <= EPS {
                continue;
            }
            let later: Vec<Json> = serves
                .iter()
                .filter(|s| pos(&s["meal"]) > at_fun)
                .cloned()
                .collect();
            let summary = json!({"ingredient": line["ingredient"], "packs": line["packs"], "cost": line["cost"], "fun_servings": for_fun});
            if later.is_empty() {
                fun_only.push(summary);
            } else {
                let mut summary = summary;
                summary["later"] = json!(later);
                overlap.push(summary);
            }
        }
    }

    if let Some(f) = &fun_row
        && later_meals == 0
        && let Some(warnings) = answer["warnings"].as_array_mut()
    {
        warnings.push(json!(format!(
            "Nothing is planned at home after {} before the next trip on {next}: plan the coming days (`pvsc plan week`) so the list is not for one recipe.",
            f["dish"].as_str().unwrap_or_default()
        )));
    }
    answer["weekend"] = json!({
        "days": days.iter().map(|(d, day)| json!({"day": d, "date": day, "busy": busy.contains(d)})).collect::<Vec<_>>(),
        "busy": busy,
        "next_week": text(row, "monday"),
        "on": on,
    });
    answer["fun"] = fun_row.map_or(Json::Null, Json::Object);
    answer["changes"] = json!(changes);
    answer["use_up"] = json!(use_up);
    answer["overlap"] = json!(overlap);
    answer["fun_only"] = json!(fun_only);
    answer["later_meals"] = json!(later_meals);
    answer["rules"]["weekend"] = json!({
        "busy": "a busy weekend day keeps no high-effort meal: each becomes the everyday dish plan week would rank best for that day (stock due, ingredients shared with the week, pairings)",
        "fun": "the fun dish is planned on a free weekend day unless it already is: a free time first, dinner first, else in place of a planned home meal, high effort first; a busy day it moves from gets an everyday dish in its time",
        "use_up": "lots in stock due before the next trip, with the planned meals that take them and the servings no meal takes",
        "overlap": "a line is overlap only when it feeds the fun dish and a planned meal after it; fun_only lines feed the fun dish alone",
    });
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meals::{Leftover, Shortfall};
    use crate::testing::kitchen_with;

    /// Tuesday: with the default shop days (tue, sat) the next trip is Saturday.
    const TUESDAY: &str = "2026-12-08";

    #[test]
    fn day_of_week_and_next_trip_match_the_engine() {
        // Every day of four years and a bit, from just before a leap day:
        // the store's calendar is the reference for ours.
        let start = "2024-02-27";
        let mut store = Store::open(":memory:").unwrap();
        let calendar = store
            .rows(
                "UNWIND range(0, 1500) AS n WITH n, date($start) + duration({days: n}) AS d
                 RETURN n, toString(d) AS date, d.dayOfWeek AS dow ORDER BY n",
                json!({"start": start}),
            )
            .unwrap();
        assert_eq!(calendar.len(), 1501);
        let dates: Vec<String> = calendar.iter().map(|day| text(day, "date")).collect();
        let days: Vec<String> = ["tue", "sat"].iter().map(|d| d.to_string()).collect();
        for (n, day) in calendar.iter().enumerate() {
            let date = &dates[n];
            assert_eq!(json!(day_of_week(date)), day["dow"], "{date}");
            assert_eq!(&add_days(start, i64::try_from(n).unwrap()), date);
            if n > 0 {
                assert_eq!(add_days(date, -1), dates[n - 1], "the day before {date}");
            }
            // The next trip is the first later Tuesday (2) or Saturday (6).
            let later = (n + 1..calendar.len())
                .find(|&k| calendar[k]["dow"] == 2 || calendar[k]["dow"] == 6);
            if let Some(trip) = later {
                assert_eq!(next_trip(date, &days), dates[trip], "after {date}");
            }
        }
        assert_eq!(next_trip("2026-12-31", &days), "2027-01-02");
        assert_eq!(
            next_trip("2026-12-31", &[]),
            "2027-01-07",
            "no shop day: a week later"
        );
    }

    fn line<'a>(list: &'a Json, ingredient: &str) -> Option<&'a Json> {
        list["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["ingredient"] == ingredient)
    }

    fn names(list: &Json) -> Vec<String> {
        list["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| text_of(&l["ingredient"]))
            .collect()
    }

    #[test]
    fn the_window_runs_to_the_next_shop_day() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-11", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-12", None).unwrap(); // the next trip's day: not this list
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["trip"]["next_trip"], "2026-12-12");
        assert_eq!(
            list["trip"]["covers"],
            json!({"from": TUESDAY, "to": "2026-12-11"})
        );
        assert_eq!(list["trip"]["store"], "Kroger");
        assert_eq!(list["meals"].as_array().unwrap().len(), 1);
        assert_eq!(list["basis"], "planned");
        // Saturday's trip runs to Tuesday.
        let list = pcsv(&mut store, "2026-12-12", None, ListMode::Preview).unwrap();
        assert_eq!(list["trip"]["next_trip"], "2026-12-15");
        // No shop days: a week.
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some(""),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap()["trip"]["next_trip"],
            "2026-12-15"
        );
    }

    #[test]
    fn whole_packs_fewest_lines_and_the_premium_total() {
        let mut store = kitchen_with(&[]);
        // Fried rice names eggs, rice, soy sauce and any vegetable; tacos name
        // tortillas and salsa and take any protein and any vegetable.
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-10", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        // The tacos' protein joins the eggs already on the list: no new line.
        let eggs = line(&list, "eggs").unwrap();
        assert_eq!(eggs["packs"], json!(1));
        assert_eq!(eggs["servings_needed"], json!(2.0));
        assert_eq!(eggs["serves"].as_array().unwrap().len(), 2);
        // Both meals' vegetables share one line: the cheapest a pack, cucumbers.
        let vegetables: Vec<&Json> = list["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|l| l["slot"] == "vegetable")
            .collect();
        assert_eq!(vegetables.len(), 1, "{list}");
        assert_eq!(vegetables[0]["ingredient"], "cucumbers");
        assert_eq!(
            vegetables[0]["packs"],
            json!(1),
            "a pack holds two servings"
        );
        assert_eq!(
            names(&list),
            [
                "eggs",
                "flour tortillas",
                "rice",
                "cucumbers",
                "salsa",
                "soy sauce"
            ]
        );
        assert_eq!(list["count"], json!(6));
        assert_eq!(
            list["total"],
            json!(13.54),
            "3.29 + 2.49 + 2.19 + 0.79 + 2.29 + 2.49"
        );
        assert!(list["premium"]["total"].as_f64().unwrap() > list["total"].as_f64().unwrap());
        assert_eq!(list["premium"]["store"], "Whole Foods");
        assert_eq!(list["premium"]["lines"].as_array().unwrap().len(), 6);
        assert_eq!(list["search"]["exact"], true);
        assert_eq!(list["empty"], false);

        // A premium week shops Whole Foods.
        plan::week(&mut store, TUESDAY, Some("premium")).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["trip"]["store"], "Whole Foods");
        assert_eq!(list["total"], list["premium"]["total"]);
        assert_eq!(
            pcsv(&mut store, TUESDAY, Some("aldi"), ListMode::Preview)
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
    }

    #[test]
    fn stock_first_due_first_and_in_date_on_the_meal() {
        // Eggs keep 35 days; the lettuce bought on 12-01 is due 12-08.
        let mut store = kitchen_with(&[
            ("eggs", "2026-12-01"),      // lot-1, 6 servings
            ("rice", "2026-12-01"),      // lot-2
            ("soy sauce", "2026-12-01"), // lot-3
            ("lettuce", "2026-12-01"),   // lot-4, due 12-08
            ("carrots", "2026-12-06"),   // lot-5
            ("eggs", "2026-12-07"),      // lot-6, due later than lot-1
        ]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["empty"], true, "{list}");
        assert_eq!(list["lines"], json!([]));
        assert!(list["message"].as_str().unwrap().contains("nothing to buy"));
        let alloc = list["allocation"].as_array().unwrap();
        let lot_for = |slot: &str| alloc.iter().find(|a| a["slot"] == slot).unwrap()["lot"].clone();
        assert_eq!(lot_for("protein"), "lot-1", "the eggs due first");
        assert_eq!(
            lot_for("vegetable"),
            "lot-5",
            "the lettuce is out of date on the meal's day"
        );
    }

    #[test]
    fn a_leftover_covers_a_slot_need() {
        // The grocery loop: ramen's pork broth (a sauce) covers a rice bowl's sauce.
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-06"),
            ("chicken thighs", "2026-12-08"),
            ("rice", "2026-12-08"),
            ("carrots", "2026-12-08"),
        ]);
        let broth = Leftover {
            name: "pork broth",
            servings: 1.0,
            slot: Some("sauce"),
            ..Default::default()
        };
        crate::meals::ate(
            &mut store,
            &["lot-1".to_string()],
            "2026-12-06",
            None,
            None,
            Some(&broth),
        )
        .unwrap();
        plan::add(&mut store, "rice bowl", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["empty"], true, "{list}");
        let sauce = list["allocation"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["slot"] == "sauce")
            .unwrap()
            .clone();
        assert_eq!(sauce["name"], "pork broth");
        assert_eq!(sauce["lot"], "lot-5");
    }

    #[test]
    fn slot_needs_skip_dislikes_the_diet_and_slow_ingredients() {
        let mut store = kitchen_with(&[("pork belly", "2026-12-08")]); // 120 minutes: too slow for tacos
        store.run("MERGE (p:Person {name: 'me'}) WITH p MATCH (i:Ingredient {name: 'cucumbers'}) CREATE (p)-[:DISLIKES]->(i)", Json::Null).unwrap();
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("pescatarian"),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "tacos", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        let protein = list["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["slot"] == "protein")
            .unwrap();
        assert_eq!(
            protein["ingredient"], "black beans",
            "cheapest allowed, on sale: {list}"
        );
        assert!(line(&list, "cucumbers").is_none(), "disliked");
        assert!(
            list["allocation"].as_array().unwrap().is_empty(),
            "the pork belly is too slow and not pescatarian"
        );
        let vegetable = list["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["slot"] == "vegetable")
            .unwrap();
        assert_eq!(
            vegetable["ingredient"], "green onions",
            "the cheapest pack once cucumbers are out"
        );
    }

    #[test]
    fn a_lot_bought_after_the_meal_does_not_cover_it() {
        let mut store = kitchen_with(&[("eggs", "2026-12-20")]);
        plan::add(&mut store, "fried rice", TUESDAY, None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            line(&list, "eggs").is_some(),
            "the eggs come on 12-20: {list}"
        );
        assert!(list["allocation"].as_array().unwrap().is_empty());
    }

    #[test]
    fn a_later_need_takes_a_lot_an_earlier_need_can_replace() {
        // One serving of chickpeas due 12-11, frozen chicken thighs (15
        // minutes), rice, tortillas, salsa, lettuce and carrots. The rice
        // bowl (20 minutes) takes either protein; the big salad (10) only
        // the chickpeas.
        let mut store = kitchen_with(&[
            ("canned chickpeas", "2026-12-07"), // lot-1
            ("rice", "2026-12-07"),
            ("flour tortillas", "2026-12-07"),
            ("salsa", "2026-12-07"),
            ("lettuce", "2026-12-07"),
            ("carrots", "2026-12-07"),
        ]);
        store.run("MATCH (l:Lot {id: 'lot-1'}) SET l.servings_left = 1.0, l.use_by = date('2026-12-11')", Json::Null).unwrap();
        kitchen::add(
            &mut store,
            NewLot {
                ingredient: "chicken thighs",
                location: Some("Freezer"),
                date: Some("2026-12-07"),
                ..Default::default()
            },
        )
        .unwrap(); // lot-7
        plan::add(&mut store, "rice bowl", TUESDAY, Some("lunch")).unwrap();
        plan::add(&mut store, "big salad", TUESDAY, Some("dinner")).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["lines"], json!([]), "{list}");
        assert_eq!(list["unmet"], json!([]));
        let protein = |meal: &str| {
            list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["meal"] == meal && a["slot"] == "protein")
                .unwrap()["lot"]
                .clone()
        };
        assert_eq!(
            protein("meal-1"),
            "lot-7",
            "the rice bowl gives up the chickpeas for the chicken"
        );
        assert_eq!(protein("meal-2"), "lot-1");
    }

    #[test]
    fn a_leftover_never_fills_a_named_need() {
        // The braised pork left by a meal provides pork belly; the dish still buys raw pork belly.
        let mut store = kitchen_with(&[("pork belly", "2026-12-07")]); // lot-1, 3 servings
        let braised = Leftover {
            name: "braised pork",
            servings: 2.0,
            slot: Some("protein"),
            ..Default::default()
        };
        crate::meals::ate(
            &mut store,
            &["lot-1".to_string()],
            "2026-12-07",
            None,
            None,
            Some(&braised),
        )
        .unwrap(); // lot-2
        let meal = plan::add(&mut store, "braised pork belly", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["lot"] != "lot-2"),
            "{list}"
        );
        assert!(line(&list, "pork belly").is_some());
        // Nor does eating the planned dish take it for the pork belly.
        let err = crate::meals::ate_planned(
            &mut store,
            meal["meal"].as_str().unwrap(),
            &["lot-2".to_string()],
            "2026-12-09",
            None,
            None,
            None,
            Shortfall::Allow,
        );
        assert!(err.unwrap_err().to_string().contains("fills none"));
    }

    #[test]
    fn a_named_need_the_diet_leaves_out_is_unmet() {
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("vegan"),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "ramen from scratch", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            line(&list, "eggs").is_none() && line(&list, "pork bones").is_none(),
            "{list}"
        );
        let unmet: Vec<&str> = list["unmet"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["why"].as_str().unwrap())
            .collect();
        assert!(
            unmet
                .iter()
                .any(|w| w.contains("vegan diet leaves out eggs")),
            "{unmet:?}"
        );
        assert!(
            unmet
                .iter()
                .any(|w| w.contains("vegan diet leaves out pork bones")),
            "{unmet:?}"
        );
    }

    #[test]
    fn cancelling_the_last_planned_meal_saves_the_whole_list() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let shown = cancel_with_list(&mut store, "meal-1", TUESDAY, None).unwrap();
        assert_eq!(
            shown["after"]["lines"],
            json!([]),
            "no fallback to the slot targets: {shown}"
        );
        assert_eq!(shown["after"]["basis"], "planned");
        assert_eq!(shown["added"], json!([]));
        assert_eq!(shown["saved"], shown["before"]["total"]);
        assert!(shown["saved"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn freed_is_what_no_planned_meal_takes_after_the_cancel() {
        // Two chickpea wraps for two share the chickpeas (2 servings) and the tortillas (5).
        let mut store = kitchen_with(&[
            ("canned chickpeas", "2026-12-07"),
            ("flour tortillas", "2026-12-07"),
        ]);
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "chickpea wrap", "2026-12-09", None).unwrap();
        plan::add(&mut store, "chickpea wrap", "2026-12-10", None).unwrap();
        let shown = cancel_with_list(&mut store, "meal-1", TUESDAY, None).unwrap();
        // The other wrap now takes the chickpeas; only two tortillas go free.
        assert_eq!(
            shown["freed"],
            json!([{"lot": "lot-2", "name": "flour tortillas", "ingredient": "flour tortillas", "use_by": "2026-12-21", "servings": 2.0}]),
            "{shown}"
        );
        assert!(
            shown["dropped"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["ingredient"] == "canned chickpeas")
        );
    }

    #[test]
    fn disliked_stock_does_not_count_toward_a_slot_target() {
        let mut store = kitchen_with(&[("eggs", TUESDAY)]);
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["targets"]["protein"]["in_stock"], json!(["eggs"]));
        learning::dislike(&mut store, "eggs").unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(
            list["targets"]["protein"]["in_stock"],
            json!([]),
            "{}",
            list["targets"]
        );
        assert_eq!(
            list["targets"]["protein"]["buy"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn the_list_answers_the_weeks_budget() {
        let mut store = kitchen_with(&[("salsa", "2026-12-07")]); // $2.29, Monday of the trip's week
        profile::set(
            &mut store,
            &profile::Answers {
                budget: Some(10.0),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        let total = list["total"].as_f64().unwrap();
        assert_eq!(list["budget"]["week"], json!(10.0));
        assert_eq!(list["budget"]["spent_before"], json!(2.29));
        assert_eq!(list["budget"]["this_list"], list["total"]);
        assert!((list["budget"]["left"].as_f64().unwrap() - (10.0 - 2.29 - total)).abs() < 0.005);
        assert!(
            list["warnings"][0]
                .as_str()
                .unwrap()
                .contains("past the $10.00 budget"),
            "{list}"
        );
        profile::set(
            &mut store,
            &profile::Answers {
                budget: Some(100.0),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap()["warnings"],
            json!([])
        );
    }

    #[test]
    fn reservations_follow_plans_and_stock() {
        let mut store = kitchen_with(&[]);
        let reserved = |store: &mut Store| {
            store
                .rows("MATCH (m:Meal)-[r:PLANS_TO_USE]->(l:Lot) RETURN m.id AS meal, l.id AS lot, r.servings AS servings, r.slot AS slot, r.need AS need ORDER BY lot", Json::Null)
                .unwrap()
        };
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert!(reserved(&mut store).is_empty(), "nothing in stock");
        kitchen::add(
            &mut store,
            NewLot {
                ingredient: "eggs",
                date: Some(TUESDAY),
                ..Default::default()
            },
        )
        .unwrap();
        kitchen::add(
            &mut store,
            NewLot {
                ingredient: "carrots",
                date: Some(TUESDAY),
                ..Default::default()
            },
        )
        .unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert_eq!(
            json!(reserved(&mut store)),
            json!([
                {"meal": "meal-1", "lot": "lot-1", "servings": 1.0, "slot": "protein", "need": "eggs"},
                {"meal": "meal-1", "lot": "lot-2", "servings": 1.0, "slot": "vegetable", "need": "any vegetable"},
            ])
        );
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert!(
            reserved(&mut store)
                .iter()
                .all(|r| r["servings"] == json!(2.0)),
            "servings for the household"
        );
        let held = held(&mut store, None, None).unwrap();
        let (lots, uncovered) = &held["meal-1"];
        assert_eq!(lots.len(), 2);
        assert_eq!(
            uncovered
                .iter()
                .map(|u| text_of(&u["need"]))
                .collect::<Vec<_>>(),
            ["rice", "soy sauce"]
        );
        plan::cancel(&mut store, "meal-1").unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert!(
            reserved(&mut store).is_empty(),
            "a cancelled meal holds nothing"
        );
    }

    #[test]
    fn a_liked_dearer_ingredient_does_not_beat_a_cheaper_one() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "tacos", "2026-12-09", None).unwrap();
        let before = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        let cheapest = before["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["slot"] == "protein")
            .unwrap()["ingredient"]
            .clone();
        assert_ne!(cheapest, "chicken thighs", "{before}");
        // Chicken rated 5, eggs rated 1: chicken's lift is +0.5. Bin what is left so stock covers nothing.
        let mut history = |ingredient: &str, score: i64| {
            let lot = kitchen::add(
                &mut store,
                NewLot {
                    ingredient,
                    date: Some("2026-12-01"),
                    ..Default::default()
                },
            )
            .unwrap();
            let lot = text_of(&lot[0]["lot"]);
            let meal = crate::meals::ate(
                &mut store,
                std::slice::from_ref(&lot),
                "2026-12-01",
                None,
                None,
                None,
            )
            .unwrap();
            learning::rate(&mut store, &text_of(&meal["meal"]), score).unwrap();
            kitchen::bin(&mut store, &lot, None, "2026-12-01").unwrap();
        };
        history("chicken thighs", 5);
        history("eggs", 1);
        // Chicken is liked but dearer: the cheaper protein stays.
        let after = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        let protein = after["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["slot"] == "protein")
            .unwrap();
        assert_eq!(protein["ingredient"], cheapest, "{after}");
        assert_eq!(after["total"], before["total"]);
    }

    #[test]
    fn a_disliked_ingredient_is_never_bought_and_bored_of_stock_waits() {
        let mut store = kitchen_with(&[("black beans", "2026-12-08")]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        learning::dislike(&mut store, "eggs").unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(line(&list, "eggs").is_none(), "{list}");
        assert!(
            list["unmet"][0]["why"]
                .as_str()
                .unwrap()
                .contains("dislike eggs"),
            "{list}"
        );

        let mut store = kitchen_with(&[("black beans", "2026-12-08")]);
        plan::add(&mut store, "tacos", "2026-12-09", None).unwrap();
        learning::bored(&mut store, "black beans", TUESDAY, 2).unwrap(); // through the meal's day
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["ingredient"] != "black beans"),
            "{list}"
        );
        assert!(line(&list, "black beans").is_none());
        learning::bored(&mut store, "black beans", TUESDAY, 1).unwrap(); // through the trip's day only
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["ingredient"] == "black beans"),
            "{list}"
        );
    }

    #[test]
    fn nothing_planned_falls_back_to_slot_targets() {
        let mut store = kitchen_with(&[("rice", "2026-12-08"), ("chicken thighs", "2026-12-01")]); // chicken past
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["basis"], "targets");
        let t = &list["targets"];
        assert_eq!(t["carb"]["in_stock"], json!(["rice"]));
        assert_eq!(t["carb"]["buy"].as_array().unwrap().len(), 1);
        assert_eq!(t["protein"]["buy"].as_array().unwrap().len(), 2);
        assert_eq!(t["vegetable"]["buy"].as_array().unwrap().len(), 3);
        assert_eq!(t["sauce"]["buy"].as_array().unwrap().len(), 2);
        assert_eq!(list["count"], json!(8));
        assert!(
            list["lines"]
                .as_array()
                .unwrap()
                .iter()
                .all(|l| l["packs"] == 1 && l["why"] == "slot target")
        );
        assert!(
            line(&list, "pork bones").is_none(),
            "within the profile's minutes"
        );
        // Each pick after the first pairs strongly with stock or an earlier pick.
        let pairs = store
            .scalar(
                "UNWIND $names AS n MATCH (i:Ingredient {name: n})
                 RETURN count(CASE WHEN EXISTS { MATCH (i)-[:PAIRS_WITH]-(o:Ingredient) WHERE o.name IN $names OR o.name = 'rice' } THEN 1 END)",
                json!({"names": names(&list)}),
            )
            .unwrap();
        assert_eq!(pairs, json!(8));

        // A week out buys nothing.
        plan::week(&mut store, TUESDAY, Some("out")).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["basis"], "planned");
        assert_eq!(list["empty"], true);
        assert!(list["message"].as_str().unwrap().contains("out"));
    }

    #[test]
    fn buying_the_list_makes_a_pcsv_trip_in_its_week() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Buy).unwrap();
        let bought = list["bought"].as_array().unwrap();
        assert_eq!(bought.len(), list["count"].as_u64().unwrap() as usize);
        let trip = kitchen::trip(&mut store, "trip-2026-12-08-kroger").unwrap();
        assert!(
            (trip["total"].as_f64().unwrap() - list["total"].as_f64().unwrap()).abs() < 1e-9,
            "{trip:?} {list}"
        );
        let row = store
            .rows("MATCH (w:Week)-[:HAS]->(t:Trip {id: 'trip-2026-12-08-kroger'}) RETURN t.kind AS kind, toString(w.start) AS week", Json::Null)
            .unwrap();
        assert_eq!(json!(row), json!([{"kind": "pcsv", "week": "2026-12-07"}]));
        // Bought: the same plan now needs nothing.
        assert_eq!(
            pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap()["empty"],
            true
        );
    }

    #[test]
    fn a_purchase_that_would_spoil_before_its_meal_is_frozen_or_waits() {
        // One shop day: Tuesday's list runs to the next Tuesday. Roast chicken
        // on Monday 12-14 is six days after the trip.
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "roast chicken and potatoes", "2026-12-14", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Buy).unwrap();
        assert_eq!(list["trip"]["next_trip"], "2026-12-15");
        // Chicken keeps 2 days in the fridge and 270 frozen: it goes in the freezer.
        let chicken = line(&list, "chicken thighs").unwrap();
        assert_eq!(chicken["keep_in"], "Freezer", "{list}");
        assert_eq!(
            chicken["windows"][0]["thaw_on"], "2026-12-13",
            "the day before the meal"
        );
        let bought = list["bought"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["ingredient"] == "chicken thighs")
            .unwrap();
        assert_eq!(bought["location"], "Freezer");
        assert_eq!(
            bought["thaw"],
            json!(format!(
                "pvsc kitchen move {} --to=Fridge --date=2026-12-13",
                text_of(&bought["lot"])
            ))
        );
        let lot = kitchen::lot_by_id(&mut store, bought["lot"].as_str().unwrap(), TUESDAY).unwrap();
        assert_eq!(lot["thaw_on"], "2026-12-13", "kept on the lot");
        assert_eq!(line(&list, "potatoes").unwrap()["keep_in"], "Pantry");
        assert_eq!(list["unmet"], json!([]), "{list}");
        // Rerun: the frozen chicken covers the meal, so nothing is bought twice.
        let again = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(again["lines"], json!([]), "{again}");

        // Braised pork belly then: its bok choy keeps 4 days and does not
        // freeze, so the dish cannot be made from this trip.
        plan::add(
            &mut store,
            "braised pork belly",
            "2026-12-14",
            Some("lunch"),
        )
        .unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        let unmet = list["unmet"].as_array().unwrap();
        assert_eq!(unmet.len(), 1, "{list}");
        assert_eq!(unmet[0]["need"]["slot"], "vegetable");
        assert!(
            unmet[0]["why"]
                .as_str()
                .unwrap()
                .contains("spoil before the meal on 2026-12-14"),
            "{}",
            unmet[0]["why"]
        );
    }

    #[test]
    fn a_meal_with_an_unmet_need_buys_nothing_and_frees_its_stock() {
        // The trip on Tuesday 12-08 runs to the next Tuesday. Braised pork
        // belly on Sunday 12-13 needs bok choy, which keeps 4 days and does
        // not freeze; fried rice on 12-09 needs rice and soy sauce too.
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        let belly =
            plan::add(&mut store, "braised pork belly", "2026-12-13", None).unwrap()["meal"]
                .clone();
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert!(
            line(&list, "pork belly").is_none()
                && line(&list, "ginger").is_none()
                && line(&list, "bok choy").is_none(),
            "{list}"
        );
        assert!(
            line(&list, "rice").is_some() && line(&list, "soy sauce").is_some(),
            "the fried rice still buys: {list}"
        );
        let unstocked = list["unstocked"].as_array().unwrap();
        assert_eq!(unstocked.len(), 1, "{list}");
        assert_eq!(unstocked[0]["meal"], belly);
        assert_eq!(unstocked[0]["dish"], "braised pork belly");
        assert_eq!(unstocked[0]["unmet"][0]["need"], "bok choy");
        assert_eq!(
            unstocked[0]["next"][0],
            json!(format!("pvsc plan cancel {}", belly.as_str().unwrap()))
        );
        assert!(
            list["message"].as_str().unwrap().contains("unstocked"),
            "{}",
            list["message"]
        );
        assert!(list["lines"].as_array().unwrap().iter().all(|l| {
            l["serves"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["meal"] != belly)
        }));

        // Stock it held goes to the other meals: rice in stock covers the fried rice, not the pork belly.
        let mut store = kitchen_with(&[("rice", TUESDAY)]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        plan::add(&mut store, "braised pork belly", "2026-12-09", None).unwrap(); // bok choy keeps: stocked
        plan::add(&mut store, "braised pork belly", "2026-12-13", None).unwrap(); // not stocked
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["unstocked"].as_array().unwrap().len(), 1, "{list}");
        assert!(
            list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["date"] == "2026-12-09"),
            "{list}"
        );
    }

    #[test]
    fn an_opened_can_serves_only_meals_within_its_fridge_days() {
        // One shop day, Monday. Bean quesadilla on 12-08 and 12-13: one can
        // (two servings) would cover both, but opened on 12-08 it keeps to 12-12.
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("mon"),
                ..Default::default()
            },
        )
        .unwrap();
        let first = plan::add(&mut store, "bean quesadilla", "2026-12-08", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        let second = plan::add(&mut store, "bean quesadilla", "2026-12-13", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        let list = pcsv(&mut store, "2026-12-07", None, ListMode::Buy).unwrap();
        let beans = line(&list, "black beans").unwrap();
        assert_eq!(beans["packs"], json!(2), "{beans}");
        assert_eq!(beans["windows"].as_array().unwrap().len(), 2);
        reserve(&mut store, "2026-12-07").unwrap();
        let held = |store: &mut Store, meal: &str| held(store, None, None).unwrap()[meal].clone();
        let (lots, uncovered) = held(&mut store, &first);
        assert!(uncovered.is_empty(), "{lots:?} {uncovered:?}");
        let ids: Vec<String> = lots.iter().map(|l| text_of(&l["lot"])).collect();
        crate::meals::ate_planned(
            &mut store,
            &first,
            &ids,
            "2026-12-08",
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        reserve(&mut store, "2026-12-08").unwrap();
        let (lots, uncovered) = held(&mut store, &second);
        assert!(
            uncovered.is_empty(),
            "the meal on 12-13 is still covered: {lots:?} {uncovered:?}"
        );
        let ids: Vec<String> = lots.iter().map(|l| text_of(&l["lot"])).collect();
        crate::meals::ate_planned(
            &mut store,
            &second,
            &ids,
            "2026-12-13",
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
    }

    #[test]
    fn a_frozen_line_thaws_per_window() {
        // One shop day, Tuesday. Roast chicken on 12-08 and 12-12: chicken
        // keeps 2 days in the Fridge, so each meal gets its own pack and thaw.
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        let first =
            plan::add(&mut store, "roast chicken and potatoes", TUESDAY, None).unwrap()["meal"]
                .as_str()
                .unwrap()
                .to_string();
        let second = plan::add(&mut store, "roast chicken and potatoes", "2026-12-12", None)
            .unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        let list = pcsv(&mut store, TUESDAY, None, ListMode::Buy).unwrap();
        let chicken = line(&list, "chicken thighs").unwrap();
        assert_eq!(chicken["keep_in"], "Freezer");
        let thaws: Vec<&str> = chicken["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["thaw_on"].as_str().unwrap())
            .collect();
        assert_eq!(thaws, [TUESDAY, "2026-12-11"], "{chicken}");
        let bought: Vec<&Json> = list["bought"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["ingredient"] == "chicken thighs")
            .collect();
        assert_eq!(bought.len(), 2);
        assert_eq!(bought[1]["thaw_on"], "2026-12-11", "the 12-12 meal's pack");
        let (a, b) = (text_of(&bought[0]["lot"]), text_of(&bought[1]["lot"]));
        kitchen::move_lot(&mut store, &a, "Fridge", TUESDAY).unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        let covered =
            |store: &mut Store, meal: &str| held(store, None, None).unwrap()[meal].1.is_empty();
        assert!(covered(&mut store, &first) && covered(&mut store, &second));
        kitchen::move_lot(&mut store, &b, "Fridge", "2026-12-11").unwrap();
        reserve(&mut store, "2026-12-11").unwrap();
        assert!(
            covered(&mut store, &second),
            "after both thaws the 12-12 meal is covered"
        );
        let holds = held(&mut store, None, None).unwrap()[&second].0.clone();
        assert!(holds.iter().any(|h| h["lot"] == json!(b)), "{holds:?}");
    }

    #[test]
    fn a_pin_must_fit_and_goes_first_not_alone() {
        // Tacos on 12-09 take any protein. The black beans (lot-2) are
        // pinned, but the person is bored of them through the meal's day;
        // the chicken (lot-1, due first) fits.
        let mut store = kitchen_with(&[("chicken thighs", TUESDAY), ("black beans", TUESDAY)]);
        let meal = plan::add(&mut store, "tacos", "2026-12-09", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        store
            .run("MATCH (m:Meal {id: $m}), (l:Lot {id: 'lot-2'}) CREATE (m)-[:SWAP {need: 'any protein', slot: 'protein'}]->(l)", json!({"m": meal}))
            .unwrap();
        learning::bored(&mut store, "black beans", TUESDAY, 2).unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        let protein = |store: &mut Store| {
            store.scalar("MATCH (:Meal {id: $m})-[:PLANS_TO_USE {need: 'any protein'}]->(l:Lot) RETURN collect(l.id)", json!({"m": meal})).unwrap()
        };
        assert_eq!(
            protein(&mut store),
            json!(["lot-1"]),
            "the bored-of pin is not used"
        );
        // No longer bored: the pin goes first, before the chicken due sooner.
        store
            .run("MATCH (:Person)-[b:BORED_OF]->() DELETE b", Json::Null)
            .unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert_eq!(protein(&mut store), json!(["lot-2"]));
    }

    #[test]
    fn reserve_and_the_list_give_stock_alike_and_overdue_meals_hold_nothing() {
        for days in ["", "tue,sat"] {
            // One serving of eggs for two meals that could take it.
            let mut store = kitchen_with(&[("eggs", TUESDAY)]);
            store
                .run(
                    "MATCH (l:Lot {id: 'lot-1'}) SET l.servings_left = 1.0",
                    Json::Null,
                )
                .unwrap();
            profile::set(
                &mut store,
                &profile::Answers {
                    shop_days: Some(days),
                    ..Default::default()
                },
            )
            .unwrap();
            plan::add(&mut store, "rice bowl", "2026-12-09", None).unwrap();
            plan::add(&mut store, "fried rice", "2026-12-10", None).unwrap();
            reserve(&mut store, TUESDAY).unwrap();
            let reserved = store
                .rows("MATCH (m:Meal)-[r:PLANS_TO_USE]->(l:Lot) RETURN m.id AS meal, l.id AS lot, r.need AS need, r.servings AS servings ORDER BY meal, lot, need", Json::Null)
                .unwrap();
            let list = pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap();
            let mut allocated: Vec<Json> = list["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| json!({"meal": a["meal"], "lot": a["lot"], "need": a["need"], "servings": a["servings"]}))
                .collect();
            allocated
                .sort_by_key(|a| (text_of(&a["meal"]), text_of(&a["lot"]), text_of(&a["need"])));
            assert_eq!(json!(reserved), json!(allocated), "shop days {days:?}");
            assert_eq!(
                reserved[0]["meal"], "meal-2",
                "the fried rice names the eggs: {reserved:?}"
            );
        }
        // A meal planned before the day holds nothing.
        let mut store = kitchen_with(&[("eggs", "2026-12-01")]);
        plan::add(&mut store, "fried rice", "2026-12-05", None).unwrap();
        reserve(&mut store, TUESDAY).unwrap();
        assert_eq!(
            store
                .scalar("MATCH ()-[r:PLANS_TO_USE]->() RETURN count(r)", Json::Null)
                .unwrap(),
            json!(0)
        );
        assert_eq!(overdue(&mut store, TUESDAY).unwrap()[0]["meal"], "meal-1");
    }

    #[test]
    fn a_leftover_from_something_bored_of_does_not_fill_a_slot_need() {
        // A carb leftover made from chicken and rice; the person is bored of chicken.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-07"),
            ("rice", "2026-12-07"),
            ("lettuce", TUESDAY),
            ("canned chickpeas", TUESDAY),
            ("tahini", TUESDAY),
        ]);
        let bowl = Leftover {
            name: "chicken rice",
            servings: 1.0,
            slot: Some("carb"),
            ..Default::default()
        };
        let made = crate::meals::ate(
            &mut store,
            &["lot-1".to_string(), "lot-2".to_string()],
            "2026-12-07",
            None,
            None,
            Some(&bowl),
        )
        .unwrap();
        let leftover = made["leftover"]["lot"].clone();
        assert_eq!(made["leftover"]["ingredient"], "rice");
        plan::add(&mut store, "big salad", "2026-12-09", None).unwrap();
        let carb = |store: &mut Store| -> Vec<Json> {
            pcsv(store, TUESDAY, None, ListMode::Preview).unwrap()["allocation"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|a| a["slot"] == "carb")
                .map(|a| a["lot"].clone())
                .collect()
        };
        assert_eq!(
            carb(&mut store),
            std::slice::from_ref(&leftover),
            "not bored yet: the leftover fills the carb"
        );
        learning::bored(&mut store, "chicken thighs", TUESDAY, 3).unwrap();
        assert!(
            !carb(&mut store).contains(&leftover),
            "bored of the chicken in it"
        );
    }

    #[test]
    fn the_fun_dish_holds_its_stock_before_the_replacement_is_ranked() {
        // One serving of eggs: the ramen needs it. A busy Saturday holds the
        // ramen, which moves to Sunday; the everyday dish for Saturday must
        // not count the eggs as free.
        let mut store = kitchen_with(&[("eggs", "2026-12-11")]);
        store
            .run(
                "MATCH (l:Lot {id: 'lot-1'}) SET l.servings_left = 1.0",
                Json::Null,
            )
            .unwrap();
        plan::add(&mut store, "ramen from scratch", SATURDAY, None).unwrap();
        let list = weekend(
            &mut store,
            SATURDAY,
            Some("sat"),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        assert_eq!(list["fun"]["date"], "2026-12-13", "{list}");
        let filled = list["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["change"] == "filled")
            .unwrap()
            .clone();
        let uses = filled["by"]["uses"].as_array().unwrap();
        assert!(
            uses.iter().all(|u| u["lot"] != "lot-1"),
            "the eggs are the ramen's: {filled}"
        );
    }

    #[test]
    fn a_trip_shops_premium_when_a_meal_it_covers_is_in_a_premium_week() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "tacos", "2026-12-09", None).unwrap();
        assert_eq!(
            pcsv(&mut store, TUESDAY, None, ListMode::Preview).unwrap()["trip"]["store"],
            "Kroger"
        );
        // Saturday's trip is in a home week but covers Monday 12-14, in a premium week.
        plan::week(&mut store, "2026-12-14", Some("premium")).unwrap();
        let list = pcsv(&mut store, SATURDAY, None, ListMode::Preview).unwrap();
        assert_eq!(list["trip"]["covers"]["to"], "2026-12-14");
        assert_eq!(list["trip"]["store"], "Whole Foods", "{list}");
        assert_eq!(list["total"], list["premium"]["total"]);
    }

    #[test]
    fn cancelling_a_meal_shows_what_drops_off() {
        let mut store = kitchen_with(&[("rice", "2026-12-08")]);
        let rice = plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-10", None).unwrap();
        let meal = rice["meal"].as_str().unwrap();
        let shown = cancel_with_list(&mut store, meal, TUESDAY, None).unwrap();
        assert_eq!(shown["meal"]["status"], "cancelled");
        let of = |key: &str| -> Vec<String> {
            shown[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| text_of(&d["ingredient"]))
                .collect()
        };
        // Without the fried rice, the tacos' protein no longer rides on the
        // eggs: the cheaper black beans come on instead.
        assert_eq!(of("dropped"), ["eggs", "soy sauce"], "{shown}");
        assert_eq!(of("added"), ["black beans"], "{shown}");
        assert_eq!(
            shown["added"][0]["packs_before"],
            json!(0),
            "black beans came onto the list"
        );
        assert_eq!(shown["added"][0]["packs_after"], json!(1));
        assert!(
            shown["added"][0]["dollars"].as_f64().unwrap() > 0.0,
            "the dollars it adds"
        );
        assert_eq!(
            shown["dropped"][0]["packs_after"],
            json!(0),
            "eggs left the list"
        );
        assert_eq!(
            shown["freed"].as_array().unwrap()[0]["lot"],
            "lot-1",
            "the rice the fried rice would have used"
        );
        assert!(shown["saved"].as_f64().unwrap() > 0.0);
        assert_eq!(shown["before"]["lines"].as_array().unwrap().len(), 5);
        assert_eq!(shown["after"]["lines"].as_array().unwrap().len(), 4);
        assert_eq!(
            cancel_with_list(&mut store, meal, TUESDAY, None)
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
    }

    /// The weekend trip: Saturday; the next trip after Sunday is Tuesday.
    const SATURDAY: &str = "2026-12-12";

    fn ingredients(list: &Json, key: &str) -> Vec<String> {
        list[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| text_of(&l["ingredient"]))
            .collect()
    }

    #[test]
    fn the_fun_dish_is_planned_and_overlap_needs_a_later_meal() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-14", None).unwrap(); // Monday, before Tuesday's trip
        let list = weekend(
            &mut store,
            SATURDAY,
            Some(""),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        assert_eq!(list["trip"]["kind"], "weekend");
        assert_eq!(list["trip"]["next_trip"], "2026-12-15");
        let changes = list["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 1, "{list}");
        assert_eq!(changes[0]["change"], "planned");
        assert_eq!(
            changes[0]["at"],
            json!({"date": SATURDAY, "time": "dinner"})
        );
        assert_eq!(list["fun"]["dish"], "ramen from scratch");
        assert_eq!(list["weekend"]["on"].as_array().unwrap().len(), 1);
        // Eggs, soy sauce and the green onions also feed Monday's fried rice;
        // the rest is for the ramen alone. Rice is for the fried rice alone.
        assert_eq!(
            ingredients(&list, "overlap"),
            ["eggs", "green onions", "soy sauce"],
            "{list}"
        );
        assert_eq!(
            ingredients(&list, "fun_only"),
            ["pork bones", "bread flour", "kombu"]
        );
        assert_eq!(list["overlap"][1]["later"][0]["dish"], "fried rice");
        assert!(line(&list, "rice").is_some());
        assert_eq!(list["later_meals"], json!(1));
        assert_eq!(list["warnings"], json!([]));

        // Rerunning changes nothing and finds the same fun meal.
        let again = weekend(
            &mut store,
            SATURDAY,
            Some(""),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        assert_eq!(again["changes"], json!([]));
        assert_eq!(again["fun"]["meal"], list["fun"]["meal"]);

        // With nothing after it, the list is for one recipe: it says so.
        plan::cancel(&mut store, "meal-1").unwrap();
        let alone = weekend(
            &mut store,
            SATURDAY,
            Some(""),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        assert_eq!(alone["overlap"], json!([]));
        assert_eq!(alone["later_meals"], json!(0));
        assert!(
            alone["warnings"][0].as_str().unwrap().contains("plan week"),
            "{alone}"
        );
    }

    #[test]
    fn busy_days_lose_high_effort_and_the_fun_dish_moves_to_a_free_day() {
        let mut store = kitchen_with(&[]);
        plan::week(&mut store, SATURDAY, None).unwrap(); // high-effort dinners on Saturday and Sunday
        let before = plan::list(&mut store, Some(SATURDAY), Some("2026-12-13")).unwrap();
        let high: Vec<&Row> = before.iter().filter(|m| m["effort"] == "high").collect();
        assert_eq!(high.len(), 2);
        // Ramen on the busy Saturday, in place of whatever the week planned.
        assert_eq!(high[0]["date"], SATURDAY);
        plan::cancel(&mut store, &text(high[0], "meal")).unwrap();
        plan::add(
            &mut store,
            "ramen from scratch",
            SATURDAY,
            high[0]["time"].as_str(),
        )
        .unwrap();
        let list = weekend(
            &mut store,
            SATURDAY,
            Some("sat"),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        let on = list["weekend"]["on"].as_array().unwrap();
        assert_eq!(on.len(), 4, "lunch and dinner on both days: {list}");
        let saturday: Vec<&Json> = on.iter().filter(|m| m["date"] == SATURDAY).collect();
        assert!(
            saturday.iter().all(|m| m["effort"] == "low"),
            "the busy day keeps no high effort: {list}"
        );
        assert_eq!(list["fun"]["date"], "2026-12-13");
        assert_eq!(list["fun"]["time"], "dinner");
        assert_eq!(list["fun"]["dish"], "ramen from scratch");
        let kinds: Vec<String> = list["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| text_of(&c["change"]))
            .collect();
        // Ramen moves off Saturday, and an everyday dish fills its time.
        assert_eq!(kinds, ["moved", "replaced", "planned", "filled"]);
        assert_eq!(list["weekend"]["busy"], json!(["sat"]));
        // Rerunning changes nothing.
        let again = weekend(
            &mut store,
            SATURDAY,
            Some("sat"),
            Some("ramen from scratch"),
            None,
            ListMode::Preview,
        )
        .unwrap();
        assert_eq!(again["changes"], json!([]), "{again}");

        // Both days busy: nowhere for a fun dish, and nothing is written.
        let count = |store: &mut Store| {
            store
                .scalar(
                    "MATCH (m:Meal {status: 'planned'}) RETURN count(m)",
                    Json::Null,
                )
                .unwrap()
        };
        let n = count(&mut store);
        let err = weekend(
            &mut store,
            SATURDAY,
            Some("sat,sun"),
            Some("miso salmon with sweet potatoes"),
            None,
            ListMode::Preview,
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert_eq!(count(&mut store), n);
        assert_eq!(
            weekend(
                &mut store,
                SATURDAY,
                Some("mon"),
                None,
                None,
                ListMode::Preview
            )
            .unwrap_err()
            .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            weekend(
                &mut store,
                SATURDAY,
                None,
                Some("lasagne"),
                None,
                ListMode::Preview
            )
            .unwrap_err()
            .code(),
            "DISH_NOT_FOUND"
        );
        // The profile's busy days are the default; weekdays among them do not count.
        profile::set(
            &mut store,
            &profile::Answers {
                busy_days: Some("wed,sun"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            busy_weekend(None, &profile::get(&mut store).unwrap().0).unwrap(),
            ["sun"]
        );
    }

    #[test]
    fn use_up_names_the_lots_due_before_the_next_trip_and_who_takes_them() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-11"), // lot-1, 3 servings, due 12-13
            ("lettuce", "2026-12-06"),        // lot-2, 4 servings, due 12-13
            ("rice", "2026-12-06"),           // lot-3, keeps: not due
        ]);
        plan::add(&mut store, "roast chicken and potatoes", SATURDAY, None).unwrap();
        plan::add(&mut store, "fried rice", "2026-12-13", Some("lunch")).unwrap();
        let list = weekend(&mut store, SATURDAY, Some(""), None, None, ListMode::Buy).unwrap();
        // No --fun: the high-effort meal already planned on a free day.
        assert_eq!(list["fun"]["dish"], "roast chicken and potatoes");
        assert_eq!(list["changes"], json!([]));
        let use_up = list["use_up"].as_array().unwrap();
        assert_eq!(
            use_up
                .iter()
                .map(|u| text_of(&u["lot"]))
                .collect::<Vec<_>>(),
            ["lot-1", "lot-2"],
            "{list}"
        );
        assert_eq!(
            use_up[0]["taken_by"][0]["dish"],
            "roast chicken and potatoes"
        );
        assert_eq!(use_up[0]["untaken"], json!(2.0));
        assert_eq!(use_up[1]["taken_by"][0]["dish"], "fried rice");
        assert_eq!(use_up[1]["untaken"], json!(3.0));
        // Nothing the roast buys feeds the fried rice after it.
        assert_eq!(list["overlap"], json!([]));
        assert_eq!(
            ingredients(&list, "fun_only"),
            ["potatoes", "carrots", "greek yogurt", "garlic"]
        );
        // Bought: a weekend trip.
        let kind = store
            .scalar(
                "MATCH (t:Trip {id: 'trip-2026-12-12-kroger'}) RETURN t.kind",
                Json::Null,
            )
            .unwrap();
        assert_eq!(kind, "weekend");
        assert_eq!(
            list["bought"].as_array().unwrap().len(),
            list["count"].as_u64().unwrap() as usize
        );
    }
}
