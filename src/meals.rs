//! Meals: what was eaten at home, from which lots and at what cost; meals
//! eaten out; and the leftovers a meal makes.
//!
//! `(Meal)-[:USED {servings, slot, prep}]->(Lot)` records what a home meal
//! took. A leftover is a lot of its own: `(Meal)-[:LEFT]->(Lot)`, with
//! `(Lot)-[:MADE_FROM {servings}]->(Lot)` for the servings each source lot
//! gave it and `(Lot)-[:PROVIDES {slot}]->(Ingredient)` for what it counts as
//! (a broth from pork bones is a sauce, never a store product). Every lot
//! carries the dollars it held when new (`cost`) and its servings then, so a
//! serving's price is `cost / servings`: a bought lot's from the trip, a
//! leftover's inherited from what it was made from. A meal's cost is the price
//! of every serving it used.

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::kitchen::{self, LOT_INGREDIENT, location_name};
use crate::store::{Row, Store};
use crate::{plan, profile};

/// The times of day a meal can be eaten, in order.
pub const MEAL_TIMES: &[&str] = &["breakfast", "lunch", "dinner"];

/// The slots a leftover can count as, most important first: the default is
/// the first one its source lots fill.
pub const LEFTOVER_SLOTS: &[&str] = &["protein", "carb", "vegetable", "sauce"];

/// Days a leftover keeps, by location. Leftovers keep nowhere else.
pub const LEFTOVER_DAYS: &[(&str, i64)] = &[("Fridge", 4), ("Freezer", 60)];

/// Minutes to reheat a leftover: it is already cooked.
pub const LEFTOVER_MINUTES: i64 = 5;

/// A leftover a meal leaves.
#[derive(Debug, Clone, Default)]
// An options struct the CLI (main.rs, its own crate) builds with a struct
// literal, which #[non_exhaustive] forbids from another crate.
// ast-grep-ignore: non-exhaustive-pub-struct
pub struct Leftover<'input> {
    pub name: &'input str,
    pub servings: f64,
    /// The Fridge when absent.
    pub location: Option<&'input str>,
    /// The slot it counts as; when absent, the most important slot its
    /// source lots fill.
    pub slot: Option<&'input str>,
    /// The lots it was made from; the meal's lots when absent.
    pub made_from: Option<Vec<String>>,
}

/// What each lot is: its slot (a leftover's own), ingredient, preps (none
/// for a leftover), minutes, servings left and price per serving.
fn lot_facts(store: &mut Store, ids: &[String]) -> Result<Vec<Row>> {
    let found = store.rows(
        &format!(
            "UNWIND $ids AS id
             MATCH (l:Lot {{id: id}}), {LOT_INGREDIENT}
             RETURN l.id AS lot, l.kind AS kind, coalesce(l.slot, i.slot) AS slot, i.name AS ingredient,
                    CASE WHEN l.kind = 'leftover' THEN [] ELSE i.preps END AS preps,
                    coalesce(l.minutes, i.minutes) AS minutes, l.servings_left AS left,
                    l.cost / l.servings AS per_serving, toString(l.use_by) AS use_by,
                    toString(coalesce(l.bought, l.made)) AS since"
        ),
        json!({"ids": ids}),
    )?;
    if let Some(missing) = ids
        .iter()
        .find(|id| !found.iter().any(|r| r["lot"] == json!(id)))
    {
        return Err(Error::not_found("lot", missing.as_str()));
    }
    Ok(ids
        .iter()
        .filter_map(|id| found.iter().find(|r| r["lot"] == json!(id)).cloned())
        .collect())
}

/// Refuse a meal time that is not one of `MEAL_TIMES`.
pub fn check_time(time: &str) -> Result<()> {
    if MEAL_TIMES.contains(&time) {
        Ok(())
    } else {
        Err(Error::invalid(
            format!("unknown meal time {time:?}"),
            format!("Use one of {}.", MEAL_TIMES.join(", ")),
        ))
    }
}

fn num(row: &Row, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(0.0)
}

const EPS: f64 = 1e-9;

/// One need of a planned meal's dish, servings for the whole household.
#[derive(Debug, Clone)]
struct DishNeed {
    slot: String,
    /// `None`: any ingredient of the slot.
    ingredient: Option<String>,
    servings: f64,
    /// The lot `pvsc swap --use` put in the need's place, if any.
    pin: Option<String>,
}

impl DishNeed {
    /// Whether this lot (a `lot_facts` row) can fill the need: its slot, and
    /// for a named need a bought lot of that ingredient (a leftover that
    /// provides it is cooked food, not the raw ingredient), or the lot
    /// swapped in for the need.
    fn fits(&self, r: &Row) -> bool {
        r["slot"].as_str() == Some(self.slot.as_str())
            && (self
                .ingredient
                .as_deref()
                .is_none_or(|i| r["kind"] == "bought" && r["ingredient"].as_str() == Some(i))
                || self
                    .pin
                    .as_ref()
                    .is_some_and(|p| r["lot"].as_str() == Some(p.as_str())))
    }

    fn json(&self) -> Json {
        json!({"slot": self.slot, "ingredient": self.ingredient, "servings": self.servings})
    }
}

/// A planned meal's dish: its name, its needs for the household, and
/// whether it may be eaten with needs missing (`--partial`).
#[derive(Debug, Clone)]
struct DishNeeds {
    name: String,
    needs: Vec<DishNeed>,
    partial: bool,
}

/// The lot ids without repeats, first one kept.
fn distinct(lots: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in lots {
        if !out.contains(l) {
            out.push(l.clone());
        }
    }
    out
}

/// Refuse a lot (a `lot_facts` row) past its use-by on `date`, or not yet in
/// the kitchen then.
fn check_dates(found: &[Row], date: &str) -> Result<()> {
    for r in found {
        let (lot, use_by, since) = (
            r["lot"].as_str().unwrap_or_default(),
            r["use_by"].as_str().unwrap_or_default(),
            r["since"].as_str().unwrap_or_default(),
        );
        if use_by < date {
            return Err(Error::invalid(
                format!("{lot} was due on {use_by}, before the meal on {date}"),
                format!(
                    "Bin it with `pvsc bin {lot} --date={date}`, and pick lots in date from `pvsc kitchen --date={date}`."
                ),
            ));
        }
        if since > date {
            return Err(Error::invalid(
                format!("{lot} came into the kitchen on {since}, after the meal on {date}"),
                "Give the meal's day with --date, or pick lots that were in the kitchen on that day from `pvsc kitchen`.",
            ));
        }
    }
    Ok(())
}

/// The servings each lot gives a meal, and the needs the lots could not
/// cover (each with the servings it still lacks).
struct Portions {
    given: Vec<f64>,
    missing: Vec<DishNeed>,
}

/// The servings each lot gives the meal. With a dish's needs, each need
/// takes its servings from the lots in the order given, named needs first:
/// a named need from lots of its ingredient, an any-ingredient need from
/// lots of its slot. A lot that fits a need already covered, or no need,
/// gives nothing (it may still go into the dish's leftover). Every lot of a
/// meal with no dish gives the household's servings, or what it has left if
/// less.
fn servings_per_lot(found: &[Row], needs: Option<&[DishNeed]>, people: f64) -> Portions {
    let mut left: Vec<f64> = found.iter().map(|r| num(r, "left")).collect();
    let mut taken = vec![0.0; found.len()];
    let mut missing = Vec::new();
    for named in [true, false] {
        let pass_needs = needs
            .into_iter()
            .flatten()
            .filter(|n| n.ingredient.is_some() == named);
        for need in pass_needs {
            let mut lacking = need.servings;
            for (k, r) in found.iter().enumerate() {
                if lacking <= EPS || left[k] <= EPS || !need.fits(r) {
                    continue;
                }
                let take = lacking.min(left[k]);
                left[k] -= take;
                taken[k] += take;
                lacking -= take;
            }
            if lacking > EPS {
                missing.push(DishNeed {
                    servings: lacking,
                    ..need.clone()
                });
            }
        }
    }
    let given = taken
        .iter()
        .zip(found)
        .map(|(t, r)| match needs {
            Some(_) => *t,
            None => num(r, "left").min(people),
        })
        .collect();
    Portions { given, missing }
}

/// Record a home meal made from these lots: a `Meal` node that `USED` each
/// lot, with the slot it filled and, for a vegetable, how it was prepared.
/// Each lot gives the profile's servings, or what it has left if that is
/// less. A lot named twice counts once; a lot past its use-by on `date`, or
/// not yet in the kitchen then, is refused. With a leftover, the leftover
/// takes up to its servings of each ingredient it is made from, from those
/// lots in order, after the meal.
pub fn ate(
    store: &mut Store,
    lots: &[String],
    date: &str,
    time: Option<&str>,
    prep: Option<&str>,
    leftover: Option<&Leftover>,
) -> Result<Row> {
    let (id, seq) = plan::next_meal(store)?;
    record(
        store,
        &id,
        seq,
        lots,
        date,
        time.unwrap_or("dinner"),
        prep,
        leftover,
        None,
    )
}

/// Whether a planned meal may be eaten with a need left short (`--partial`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortfall {
    /// Refuse lots that leave a need short.
    Refuse,
    /// Record the meal and list what is missing.
    Allow,
}

/// Eat a planned meal: the same as `ate`, but the planned `Meal` becomes the
/// eaten one, keeping its dish and, when `time` is absent, its time. The
/// lots give the dish's servings per person times the household: each need
/// from the lots in the order given (see `servings_per_lot`). A lot that
/// fills none of the dish's needs is refused, and so is a meal whose lots
/// leave a need short, unless `Shortfall::Allow`: then the answer lists what was
/// `missing`. With no `leftover`, the dish's own leftover (ramen leaves pork
/// broth) is kept, made only from the lots of the ingredients the dish names
/// for it (the pork bones and the kombu), never from the rest of the meal's
/// lots.
#[allow(clippy::too_many_arguments)]
pub fn ate_planned(
    store: &mut Store,
    meal: &str,
    lots: &[String],
    date: &str,
    time: Option<&str>,
    prep: Option<&str>,
    leftover: Option<&Leftover>,
    shortfall: Shortfall,
) -> Result<Row> {
    let partial = shortfall == Shortfall::Allow;
    let planned = plan::planned(store, meal)?;
    if planned["out"] == true {
        return Err(Error::invalid(
            format!("{meal} is planned as a meal out"),
            format!("Record it with `pvsc ate --out --meal={meal} --cost=<usd>`."),
        ));
    }
    let dish = store.rows(
        "MATCH (:Meal {id: $id})-[:OF_DISH]->(d:Dish)
         RETURN d.name AS dish, d.leftover AS name, d.leftover_slot AS slot, d.leftover_servings AS servings,
                coalesce(d.leftover_from, []) AS from,
                [(d)-[r:NEEDS]->(x) | {slot: r.slot, ingredient: CASE WHEN x:Slot THEN null ELSE x.name END, servings: r.servings,
                                       pin: head([(:Meal {id: $id})-[s:SWAP]->(p:Lot)
                                                  WHERE s.need = CASE WHEN x:Slot THEN 'any ' + r.slot ELSE x.name END | p.id])}] AS needs",
        json!({"id": meal}),
    )?;
    let people = profile::weights(store)?.servings;
    let mut needs: Vec<DishNeed> = dish
        .first()
        .and_then(|d| d["needs"].as_array())
        .into_iter()
        .flatten()
        .map(|n| DishNeed {
            slot: n["slot"].as_str().unwrap_or_default().to_string(),
            ingredient: n["ingredient"].as_str().map(str::to_string),
            servings: n["servings"].as_f64().unwrap_or(0.0) * people,
            pin: n["pin"].as_str().map(str::to_string),
        })
        .collect();
    needs.sort_by(|a, b| (&a.slot, &a.ingredient).cmp(&(&b.slot, &b.ingredient)));
    // The dish's own leftover: from the lots of the ingredients it names, as
    // many servings as each of them still holds after the meal, up to the
    // dish's; none when one of them is short.
    let own = match dish
        .first()
        .filter(|d| d["name"].is_string() && leftover.is_none())
    {
        Some(d) => {
            let from: Vec<&str> = d["from"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .collect();
            let facts = lot_facts(store, &distinct(lots))?;
            let given = servings_per_lot(&facts, Some(&needs), people).given;
            let spare = |name: &str| -> f64 {
                facts
                    .iter()
                    .zip(&given)
                    .filter(|(r, _)| r["ingredient"] == name)
                    .map(|(r, g)| (num(r, "left") - g).max(0.0))
                    .sum()
            };
            let servings = from
                .iter()
                .map(|f| spare(f))
                .fold(num(d, "servings"), f64::min);
            let sources: Vec<String> = facts
                .iter()
                .filter(|r| r["ingredient"].as_str().is_some_and(|i| from.contains(&i)))
                .filter_map(|r| r["lot"].as_str().map(str::to_string))
                .collect();
            (servings > EPS).then(|| Leftover {
                name: d["name"].as_str().unwrap_or_default(),
                servings,
                slot: d["slot"].as_str(),
                made_from: Some(sources),
                ..Default::default()
            })
        }
        None => None,
    };
    let time = time
        .or(planned["time"].as_str())
        .unwrap_or("dinner")
        .to_string();
    let (_, seq) = plan::next_meal(store)?;
    let dish = DishNeeds {
        name: dish
            .first()
            .and_then(|d| d["dish"].as_str())
            .unwrap_or(meal)
            .to_string(),
        needs,
        partial,
    };
    record(
        store,
        meal,
        seq,
        lots,
        date,
        &time,
        prep,
        leftover.or(own.as_ref()),
        Some(&dish),
    )
}

/// Write a home meal under `id` (new, or a planned one becoming eaten) with
/// a fresh `seq`, so the rotation sees it as the latest.
#[allow(clippy::too_many_arguments)]
fn record(
    store: &mut Store,
    id: &str,
    seq: i64,
    lots: &[String],
    date: &str,
    time: &str,
    prep: Option<&str>,
    leftover: Option<&Leftover>,
    dish: Option<&DishNeeds>,
) -> Result<Row> {
    if lots.is_empty() {
        return Err(Error::invalid(
            "a meal needs at least one lot",
            "Pass the lot ids `pvsc suggest` gave, or --out --cost=<usd> for a meal out.",
        ));
    }
    check_time(time)?;
    let w = profile::weights(store)?;
    let lots = distinct(lots);
    let found = lot_facts(store, &lots)?;
    check_dates(&found, date)?;
    if let Some(d) = dish
        && let Some(r) = found.iter().find(|r| !d.needs.iter().any(|n| n.fits(r)))
    {
        return Err(Error::invalid(
            format!(
                "{} ({}) fills none of the needs of {}",
                r["lot"].as_str().unwrap_or_default(),
                r["ingredient"].as_str().unwrap_or_default(),
                d.name
            ),
            format!("Drop it, or see what {} needs with `pvsc dishes`.", d.name),
        ));
    }
    let Portions { given, missing } =
        servings_per_lot(&found, dish.map(|d| d.needs.as_slice()), w.servings);
    if let Some(d) = dish
        && !missing.is_empty()
        && !d.partial
    {
        let short: Vec<String> = missing
            .iter()
            .map(|n| {
                format!(
                    "{} ({}) {} serving(s)",
                    n.ingredient.as_deref().unwrap_or("any"),
                    n.slot,
                    n.servings
                )
            })
            .collect();
        return Err(Error::invalid(
            format!("these lots leave {} short: {}", d.name, short.join(", ")),
            "Add lots that fill them from `pvsc kitchen`, or pass --partial to record the meal without them.",
        ));
    }
    let mut uses = Vec::new();
    let mut minutes = 0;
    let mut cost = 0.0;
    for (r, servings) in found.iter().zip(given) {
        let left = num(r, "left");
        if left <= 0.0 {
            return Err(Error::invalid(
                format!("{} is used up", r["lot"]),
                "Pick lots with servings left from `pvsc kitchen`.",
            ));
        }
        if servings <= EPS {
            continue; // a need it fits was already covered: kept for the leftover, not eaten
        }
        let preps: Vec<&str> = r["preps"]
            .as_array()
            .map(|a| a.iter().filter_map(Json::as_str).collect())
            .unwrap_or_default();
        let this_prep = if preps.is_empty() {
            None
        } else {
            let p = prep.unwrap_or(preps[0]);
            if !preps.contains(&p) {
                return Err(Error::invalid(
                    format!("{} cannot be prepared {p:?}", r["lot"]),
                    format!("Use one of {}.", preps.join(", ")),
                ));
            }
            minutes = minutes.max(crate::suggest::prep_minutes(p));
            Some(p)
        };
        minutes = minutes.max(r["minutes"].as_i64().unwrap_or(0));
        cost += servings * num(r, "per_serving");
        uses.push(
            json!({"lot": r["lot"], "slot": r["slot"], "prep": this_prep, "servings": servings}),
        );
    }
    if uses.is_empty() {
        return Err(Error::invalid(
            "the meal eats none of these lots",
            "Pass lots that fill the dish's needs, from `pvsc kitchen`.",
        ));
    }
    let made = leftover
        .map(|l| plan_leftover(store, l, &lots, &uses, date))
        .transpose()?;

    // A planned meal keeps its dish's effort; any other home meal is low effort.
    store.run(
        "MERGE (m:Meal {id: $id})
         SET m.seq = $seq, m.date = date($date), m.time = $time, m.status = 'eaten', m.out = false,
             m.effort = coalesce(m.effort, 'low'), m.minutes = $minutes, m.cost = $cost
         WITH m
         UNWIND $uses AS u
         MATCH (l:Lot {id: u.lot})
         CREATE (m)-[:USED {servings: u.servings, slot: u.slot, prep: u.prep}]->(l)
         SET l.servings_left = l.servings_left - u.servings",
        json!({"id": id, "seq": seq, "date": date, "time": time, "minutes": minutes, "cost": cost, "uses": uses}),
    )?;
    plan::link_week(store, id)?;
    let mut taken: Vec<String> = uses
        .iter()
        .filter_map(|u| u["lot"].as_str().map(str::to_string))
        .collect();
    let leftover_row = match made {
        Some(plan) => {
            taken.extend(
                plan.takes
                    .iter()
                    .filter_map(|t| t["lot"].as_str().map(str::to_string)),
            );
            Some(make_leftover(store, id, date, plan)?)
        }
        None => None,
    };
    let opened = kitchen::open_taken(store, &distinct(&taken), date)?;
    let rows = store.rows(
        &format!(
            "MATCH (m:Meal {{id: $id}})-[u:USED]->(l:Lot), {LOT_INGREDIENT}
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             WITH m, d, u, l, i ORDER BY u.slot
             RETURN m.id AS meal, m.status AS status, toString(m.date) AS date, m.time AS time, m.minutes AS minutes,
                    round(m.cost, 2) AS cost, d.name AS dish,
                    collect({{slot: u.slot, ingredient: coalesce(l.name, i.name), lot: l.id, prep: u.prep,
                              servings: u.servings, servings_left: l.servings_left, use_by: toString(l.use_by)}}) AS used"
        ),
        json!({"id": id}),
    )?;
    let mut row = rows
        .into_iter()
        .next()
        .ok_or_else(|| Error::not_found("meal", id))?;
    row.insert("leftover".into(), json!(leftover_row));
    row.insert("opened".into(), json!(opened));
    if dish.is_some() {
        row.insert(
            "missing".into(),
            Json::Array(missing.iter().map(DishNeed::json).collect()),
        );
    }
    Ok(row)
}

/// A checked leftover, ready to write.
struct LeftoverPlan {
    name: String,
    /// The servings asked for, and the servings it has: fewer when a source
    /// ingredient holds less.
    asked: f64,
    servings: f64,
    location: &'static str,
    days: i64,
    slot: String,
    ingredient: Json,
    /// `{lot, servings}` taken from each source lot.
    takes: Vec<Json>,
    cost: f64,
}

/// Check a leftover before anything is written: where it keeps, the slot it
/// counts as, the ingredient it provides, and what it takes from each source.
/// A source named twice counts once; a source past its use-by on `date`, or
/// not yet in the kitchen then, is refused. One serving of a leftover is one
/// serving of each source ingredient, so it has the servings asked for or,
/// when a source ingredient holds less after the meal, that less.
fn plan_leftover(
    store: &mut Store,
    l: &Leftover,
    meal_lots: &[String],
    uses: &[Json],
    date: &str,
) -> Result<LeftoverPlan> {
    let name = l.name.trim();
    if name.is_empty() {
        return Err(Error::invalid(
            "a leftover needs a name",
            "Pass --leftover=<name>, like \"pork broth\".",
        ));
    }
    if !(l.servings > 0.0 && l.servings.is_finite()) {
        return Err(Error::invalid(
            format!("leftover servings must be above zero, got {}", l.servings),
            "Pass --leftover-servings with a positive number.",
        ));
    }
    let location = location_name(l.location.unwrap_or("Fridge"))?;
    let days = LEFTOVER_DAYS
        .iter()
        .find(|(loc, _)| *loc == location)
        .map(|(_, d)| *d)
        .ok_or_else(|| {
            Error::invalid(
                format!("leftovers do not keep in the {location}"),
                "Use --leftover-location=Fridge or Freezer.",
            )
        })?;
    let sources = distinct(l.made_from.as_deref().unwrap_or(meal_lots));
    if sources.is_empty() {
        return Err(Error::invalid(
            "a leftover is made from at least one lot",
            "Pass --made-from=<lot,lot>, or leave it out to use the meal's lots.",
        ));
    }
    let facts = lot_facts(store, &sources)?;
    check_dates(&facts, date)?;
    let slot_of = |r: &Row| r["slot"].as_str().unwrap_or_default().to_string();
    let slot = match l.slot {
        Some(s) if LEFTOVER_SLOTS.contains(&s) => s.to_string(),
        Some(s) => {
            return Err(Error::invalid(
                format!("a leftover cannot count as {s:?}"),
                format!("Use one of {}.", LEFTOVER_SLOTS.join(", ")),
            ));
        }
        None => LEFTOVER_SLOTS
            .iter()
            .find(|s| facts.iter().any(|r| slot_of(r) == **s))
            .map(|s| s.to_string())
            .ok_or_else(|| {
                Error::invalid(
                    "the source lots fill no PCSV slot",
                    "Pass --leftover-slot=<slot>.",
                )
            })?,
    };
    // The ingredient it provides: a source in that slot, else the most important source.
    let rank = |r: &Row| {
        if slot_of(r) == slot {
            0
        } else {
            1 + LEFTOVER_SLOTS
                .iter()
                .position(|s| *s == slot_of(r))
                .unwrap_or(LEFTOVER_SLOTS.len())
        }
    };
    let ingredient = facts
        .iter()
        .min_by_key(|r| rank(r))
        .map(|r| r["ingredient"].clone())
        .unwrap_or(Json::Null);
    // What each source lot holds after the meal, and each source ingredient in all its lots.
    let ingredient_of = |r: &Row| r["ingredient"].as_str().unwrap_or_default().to_string();
    let spare: Vec<f64> = facts
        .iter()
        .map(|r| {
            let eaten: f64 = uses
                .iter()
                .filter(|u| u["lot"] == r["lot"])
                .map(|u| u["servings"].as_f64().unwrap_or(0.0))
                .sum();
            (num(r, "left") - eaten).max(0.0)
        })
        .collect();
    let mut held: Vec<(String, f64)> = Vec::new();
    for (r, s) in facts.iter().zip(&spare) {
        match held.iter_mut().find(|(i, _)| *i == ingredient_of(r)) {
            Some((_, total)) => *total += s,
            None => held.push((ingredient_of(r), *s)),
        }
    }
    let (short, least) = held.iter().fold((None, l.servings), |(who, min), (i, s)| {
        if *s < min {
            (Some(i.as_str()), *s)
        } else {
            (who, min)
        }
    });
    if least <= EPS {
        return Err(Error::invalid(
            format!(
                "nothing of {} is left to make {name} from",
                short.unwrap_or_default()
            ),
            "Leave that lot out of --made-from, or make the leftover from lots with servings left after the meal.",
        ));
    }
    // Exactly that many servings of each source ingredient, from its lots in order.
    let mut wanted: Vec<(String, f64)> = held.iter().map(|(i, _)| (i.clone(), least)).collect();
    let mut takes = Vec::new();
    let mut cost = 0.0;
    for (r, s) in facts.iter().zip(&spare) {
        let Some((_, want)) = wanted.iter_mut().find(|(i, _)| *i == ingredient_of(r)) else {
            continue;
        };
        let take = want.min(*s);
        *want -= take;
        if take <= EPS {
            continue;
        }
        cost += take * num(r, "per_serving");
        takes.push(json!({"lot": r["lot"], "servings": take}));
    }
    Ok(LeftoverPlan {
        name: name.to_string(),
        asked: l.servings,
        servings: least,
        location,
        days,
        slot,
        ingredient,
        takes,
        cost,
    })
}

fn make_leftover(store: &mut Store, meal: &str, date: &str, plan: LeftoverPlan) -> Result<Row> {
    let id = kitchen::next_lot_id(store)?;
    store.run(
        "MATCH (m:Meal {id: $meal}), (loc:Location {name: $location}), (i:Ingredient {name: $ingredient})
         CREATE (l:Lot {id: $id, kind: 'leftover', name: $name, slot: $slot, servings: $servings, servings_left: $servings,
                        cost: $cost, minutes: $minutes, made: date($date), use_by: date($date) + duration({days: $days})})
         CREATE (m)-[:LEFT]->(l), (l)-[:IN]->(loc), (l)-[:PROVIDES {slot: $slot}]->(i)
         WITH l
         UNWIND $takes AS t
         MATCH (src:Lot {id: t.lot})
         CREATE (l)-[:MADE_FROM {servings: t.servings}]->(src)
         SET src.servings_left = src.servings_left - t.servings",
        json!({
            "meal": meal, "location": plan.location, "ingredient": plan.ingredient, "id": id, "name": plan.name,
            "slot": plan.slot, "servings": plan.servings, "cost": plan.cost, "minutes": LEFTOVER_MINUTES,
            "date": date, "days": plan.days, "takes": plan.takes,
        }),
    )?;
    let mut row = kitchen::lot_by_id(store, &id, date)?;
    row.insert("made_from".into(), json!(plan.takes));
    if plan.servings < plan.asked - EPS {
        row.insert("servings_asked".into(), json!(plan.asked));
    }
    Ok(row)
}

/// Record a meal eaten out, with what it cost.
pub fn ate_out(store: &mut Store, date: &str, time: Option<&str>, cost: f64) -> Result<Row> {
    let (id, seq) = plan::next_meal(store)?;
    record_out(store, &id, seq, date, time.unwrap_or("dinner"), cost)
}

/// Eat a planned meal out: a planned meal out, or a planned dish eaten out
/// instead (it loses its dish). Keeps the planned time when `time` is absent.
pub fn ate_out_planned(
    store: &mut Store,
    meal: &str,
    date: &str,
    time: Option<&str>,
    cost: f64,
) -> Result<Row> {
    let planned = plan::planned(store, meal)?;
    let time = time
        .or(planned["time"].as_str())
        .unwrap_or("dinner")
        .to_string();
    let (_, seq) = plan::next_meal(store)?;
    record_out(store, meal, seq, date, &time, cost)
}

fn record_out(
    store: &mut Store,
    id: &str,
    seq: i64,
    date: &str,
    time: &str,
    cost: f64,
) -> Result<Row> {
    check_time(time)?;
    if !(cost >= 0.0 && cost.is_finite()) {
        return Err(Error::invalid(
            format!("cost must be zero or more, got {cost}"),
            "Pass --cost=<usd>, like --cost=14.50.",
        ));
    }
    store.run(
        "MERGE (m:Meal {id: $id})
         SET m.seq = $seq, m.date = date($date), m.time = $time, m.status = 'out', m.out = true, m.cost = $cost
         REMOVE m.effort, m.minutes
         WITH m
         OPTIONAL MATCH (m)-[dish:OF_DISH]->()
         DELETE dish",
        json!({"id": id, "seq": seq, "date": date, "time": time, "cost": cost}),
    )?;
    plan::link_week(store, id)?;
    let rows = store.rows(
        "MATCH (m:Meal {id: $id})
         RETURN m.id AS meal, m.status AS status, toString(m.date) AS date, m.time AS time, round(m.cost, 2) AS cost",
        json!({"id": id}),
    )?;
    rows.into_iter()
        .next()
        .ok_or_else(|| Error::not_found("meal", id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kitchen_with;

    const TODAY: &str = "2026-12-06";

    fn ids(lots: &[&str]) -> Vec<String> {
        lots.iter().map(|s| s.to_string()).collect()
    }

    fn count(store: &mut Store, cypher: &str) -> i64 {
        store.scalar(cypher, Json::Null).unwrap().as_i64().unwrap()
    }

    #[test]
    fn ate_takes_servings_and_checks_preps() {
        let mut store = kitchen_with(&[("zucchini", "2026-12-04"), ("rice", "2026-12-01")]);
        let err = ate(
            &mut store,
            &ids(&["lot-1"]),
            TODAY,
            None,
            Some("fresh"),
            None,
        )
        .unwrap_err();
        assert!(err.fix().contains("sauteed"), "{}", err.fix());
        let meal = ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            TODAY,
            None,
            Some("roasted"),
            None,
        )
        .unwrap();
        assert_eq!(meal["minutes"], json!(25));
        assert_eq!(meal["status"], "eaten");
        let used = meal["used"].as_array().unwrap();
        assert_eq!(used.len(), 2);
        assert!(
            used.iter()
                .any(|u| u["ingredient"] == "zucchini" && u["servings_left"] == json!(1.0))
        );
        assert_eq!(
            ate(&mut store, &ids(&["lot-9"]), TODAY, None, None, None)
                .unwrap_err()
                .code(),
            "LOT_NOT_FOUND"
        );
    }

    #[test]
    fn a_leftover_inherits_its_cost_and_the_dollars_add_up() {
        // Chicken: 3 servings for $2.49. Rice: 20 servings for $2.19. One serving a meal.
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-05"), ("rice", "2026-12-01")]);
        let bowl = Leftover {
            name: "chicken rice",
            servings: 2.0,
            ..Default::default()
        };
        let meal = ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            "2026-12-05",
            Some("dinner"),
            None,
            Some(&bowl),
        )
        .unwrap();
        assert_eq!(meal["cost"], json!(0.94), "2.49/3 + 2.19/20");
        let left = &meal["leftover"];
        assert_eq!(left["lot"], "lot-3");
        assert_eq!(left["kind"], "leftover");
        assert_eq!(left["name"], "chicken rice");
        assert_eq!(
            left["slot"], "protein",
            "the most important slot its sources fill"
        );
        assert_eq!(left["ingredient"], "chicken thighs");
        assert_eq!(left["location"], "Fridge");
        assert_eq!(left["made"], "2026-12-05");
        assert_eq!(left["use_by"], "2026-12-09", "fridge leftovers keep 4 days");
        assert_eq!(left["store"], Json::Null, "a leftover is no store product");
        assert_eq!(left["cost"], json!(1.88), "two servings of each source");
        assert_eq!(
            left["made_from"],
            json!([{"lot": "lot-1", "servings": 2.0}, {"lot": "lot-2", "servings": 2.0}])
        );
        let chicken = kitchen::lot_by_id(&mut store, "lot-1", TODAY).unwrap();
        assert_eq!(
            chicken["servings_left"],
            json!(0.0),
            "one eaten, two into the leftover"
        );

        // Eat one serving of the leftover, bin the other.
        let second = ate(
            &mut store,
            &ids(&["lot-3"]),
            TODAY,
            Some("lunch"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(second["cost"], json!(0.94));
        assert_eq!(second["minutes"], json!(LEFTOVER_MINUTES));
        let binned = kitchen::bin(&mut store, "lot-3", None, TODAY).unwrap();
        assert_eq!(binned["dollars"], json!(0.94));

        // Follow the dollar: what the trips paid is what was eaten, binned or is still in stock.
        let paid = store
            .scalar(
                "MATCH (:Trip)-[b:BOUGHT]->() RETURN sum(b.price)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        let eaten = store
            .scalar("MATCH (m:Meal) RETURN sum(m.cost)", Json::Null)
            .unwrap()
            .as_f64()
            .unwrap();
        let binned = store
            .scalar(
                "MATCH (l:Lot) WHERE l.binned > 0 RETURN sum(l.binned * l.cost / l.servings)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        let stock = store
            .scalar(
                "MATCH (l:Lot {kind: 'bought'}) RETURN sum(l.servings_left * l.cost / l.servings)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        assert!(
            (paid - (eaten + binned + stock)).abs() < 1e-9,
            "{paid} = {eaten} + {binned} + {stock}"
        );

        let lineage = count(
            &mut store,
            "MATCH (:Meal {id: 'meal-1'})-[:LEFT]->(:Lot)-[:MADE_FROM]->(:Lot)<-[:BOUGHT]-(:Trip) RETURN count(*)",
        );
        assert_eq!(lineage, 2);
    }

    #[test]
    fn a_leftover_of_a_leftover_and_its_own_slot() {
        let mut store = kitchen_with(&[("pork bones", "2026-12-05"), ("carrots", "2026-12-05")]);
        let broth = Leftover {
            name: "pork broth",
            servings: 1.0,
            location: Some("freezer"),
            slot: Some("sauce"),
            ..Default::default()
        };
        let meal = ate(
            &mut store,
            &ids(&["lot-1"]),
            TODAY,
            None,
            None,
            Some(&broth),
        )
        .unwrap();
        let left = &meal["leftover"];
        assert_eq!(left["slot"], "sauce");
        assert_eq!(left["ingredient"], "pork bones");
        assert_eq!(left["location"], "Freezer");
        assert_eq!(
            left["use_by"], "2027-02-04",
            "freezer leftovers keep 60 days"
        );
        // A soup from the broth and the carrots: made from a leftover and a bought lot.
        let soup = Leftover {
            name: "carrot soup",
            servings: 1.0,
            made_from: Some(ids(&["lot-3", "lot-2"])),
            ..Default::default()
        };
        let meal = ate(
            &mut store,
            &ids(&["lot-2"]),
            TODAY,
            None,
            Some("roasted"),
            Some(&soup),
        )
        .unwrap();
        assert_eq!(
            meal["leftover"]["slot"], "vegetable",
            "carrots fill the most important slot"
        );
        let chain = count(
            &mut store,
            "MATCH (:Lot {name: 'carrot soup'})-[:MADE_FROM*]->(l:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient {name: 'pork bones'}) RETURN count(l)",
        );
        assert_eq!(
            chain, 1,
            "the soup goes back to the pork bones through the broth"
        );
    }

    #[test]
    fn a_bad_leftover_writes_nothing() {
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-05")]);
        let lots = ids(&["lot-1"]);
        for (bad, code) in [
            (
                Leftover {
                    name: "x",
                    servings: 1.0,
                    location: Some("Pantry"),
                    ..Default::default()
                },
                "INVALID_INPUT",
            ),
            (
                Leftover {
                    name: "x",
                    servings: 1.0,
                    slot: Some("seasoning"),
                    ..Default::default()
                },
                "INVALID_INPUT",
            ),
            (
                Leftover {
                    name: " ",
                    servings: 1.0,
                    ..Default::default()
                },
                "INVALID_INPUT",
            ),
            (
                Leftover {
                    name: "x",
                    servings: 0.0,
                    ..Default::default()
                },
                "INVALID_INPUT",
            ),
            (
                Leftover {
                    name: "x",
                    servings: 1.0,
                    made_from: Some(ids(&["lot-9"])),
                    ..Default::default()
                },
                "LOT_NOT_FOUND",
            ),
        ] {
            assert_eq!(
                ate(&mut store, &lots, TODAY, None, None, Some(&bad))
                    .unwrap_err()
                    .code(),
                code,
                "{bad:?}"
            );
        }
        assert_eq!(count(&mut store, "MATCH (m:Meal) RETURN count(m)"), 0);
        assert_eq!(count(&mut store, "MATCH (l:Lot) RETURN count(l)"), 1);
    }

    #[test]
    fn a_planned_dish_takes_its_servings_per_person_times_the_household() {
        // Two people. Ramen needs 2 servings of pork bones a person and 1 of the rest.
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-05"),   // lot-1, 2 servings
            ("pork bones", "2026-12-05"),   // lot-2
            ("pork bones", "2026-12-05"),   // lot-3
            ("eggs", "2026-12-05"),         // lot-4, 6
            ("kombu", "2026-12-05"),        // lot-5, 6
            ("bread flour", "2026-12-05"),  // lot-6, 20
            ("soy sauce", "2026-12-05"),    // lot-7, 30
            ("green onions", "2026-12-05"), // lot-8, 4
        ]);
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        let meal = plan::add(&mut store, "ramen from scratch", TODAY, None).unwrap();
        let lots: Vec<String> = (1..=8).map(|n| format!("lot-{n}")).collect();
        let eaten = ate_planned(
            &mut store,
            meal["meal"].as_str().unwrap(),
            &lots,
            TODAY,
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        let used = |lot: &str| {
            eaten["used"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["lot"] == lot)
                .map(|u| u["servings"].clone())
        };
        assert_eq!(used("lot-1"), Some(json!(2.0)));
        assert_eq!(
            used("lot-2"),
            Some(json!(2.0)),
            "4 servings of pork bones for two people"
        );
        assert_eq!(
            used("lot-3"),
            None,
            "the meal is covered: the third pack is for the broth"
        );
        assert_eq!(used("lot-4"), Some(json!(2.0)));
        assert_eq!(used("lot-8"), Some(json!(2.0)));
        // The broth gets the two servings of bones left, and two of kombu.
        assert_eq!(eaten["leftover"]["servings"], json!(2.0));
        assert_eq!(
            eaten["leftover"]["made_from"],
            json!([{"lot": "lot-3", "servings": 2.0}, {"lot": "lot-5", "servings": 2.0}])
        );
        let left = |store: &mut Store, lot: &str| {
            kitchen::lot_by_id(store, lot, TODAY).unwrap()["servings_left"].clone()
        };
        assert_eq!(
            left(&mut store, "lot-4"),
            json!(4.0),
            "the broth takes no eggs"
        );
        assert_eq!(left(&mut store, "lot-8"), json!(2.0), "nor green onions");
        assert_eq!(
            left(&mut store, "lot-5"),
            json!(2.0),
            "kombu: 2 eaten, 2 in the broth"
        );
    }

    #[test]
    fn ate_counts_a_lot_once_and_refuses_spoiled_or_later_lots() {
        // Chicken bought 12-01 keeps 2 days in the fridge: due 12-03.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-01"),
            ("rice", "2026-12-01"),
            ("eggs", "2026-12-10"),
        ]);
        let meal = ate(
            &mut store,
            &ids(&["lot-2", "lot-2"]),
            "2026-12-02",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            meal["used"].as_array().unwrap().len(),
            1,
            "one USED link for a lot named twice"
        );
        assert_eq!(meal["used"][0]["servings"], json!(1.0));
        assert_eq!(
            count(
                &mut store,
                "MATCH (:Meal)-[u:USED]->(:Lot {id: 'lot-2'}) RETURN count(u)"
            ),
            1
        );

        let err = ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            "2026-12-04",
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(err.to_string().contains("due on 2026-12-03"), "{err}");
        assert!(err.fix().contains("pvsc bin lot-1"), "{}", err.fix());
        let err = ate(&mut store, &ids(&["lot-3"]), "2026-12-09", None, None, None).unwrap_err();
        assert!(err.to_string().contains("2026-12-10"), "{err}");
        assert_eq!(
            count(&mut store, "MATCH (m:Meal) RETURN count(m)"),
            1,
            "a refused meal writes nothing"
        );
        // On its use-by day the chicken is still fine.
        ate(&mut store, &ids(&["lot-1"]), "2026-12-03", None, None, None).unwrap();
    }

    #[test]
    fn made_from_counts_a_lot_once_and_checks_its_dates() {
        // Chicken: 3 servings for $2.49, due 12-08. Rice bought 12-01; rice bought 12-20.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-06"),
            ("rice", "2026-12-01"),
            ("rice", "2026-12-20"),
        ]);
        let twice = Leftover {
            name: "chicken",
            servings: 4.0,
            made_from: Some(ids(&["lot-1", "lot-1"])),
            ..Default::default()
        };
        let meal = ate(
            &mut store,
            &ids(&["lot-1"]),
            "2026-12-06",
            None,
            None,
            Some(&twice),
        )
        .unwrap();
        assert_eq!(
            meal["leftover"]["made_from"],
            json!([{"lot": "lot-1", "servings": 2.0}]),
            "what the chicken still held"
        );
        assert_eq!(meal["leftover"]["cost"], json!(1.66));
        assert_eq!(
            count(
                &mut store,
                "MATCH (:Lot)-[r:MADE_FROM]->(:Lot {id: 'lot-1'}) RETURN count(r)"
            ),
            1
        );
        assert_eq!(
            kitchen::lot_by_id(&mut store, "lot-1", TODAY).unwrap()["servings_left"],
            json!(0.0)
        );

        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-06"),
            ("rice", "2026-12-01"),
            ("rice", "2026-12-20"),
        ]);
        let late = Leftover {
            name: "x",
            servings: 1.0,
            made_from: Some(ids(&["lot-1"])),
            ..Default::default()
        };
        let err = ate(
            &mut store,
            &ids(&["lot-2"]),
            "2026-12-12",
            None,
            None,
            Some(&late),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("lot-1 was due on 2026-12-08"),
            "{err}"
        );
        let early = Leftover {
            name: "x",
            servings: 1.0,
            made_from: Some(ids(&["lot-3"])),
            ..Default::default()
        };
        let err = ate(
            &mut store,
            &ids(&["lot-2"]),
            "2026-12-08",
            None,
            None,
            Some(&early),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("lot-3 came into the kitchen on 2026-12-20"),
            "{err}"
        );
        assert_eq!(
            count(&mut store, "MATCH (m:Meal) RETURN count(m)"),
            0,
            "a refused meal writes nothing"
        );
    }

    #[test]
    fn a_leftover_has_what_its_shortest_source_gave_and_never_nothing() {
        // Chicken: 3 servings, rice 20. The meal eats one of each: the
        // chicken holds 2 more, so a leftover of 5 has 2, two of each.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-05"),
            ("eggs", "2026-12-05"),
        ]);
        let bowl = Leftover {
            name: "chicken rice",
            servings: 5.0,
            ..Default::default()
        };
        let meal = ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            "2026-12-05",
            None,
            None,
            Some(&bowl),
        )
        .unwrap();
        let left = &meal["leftover"];
        assert_eq!(left["servings"], json!(2.0));
        assert_eq!(left["servings_asked"], json!(5.0));
        assert_eq!(
            left["made_from"],
            json!([{"lot": "lot-1", "servings": 2.0}, {"lot": "lot-2", "servings": 2.0}])
        );
        assert_eq!(
            kitchen::lot_by_id(&mut store, "lot-2", TODAY).unwrap()["servings_left"],
            json!(17.0),
            "rice gives only 2"
        );
        // From a used-up lot: nothing to make it from.
        let empty = Leftover {
            name: "more",
            servings: 1.0,
            made_from: Some(ids(&["lot-1"])),
            ..Default::default()
        };
        let err = ate(
            &mut store,
            &ids(&["lot-3"]),
            TODAY,
            None,
            None,
            Some(&empty),
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(
            err.to_string().contains("nothing of chicken thighs"),
            "{err}"
        );
        assert_eq!(
            count(
                &mut store,
                "MATCH (l:Lot {kind: 'leftover'}) RETURN count(l)"
            ),
            1
        );
    }

    #[test]
    fn a_pantry_jar_opens_into_the_fridge() {
        // Marinara keeps 365 days in the Pantry, 5 in the Fridge. Soy sauce
        // keeps 730 in either. Frozen peas live in the Freezer and do not
        // keep in the Fridge.
        let mut store = kitchen_with(&[
            ("marinara", "2026-12-07"),
            ("spaghetti", "2026-12-07"),
            ("soy sauce", "2026-12-07"),
            ("frozen peas", "2026-12-07"),
        ]);
        let meal = ate(
            &mut store,
            &ids(&["lot-1", "lot-2", "lot-3", "lot-4"]),
            "2026-12-08",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            meal["opened"],
            json!([
                {"lot": "lot-1", "location": "Fridge", "opened": "2026-12-08", "thawed": null, "use_by": "2026-12-13"},
                {"lot": "lot-3", "location": "Fridge", "opened": "2026-12-08", "thawed": null, "use_by": "2028-12-06"},
            ])
        );
        let used = |lot: &str| {
            meal["used"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["lot"] == lot)
                .unwrap()["use_by"]
                .clone()
        };
        assert_eq!(used("lot-1"), "2026-12-13");
        assert_eq!(
            used("lot-2"),
            "2028-12-06",
            "spaghetti has no fridge days: it stays"
        );
        let lot =
            |store: &mut Store, id: &str| kitchen::lot_by_id(store, id, "2026-12-10").unwrap();
        assert_eq!(
            lot(&mut store, "lot-3")["use_by"],
            "2028-12-06",
            "soy sauce opens into the Fridge and keeps as long"
        );
        assert_eq!(lot(&mut store, "lot-4")["location"], "Freezer");
        // A second meal keeps the first opening.
        ate(&mut store, &ids(&["lot-1"]), "2026-12-10", None, None, None).unwrap();
        let jar = lot(&mut store, "lot-1");
        assert_eq!(
            (
                jar["location"].as_str(),
                jar["opened"].as_str(),
                jar["use_by"].as_str()
            ),
            (Some("Fridge"), Some("2026-12-08"), Some("2026-12-13"))
        );
        assert_eq!(
            count(
                &mut store,
                "MATCH (:Lot {id: 'lot-1'})-[r:IN]->() RETURN count(r)"
            ),
            1
        );
    }

    #[test]
    fn a_planned_dish_refuses_a_lot_it_does_not_need() {
        let mut store = kitchen_with(&[
            ("eggs", TODAY),
            ("rice", TODAY),
            ("soy sauce", TODAY),
            ("carrots", TODAY),
            ("chicken thighs", TODAY),
        ]);
        let meal = plan::add(&mut store, "fried rice", TODAY, None).unwrap();
        let id = meal["meal"].as_str().unwrap();
        let lots: Vec<String> = (1..=5).map(|n| format!("lot-{n}")).collect();
        let err = ate_planned(
            &mut store,
            id,
            &lots,
            TODAY,
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(
            err.to_string()
                .contains("lot-5 (chicken thighs) fills none of the needs of fried rice"),
            "{err}"
        );
        let err = ate_planned(
            &mut store,
            id,
            &lots[..2],
            TODAY,
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("soy sauce (sauce) 1 serving(s), any (vegetable) 1 serving(s)"),
            "{err}"
        );
        let eaten = ate_planned(
            &mut store,
            id,
            &lots[..4],
            TODAY,
            None,
            Some("fresh"),
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        assert_eq!(eaten["status"], "eaten");
        assert_eq!(eaten["missing"], json!([]));
    }

    /// Follow one trip through its whole life: a pantry jar opened by a
    /// meal, a leftover, a leftover of that leftover, binned over two weeks.
    /// Every serving it paid for is eaten, binned or in stock, each on its
    /// date.
    #[test]
    fn the_ledger_holds_through_a_purchase_s_whole_life() {
        // Marinara: 6 servings for $1.99. Spaghetti: 4 for $1.25. One trip.
        let mut store = kitchen_with(&[("marinara", "2026-12-07"), ("spaghetti", "2026-12-07")]);
        let pasta = Leftover {
            name: "spaghetti marinara",
            servings: 3.0,
            ..Default::default()
        };
        let first = ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            "2026-12-08",
            None,
            None,
            Some(&pasta),
        )
        .unwrap();
        assert_eq!(
            first["opened"][0]["use_by"], "2026-12-13",
            "the jar opens: Fridge, 5 days"
        );
        assert_eq!(first["leftover"]["lot"], "lot-3");
        let bake = Leftover {
            name: "pasta bake",
            servings: 2.0,
            made_from: Some(ids(&["lot-3"])),
            ..Default::default()
        };
        let second = ate(
            &mut store,
            &ids(&["lot-3"]),
            "2026-12-09",
            None,
            None,
            Some(&bake),
        )
        .unwrap();
        assert_eq!(second["leftover"]["servings"], json!(2.0));
        kitchen::bin(&mut store, "lot-4", Some(1.0), "2026-12-13").unwrap();
        kitchen::bin(&mut store, "lot-4", None, "2026-12-14").unwrap();

        let rows = store
            .rows(crate::queries::FOLLOW_THE_DOLLAR.cypher, Json::Null)
            .unwrap();
        assert_eq!(rows.len(), 1);
        for r in &rows {
            let n = |k: &str| (r[k].as_f64().unwrap() * 100.0).round() as i64;
            assert_eq!(n("eaten") + n("binned") + n("in_stock"), n("paid"), "{r:?}");
        }
        let r = &rows[0];
        assert_eq!(
            (
                r["paid"].clone(),
                r["eaten"].clone(),
                r["binned"].clone(),
                r["in_stock"].clone()
            ),
            (json!(3.24), json!(1.29), json!(1.29), json!(0.66))
        );
        // In servings: every one bought is eaten, binned or left, none below zero.
        let negative = count(
            &mut store,
            "MATCH (l:Lot) WHERE l.servings_left < 0 RETURN count(l)",
        );
        assert_eq!(negative, 0);

        let log = crate::spending::log(&mut store, None, None).unwrap();
        let binned: Vec<(&str, f64)> = log["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["week"].as_str().unwrap(), w["binned"].as_f64().unwrap()))
            .collect();
        assert_eq!(
            binned,
            [("2026-12-07", 0.64), ("2026-12-14", 0.64)],
            "each binning in its own week"
        );
    }

    #[test]
    fn a_meal_out_has_a_cost_and_no_lots() {
        let mut store = kitchen_with(&[]);
        let meal = ate_out(&mut store, TODAY, Some("lunch"), 14.5).unwrap();
        assert_eq!(meal["status"], "out");
        assert_eq!(meal["cost"], json!(14.5));
        assert_eq!(
            ate_out(&mut store, TODAY, None, -1.0).unwrap_err().code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            ate_out(&mut store, TODAY, Some("brunch"), 3.0)
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            count(&mut store, "MATCH (m:Meal)-[:USED]->() RETURN count(m)"),
            0
        );
    }
}
