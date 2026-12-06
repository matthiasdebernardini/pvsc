//! Trip 1, the PCSV list: the smallest shopping list that covers the planned
//! meals from the trip's date to the next trip.
//!
//! Demand is every planned meal in that window: each dish's `NEEDS` times the
//! people eating. Supply is what is in stock, leftovers included: a lot serves
//! a meal only while it is still in date on the meal's date, and the lots due
//! first are used first. Named needs take stock before "any ingredient of a
//! slot" needs, so tacos do not eat the chicken a roast needs.
//!
//! What stock leaves uncovered is bought in whole packs at the trip's store:
//! fewest lines, then lowest cost, then fewest packs. A named need buys its
//! ingredient. A slot need may take any ingredient of its slot that fits the
//! diet, the dislikes, what the person is bored of, and the dish's minutes;
//! an exact search (bounded) picks them, joining a line already on the list
//! when it can, and on ties prefers what is on sale and what has strong
//! pairing links to the rest of the plan. Every list shows what the same
//! lines cost at the premium store.
//!
//! With nothing planned in the window, the list falls back to the video's
//! slot targets (2 proteins, 2 carbs, 3 vegetables, 2 sauces), less what is
//! in stock until the next trip: strongly paired ingredients first, then on
//! sale, then cheapest.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value as Json, json};

use crate::catalog::{STORES, slug};
use crate::error::Result;
use crate::kitchen::{self, LOT_INGREDIENT, NewLot, store_name};
use crate::plan::{self, TIME_ORDER};
use crate::profile::{self, DAYS, PERSON, Weights};
use crate::store::{Row, Store};

/// Distinct ingredients per slot a trip with nothing planned aims for.
pub const TARGETS: &[(&str, usize)] = &[("protein", 2), ("carb", 2), ("vegetable", 3), ("sauce", 2)];

/// Search nodes per slot before the search keeps the best list found so far.
pub const SEARCH_LIMIT: usize = 200_000;

/// The order lines are listed in.
const SLOT_ORDER: &[&str] = &["protein", "carb", "vegetable", "sauce", "seasoning"];

const EPS: f64 = 1e-9;

/// The premium store: the one every list prices the same lines at.
fn premium_store() -> &'static str {
    STORES.iter().find(|(_, tier)| *tier == "premium").map(|(s, _)| *s).unwrap_or("Whole Foods")
}

fn slot_rank(slot: &str) -> usize {
    SLOT_ORDER.iter().position(|s| *s == slot).unwrap_or(SLOT_ORDER.len())
}

fn to_cents(dollars: f64) -> i64 {
    (dollars * 100.0).round() as i64
}

fn dollars(cents: i64) -> f64 {
    cents as f64 / 100.0
}

fn packs_for(servings: f64, pack: f64) -> i64 {
    if servings <= EPS || pack <= 0.0 { 0 } else { (servings / pack - EPS).ceil() as i64 }
}

fn text(row: &Row, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

fn num(row: &Row, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(0.0)
}

/// One need of one planned meal, servings for the whole household.
#[derive(Debug, Clone)]
struct Need {
    meal: usize,
    slot: String,
    /// `None`: any ingredient of the slot.
    ingredient: Option<String>,
    servings: f64,
    /// The dish's minutes: an ingredient for a slot need must fit in them.
    minutes: i64,
}

/// A lot in stock on the trip's date.
#[derive(Debug, Clone)]
struct Lot {
    id: String,
    name: String,
    ingredient: String,
    slot: String,
    use_by: String,
    left: f64,
    minutes: i64,
    /// Fits the diet and the dislikes, so a slot need may take it.
    allowed: bool,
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
    links: Vec<String>,
}

/// The day of the next trip after `date`: the next of the profile's shop
/// days, a week later when it has none.
fn next_trip(store: &mut Store, date: &str, shop_days: &[String]) -> Result<String> {
    let dow = store.scalar("RETURN date($d).dayOfWeek", json!({"d": date}))?.as_i64().unwrap_or(1);
    let gap = (1..=7i64)
        .find(|n| shop_days.iter().any(|d| d == DAYS[((dow - 1 + n) % 7) as usize]))
        .unwrap_or(7);
    Ok(text(&store.rows("RETURN toString(date($d) + duration({days: $n})) AS d", json!({"d": date, "n": gap}))?[0], "d"))
}

/// The trip's store: the one given, else the premium store in a premium
/// week, else the profile's.
fn trip_store(store: &mut Store, date: &str, given: Option<&str>, w: &Weights) -> Result<&'static str> {
    if let Some(s) = given {
        return store_name(s);
    }
    let mode = store.scalar(
        "OPTIONAL MATCH (w:Week {start: date.truncate('week', date($d))}) RETURN w.mode",
        json!({"d": date}),
    )?;
    if mode == "premium" { Ok(premium_store()) } else { store_name(&w.store) }
}

/// The planned meals from `from` up to (not including) `to`, in order, with
/// one row per need (none for a meal out).
fn demand(store: &mut Store, from: &str, to: &str, people: f64) -> Result<(Vec<Row>, Vec<Need>)> {
    let rows = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}}) WHERE m.date >= date($from) AND m.date < date($to)
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             OPTIONAL MATCH (d)-[r:NEEDS]->(x)
             RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, coalesce(m.out, false) AS out,
                    d.name AS dish, d.minutes AS minutes, r.slot AS slot,
                    CASE WHEN x:Slot THEN null ELSE x.name END AS ingredient, r.servings AS servings
             ORDER BY date, {TIME_ORDER}, meal, slot, ingredient"
        ),
        json!({"from": from, "to": to}),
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
                servings: num(&r, "servings") * people,
                minutes: r["minutes"].as_i64().unwrap_or(0),
            });
        }
    }
    Ok((meals, needs))
}

/// Every lot with servings left and in date on `from`, due first first.
fn stock(store: &mut Store, from: &str, w: &Weights) -> Result<Vec<Lot>> {
    let rows = store.rows(
        &format!(
            "MATCH (l:Lot), {LOT_INGREDIENT}
             WHERE l.servings_left > 0 AND l.use_by >= date($from)
             RETURN l.id AS lot, coalesce(l.name, i.name) AS name, i.name AS ingredient, coalesce(l.slot, i.slot) AS slot,
                    toString(l.use_by) AS use_by, l.servings_left AS left, coalesce(l.minutes, i.minutes) AS minutes,
                    NOT i.animal IN $excluded
                    AND NOT EXISTS {{ MATCH (l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }}
                    AND NOT EXISTS {{ MATCH (:Person {{name: $person}})-[:DISLIKES]->(i) }} AS allowed
             ORDER BY use_by, lot"
        ),
        json!({"from": from, "excluded": w.excluded, "person": PERSON}),
    )?;
    Ok(rows
        .iter()
        .map(|r| Lot {
            id: text(r, "lot"),
            name: text(r, "name"),
            ingredient: text(r, "ingredient"),
            slot: text(r, "slot"),
            use_by: text(r, "use_by"),
            left: num(r, "left"),
            minutes: r["minutes"].as_i64().unwrap_or(0),
            allowed: r["allowed"] == true,
        })
        .collect())
}

/// Every product of one store, with whether the person may be sold it on
/// `date` and the ingredients it has strong pairing links to.
fn products(store: &mut Store, shop: &str, date: &str, w: &Weights) -> Result<BTreeMap<String, Product>> {
    let rows = store.rows(
        "MATCH (:Store {name: $store})-[:SELLS]->(p:Product)-[:OF]->(i:Ingredient)
         RETURN i.name AS ingredient, i.slot AS slot, i.minutes AS minutes, p.id AS product, p.brand AS brand,
                p.unit AS unit, p.servings AS pack, p.price AS price, p.on_sale AS on_sale,
                NOT i.animal IN $excluded
                AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(i) }
                AND NOT EXISTS { MATCH (:Person {name: $person})-[b:BORED_OF]->(i) WHERE b.until >= date($date) } AS allowed,
                [(i)-[:PAIRS_WITH]-(o:Ingredient) | o.name] AS links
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
                links: r["links"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            };
            (p.ingredient.clone(), p)
        })
        .collect())
}

/// Give each need stock, named needs first and then slot needs, each in meal
/// order, from the lots due first. Returns the allocation rows and what each
/// need still lacks.
fn allocate(meals: &[Row], needs: &[Need], lots: &[Lot]) -> (Vec<Json>, Vec<f64>) {
    let mut left: Vec<f64> = lots.iter().map(|l| l.left).collect();
    let mut lacking: Vec<f64> = needs.iter().map(|n| n.servings).collect();
    let mut rows = Vec::new();
    for named in [true, false] {
        for (k, need) in needs.iter().enumerate().filter(|(_, n)| n.ingredient.is_some() == named) {
            let date = meals[need.meal]["date"].as_str().unwrap_or_default();
            for (j, lot) in lots.iter().enumerate() {
                if lacking[k] <= EPS {
                    break;
                }
                let fits = match &need.ingredient {
                    Some(name) => lot.ingredient == *name,
                    None => lot.allowed && lot.minutes <= need.minutes,
                };
                if left[j] <= EPS || lot.slot != need.slot || lot.use_by.as_str() < date || !fits {
                    continue;
                }
                let take = lacking[k].min(left[j]);
                left[j] -= take;
                lacking[k] -= take;
                rows.push(json!({
                    "meal": meals[need.meal]["meal"], "date": date, "slot": need.slot, "need": need.ingredient,
                    "lot": lot.id, "name": lot.name, "ingredient": lot.ingredient, "use_by": lot.use_by, "servings": take,
                }));
            }
        }
    }
    (rows, lacking)
}

/// The exact search for one slot's needs: which ingredient each takes.
struct SlotSearch<'a> {
    candidates: Vec<&'a Product>,
    /// Servings already on the list for each candidate (named lines).
    base: Vec<f64>,
    /// `(servings, the candidates it may take, best first)`.
    needs: Vec<(f64, Vec<usize>)>,
    plan: &'a BTreeSet<String>,
    assign: Vec<usize>,
    best: Option<(Key, Vec<usize>)>,
    nodes: usize,
}

/// New lines, cents, packs, then fewer not on sale, fewer links missing,
/// then by name: smaller is better.
type Key = (usize, i64, i64, i64, i64, Vec<String>);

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
        let (mut packs, mut not_sale, mut links, mut names) = (0, 0, 0, Vec::new());
        for (c, p) in self.candidates.iter().enumerate() {
            if serv[c] <= EPS {
                continue;
            }
            packs += packs_for(serv[c], p.pack);
            if self.base[c] <= EPS {
                not_sale += i64::from(!p.on_sale);
                links -= p.links.iter().filter(|l| self.plan.contains(*l)).count() as i64;
                names.push(p.ingredient.clone());
            }
        }
        (lines, cents, packs, not_sale, links, names)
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
}

/// The PCSV list for a trip on `date` at `shop` (the default store when
/// absent). With `buy`, the lines are bought on the trip of that date and
/// store, which becomes a `pcsv` trip.
pub fn pcsv(store: &mut Store, date: &str, shop: Option<&str>, buy: bool) -> Result<Json> {
    let (profile, _) = profile::get(store)?;
    let w = profile.weights();
    let shop = trip_store(store, date, shop, &w)?;
    let next = next_trip(store, date, &profile.shop_days)?;
    let last_day = text(&store.rows("RETURN toString(date($d) - duration({days: 1})) AS d", json!({"d": next}))?[0], "d");
    let (meals, needs) = demand(store, date, &next, w.servings)?;
    let lots = stock(store, date, &w)?;
    let catalogue = products(store, shop, date, &w)?;
    let premium = products(store, premium_store(), date, &w)?;

    let mut lines: BTreeMap<String, Line> = BTreeMap::new();
    let mut unmet = Vec::new();
    let mut allocation = Vec::new();
    let mut targets = Json::Null;
    let (mut exact, mut nodes) = (true, 0);
    let serve = |need: &Need, servings: f64| {
        let m = &meals[need.meal];
        json!({"meal": m["meal"], "date": m["date"], "time": m["time"], "dish": m["dish"], "slot": need.slot, "servings": servings})
    };

    if !meals.is_empty() {
        let (rows, lacking) = allocate(&meals, &needs, &lots);
        allocation = rows;
        // Named needs buy their ingredient.
        let mut by_slot: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (k, need) in needs.iter().enumerate().filter(|(k, _)| lacking[*k] > EPS) {
            match &need.ingredient {
                Some(name) if catalogue.contains_key(name) => {
                    let line = lines.entry(name.clone()).or_insert_with(|| Line { why: "named by a planned dish", ..Default::default() });
                    line.servings += lacking[k];
                    line.serves.push(serve(need, lacking[k]));
                }
                Some(name) => unmet.push(json!({"need": serve(need, lacking[k]), "why": format!("{shop} sells no {name}")})),
                None => by_slot.entry(need.slot.as_str()).or_default().push(k),
            }
        }
        // Slot needs: the exact search, one slot at a time (lines, cost and
        // packs add up across slots, so each slot's best is the list's best).
        let plan_names: BTreeSet<String> = needs
            .iter()
            .filter_map(|n| n.ingredient.clone())
            .chain(allocation.iter().filter_map(|a| a["ingredient"].as_str().map(str::to_string)))
            .collect();
        for (slot, ks) in by_slot {
            let candidates: Vec<&Product> = catalogue.values().filter(|p| p.slot == slot).collect();
            let base: Vec<f64> = candidates.iter().map(|p| lines.get(&p.ingredient).map_or(0.0, |l| l.servings)).collect();
            let mut search_needs = Vec::new();
            let mut searched = Vec::new();
            for k in ks {
                let mut domain: Vec<usize> = (0..candidates.len())
                    .filter(|&c| candidates[c].allowed && candidates[c].minutes <= needs[k].minutes)
                    .collect();
                if domain.is_empty() {
                    unmet.push(json!({
                        "need": serve(&needs[k], lacking[k]),
                        "why": format!("no {slot} at {shop} fits the diet, dislikes and the dish's {} minutes", needs[k].minutes),
                    }));
                    continue;
                }
                // Lines already on the list first, then on sale, then cheapest a serving.
                domain.sort_by(|&a, &b| {
                    let (pa, pb) = (candidates[a], candidates[b]);
                    (base[a] <= EPS, !pa.on_sale)
                        .cmp(&(base[b] <= EPS, !pb.on_sale))
                        .then((pa.cents as f64 / pa.pack).total_cmp(&(pb.cents as f64 / pb.pack)))
                });
                search_needs.push((lacking[k], domain));
                searched.push(k);
            }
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
                    let line = lines.entry(p.ingredient.clone()).or_insert_with(|| Line { why: "fills a planned dish's open slot", ..Default::default() });
                    line.servings += lacking[k];
                    line.serves.push(serve(&needs[k], lacking[k]));
                }
            }
        }
    } else {
        // Nothing planned: the slot targets, less what is in stock until the next trip.
        let lasting: Vec<&Lot> = lots.iter().filter(|l| l.use_by >= last_day).collect();
        let mut anchor: BTreeSet<String> = lasting.iter().map(|l| l.ingredient.clone()).collect();
        let mut report = serde_json::Map::new();
        for (slot, target) in TARGETS {
            let have: BTreeSet<&str> = lasting.iter().filter(|l| l.slot == *slot).map(|l| l.ingredient.as_str()).collect();
            let want = target.saturating_sub(have.len());
            let mut picked = Vec::new();
            for _ in 0..want {
                let pick = catalogue
                    .values()
                    .filter(|p| p.slot == *slot && p.allowed && p.minutes <= w.max_minutes && !anchor.contains(&p.ingredient))
                    .min_by_key(|p| (!p.links.iter().any(|l| anchor.contains(l)), !p.on_sale, p.cents, p.ingredient.clone()));
                let Some(p) = pick else { break };
                anchor.insert(p.ingredient.clone());
                picked.push(p.ingredient.clone());
                lines.insert(p.ingredient.clone(), Line { servings: p.pack, why: "slot target", ..Default::default() });
            }
            report.insert((*slot).into(), json!({"target": target, "in_stock": have, "buy": picked}));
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
        let packs = packs_for(line.servings, p.pack);
        total += packs * p.cents;
        packs_total += packs;
        out_lines.push(json!({
            "ingredient": name, "slot": p.slot, "product": p.id, "brand": p.brand, "unit": p.unit,
            "packs": packs, "pack_servings": p.pack, "price": dollars(p.cents), "cost": dollars(packs * p.cents),
            "on_sale": p.on_sale, "servings_needed": line.servings, "spare_servings": packs as f64 * p.pack - line.servings,
            "why": line.why, "serves": line.serves,
        }));
        if let Some(q) = premium.get(*name) {
            let packs = packs_for(line.servings, q.pack);
            premium_total += packs * q.cents;
            premium_lines.push(json!({"ingredient": name, "product": q.id, "packs": packs, "cost": dollars(packs * q.cents)}));
        }
    }

    let home = meals.iter().filter(|m| m["out"] != true).count();
    let message = match (meals.is_empty(), out_lines.is_empty(), unmet.is_empty()) {
        (true, true, _) => format!("Nothing is planned before the next trip on {next}, and stock meets the slot targets: nothing to buy."),
        (true, false, _) => format!("Nothing is planned before the next trip on {next}: the list fills the PCSV slot targets."),
        (false, true, true) if home == 0 => format!("Every planned meal before {next} is out: nothing to buy."),
        (false, true, true) => format!("Stock covers every planned meal before the next trip on {next}: nothing to buy."),
        (false, _, false) => "Some needs cannot be bought at this store; see unmet.".to_string(),
        (false, false, true) => format!("{} lines cover the planned meals before the next trip on {next}.", out_lines.len()),
    };
    let trip_id = format!("trip-{date}-{}", slug(shop));
    let mut answer = json!({
        "trip": {"id": trip_id, "date": date, "store": shop, "kind": "pcsv", "next_trip": next, "covers": {"from": date, "to": last_day}},
        "basis": if meals.is_empty() { "targets" } else { "planned" },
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
        "targets": targets,
        "search": {"exact": exact, "nodes": nodes, "limit_per_slot": SEARCH_LIMIT},
        "rules": {
            "window": "planned meals from the trip's date up to the next shop day in the profile",
            "stock": "in-stock lots, leftovers included, still in date on each meal's date; due first used first; named needs before any-ingredient needs",
            "buy": "whole packs; fewest lines, then lowest cost, then fewest packs; ties prefer on sale, then strong pairing links to the plan's ingredients",
            "slot_needs": "any ingredient of the slot that fits the diet, dislikes, bored-of and the dish's minutes",
            "targets": TARGETS.iter().map(|(s, n)| json!({"slot": s, "ingredients": n})).collect::<Vec<_>>(),
            "targets_pick": "strong pairing links to stock and earlier picks first, then on sale, then cheapest; within the profile's minutes",
        },
        "bought": Json::Null,
    });
    if buy && !ordered.is_empty() {
        let mut bought = Vec::new();
        for line in answer["lines"].as_array().cloned().unwrap_or_default() {
            let lot = kitchen::add(
                store,
                NewLot {
                    ingredient: line["ingredient"].as_str().unwrap_or_default(),
                    store: Some(shop),
                    qty: line["packs"].as_f64(),
                    date: Some(date),
                    ..Default::default()
                },
            )?;
            bought.push(json!({"lot": lot["lot"], "ingredient": lot["ingredient"], "servings": lot["servings"], "cost": lot["cost"], "use_by": lot["use_by"]}));
        }
        store.run("MATCH (t:Trip {id: $id}) SET t.kind = 'pcsv'", json!({"id": trip_id}))?;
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
        .map(|l| (text_of(&l["ingredient"]), (l["packs"].as_i64().unwrap_or(0), l["cost"].as_f64().unwrap_or(0.0))))
        .collect()
}

fn text_of(v: &Json) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Cancel a planned meal and show what it does to the PCSV list of the trip
/// on `date`: the lines that drop off or shrink, any that come on instead,
/// the dollars saved, and the stock the meal would have used, now free.
pub fn cancel_with_list(store: &mut Store, meal: &str, date: &str, shop: Option<&str>) -> Result<Json> {
    plan::planned(store, meal)?;
    let before = pcsv(store, date, shop, false)?;
    let cancelled = plan::cancel(store, meal)?;
    let after = pcsv(store, date, shop, false)?;
    let (was, now) = (packs_by_line(&before), packs_by_line(&after));
    let changed = |from: &BTreeMap<String, (i64, f64)>, to: &BTreeMap<String, (i64, f64)>| -> Vec<Json> {
        from.iter()
            .filter_map(|(name, (packs, cost))| {
                let (after_packs, after_cost) = to.get(name).copied().unwrap_or((0, 0.0));
                (after_packs < *packs).then(|| {
                    json!({"ingredient": name, "packs_before": packs, "packs_after": after_packs, "dollars": kitchen::cents(cost - after_cost)})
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
    let freed: Vec<Json> = before["allocation"].as_array().into_iter().flatten().filter(|a| a["meal"] == meal).cloned().collect();
    Ok(json!({
        "meal": cancelled,
        "trip": after["trip"],
        "dropped": changed(&was, &now),
        "added": changed(&now, &was),
        "saved": kitchen::cents(before["total"].as_f64().unwrap_or(0.0) - after["total"].as_f64().unwrap_or(0.0)),
        "freed": freed,
        "before": summary(&before),
        "after": summary(&after),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kitchen_with;

    /// Tuesday: with the default shop days (tue, sat) the next trip is Saturday.
    const TUESDAY: &str = "2026-12-08";

    fn line<'a>(list: &'a Json, ingredient: &str) -> Option<&'a Json> {
        list["lines"].as_array().unwrap().iter().find(|l| l["ingredient"] == ingredient)
    }

    fn names(list: &Json) -> Vec<String> {
        list["lines"].as_array().unwrap().iter().map(|l| text_of(&l["ingredient"])).collect()
    }

    #[test]
    fn the_window_runs_to_the_next_shop_day() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-11", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-12", None).unwrap(); // the next trip's day: not this list
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["trip"]["next_trip"], "2026-12-12");
        assert_eq!(list["trip"]["covers"], json!({"from": TUESDAY, "to": "2026-12-11"}));
        assert_eq!(list["trip"]["store"], "Kroger");
        assert_eq!(list["meals"].as_array().unwrap().len(), 1);
        assert_eq!(list["basis"], "planned");
        // Saturday's trip runs to Tuesday.
        let list = pcsv(&mut store, "2026-12-12", None, false).unwrap();
        assert_eq!(list["trip"]["next_trip"], "2026-12-15");
        // No shop days: a week.
        profile::set(&mut store, &profile::Answers { shop_days: Some(""), ..Default::default() }).unwrap();
        assert_eq!(pcsv(&mut store, TUESDAY, None, false).unwrap()["trip"]["next_trip"], "2026-12-15");
    }

    #[test]
    fn whole_packs_fewest_lines_and_the_premium_total() {
        let mut store = kitchen_with(&[]);
        // Fried rice names eggs, rice, soy sauce and any vegetable; tacos name
        // tortillas and salsa and take any protein and any vegetable.
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-10", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        // The tacos' protein joins the eggs already on the list: no new line.
        let eggs = line(&list, "eggs").unwrap();
        assert_eq!(eggs["packs"], json!(1));
        assert_eq!(eggs["servings_needed"], json!(2.0));
        assert_eq!(eggs["serves"].as_array().unwrap().len(), 2);
        // Both meals' vegetables share one line: the cheapest a pack, cucumbers.
        let vegetables: Vec<&Json> = list["lines"].as_array().unwrap().iter().filter(|l| l["slot"] == "vegetable").collect();
        assert_eq!(vegetables.len(), 1, "{list}");
        assert_eq!(vegetables[0]["ingredient"], "cucumbers");
        assert_eq!(vegetables[0]["packs"], json!(1), "a pack holds two servings");
        assert_eq!(names(&list), ["eggs", "flour tortillas", "rice", "cucumbers", "salsa", "soy sauce"]);
        assert_eq!(list["count"], json!(6));
        assert_eq!(list["total"], json!(13.54), "3.29 + 2.49 + 2.19 + 0.79 + 2.29 + 2.49");
        assert!(list["premium"]["total"].as_f64().unwrap() > list["total"].as_f64().unwrap());
        assert_eq!(list["premium"]["store"], "Whole Foods");
        assert_eq!(list["premium"]["lines"].as_array().unwrap().len(), 6);
        assert_eq!(list["search"]["exact"], true);
        assert_eq!(list["empty"], false);

        // A premium week shops Whole Foods.
        plan::week(&mut store, TUESDAY, Some("premium")).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["trip"]["store"], "Whole Foods");
        assert_eq!(list["total"], list["premium"]["total"]);
        assert_eq!(pcsv(&mut store, TUESDAY, Some("aldi"), false).unwrap_err().code(), "INVALID_INPUT");
    }

    #[test]
    fn stock_first_due_first_and_in_date_on_the_meal() {
        // Eggs keep 35 days; the lettuce bought on 12-01 is due 12-08.
        let mut store = kitchen_with(&[
            ("eggs", "2026-12-01"),       // lot-1, 6 servings
            ("rice", "2026-12-01"),       // lot-2
            ("soy sauce", "2026-12-01"),  // lot-3
            ("lettuce", "2026-12-01"),    // lot-4, due 12-08
            ("carrots", "2026-12-06"),    // lot-5
            ("eggs", "2026-12-07"),       // lot-6, due later than lot-1
        ]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["empty"], true, "{list}");
        assert_eq!(list["lines"], json!([]));
        assert!(list["message"].as_str().unwrap().contains("nothing to buy"));
        let alloc = list["allocation"].as_array().unwrap();
        let lot_for = |slot: &str| alloc.iter().find(|a| a["slot"] == slot).unwrap()["lot"].clone();
        assert_eq!(lot_for("protein"), "lot-1", "the eggs due first");
        assert_eq!(lot_for("vegetable"), "lot-5", "the lettuce is out of date on the meal's day");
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
        let broth = crate::meals::Leftover { name: "pork broth", servings: 1.0, slot: Some("sauce"), ..Default::default() };
        crate::meals::ate(&mut store, &["lot-1".to_string()], "2026-12-06", None, None, Some(&broth)).unwrap();
        plan::add(&mut store, "rice bowl", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["empty"], true, "{list}");
        let sauce = list["allocation"].as_array().unwrap().iter().find(|a| a["slot"] == "sauce").unwrap().clone();
        assert_eq!(sauce["name"], "pork broth");
        assert_eq!(sauce["lot"], "lot-5");
    }

    #[test]
    fn slot_needs_skip_dislikes_the_diet_and_slow_ingredients() {
        let mut store = kitchen_with(&[("pork belly", "2026-12-08")]); // 120 minutes: too slow for tacos
        store.run("MERGE (p:Person {name: 'me'}) WITH p MATCH (i:Ingredient {name: 'cucumbers'}) CREATE (p)-[:DISLIKES]->(i)", Json::Null).unwrap();
        profile::set(&mut store, &profile::Answers { diet: Some("pescatarian"), ..Default::default() }).unwrap();
        plan::add(&mut store, "tacos", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        let protein = list["lines"].as_array().unwrap().iter().find(|l| l["slot"] == "protein").unwrap();
        assert_eq!(protein["ingredient"], "black beans", "cheapest allowed, on sale: {list}");
        assert!(line(&list, "cucumbers").is_none(), "disliked");
        assert!(list["allocation"].as_array().unwrap().is_empty(), "the pork belly is too slow and not pescatarian");
        let vegetable = list["lines"].as_array().unwrap().iter().find(|l| l["slot"] == "vegetable").unwrap();
        assert_eq!(vegetable["ingredient"], "green onions", "the cheapest pack once cucumbers are out");
    }

    #[test]
    fn nothing_planned_falls_back_to_slot_targets() {
        let mut store = kitchen_with(&[("rice", "2026-12-08"), ("chicken thighs", "2026-12-01")]); // chicken past
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["basis"], "targets");
        let t = &list["targets"];
        assert_eq!(t["carb"]["in_stock"], json!(["rice"]));
        assert_eq!(t["carb"]["buy"].as_array().unwrap().len(), 1);
        assert_eq!(t["protein"]["buy"].as_array().unwrap().len(), 2);
        assert_eq!(t["vegetable"]["buy"].as_array().unwrap().len(), 3);
        assert_eq!(t["sauce"]["buy"].as_array().unwrap().len(), 2);
        assert_eq!(list["count"], json!(8));
        assert!(list["lines"].as_array().unwrap().iter().all(|l| l["packs"] == 1 && l["why"] == "slot target"));
        assert!(line(&list, "pork bones").is_none(), "within the profile's minutes");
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
        let list = pcsv(&mut store, TUESDAY, None, false).unwrap();
        assert_eq!(list["basis"], "planned");
        assert_eq!(list["empty"], true);
        assert!(list["message"].as_str().unwrap().contains("out"));
    }

    #[test]
    fn buying_the_list_makes_a_pcsv_trip_in_its_week() {
        let mut store = kitchen_with(&[]);
        plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        let list = pcsv(&mut store, TUESDAY, None, true).unwrap();
        let bought = list["bought"].as_array().unwrap();
        assert_eq!(bought.len(), list["count"].as_u64().unwrap() as usize);
        let trip = kitchen::trip(&mut store, "trip-2026-12-08-kroger").unwrap();
        assert!((trip["total"].as_f64().unwrap() - list["total"].as_f64().unwrap()).abs() < 1e-9, "{trip:?} {list}");
        let row = store
            .rows("MATCH (w:Week)-[:HAS]->(t:Trip {id: 'trip-2026-12-08-kroger'}) RETURN t.kind AS kind, toString(w.start) AS week", Json::Null)
            .unwrap();
        assert_eq!(json!(row), json!([{"kind": "pcsv", "week": "2026-12-07"}]));
        // Bought: the same plan now needs nothing.
        assert_eq!(pcsv(&mut store, TUESDAY, None, false).unwrap()["empty"], true);
    }

    #[test]
    fn cancelling_a_meal_shows_what_drops_off() {
        let mut store = kitchen_with(&[("rice", "2026-12-08")]);
        let rice = plan::add(&mut store, "fried rice", "2026-12-09", None).unwrap();
        plan::add(&mut store, "tacos", "2026-12-10", None).unwrap();
        let meal = rice["meal"].as_str().unwrap();
        let shown = cancel_with_list(&mut store, meal, TUESDAY, None).unwrap();
        assert_eq!(shown["meal"]["status"], "cancelled");
        let of = |key: &str| -> Vec<String> { shown[key].as_array().unwrap().iter().map(|d| text_of(&d["ingredient"])).collect() };
        // Without the fried rice, the tacos' protein no longer rides on the
        // eggs: the cheaper black beans come on instead.
        assert_eq!(of("dropped"), ["eggs", "soy sauce"], "{shown}");
        assert_eq!(of("added"), ["black beans"], "{shown}");
        assert_eq!(shown["freed"].as_array().unwrap()[0]["lot"], "lot-1", "the rice the fried rice would have used");
        assert!(shown["saved"].as_f64().unwrap() > 0.0);
        assert_eq!(shown["before"]["lines"].as_array().unwrap().len(), 5);
        assert_eq!(shown["after"]["lines"].as_array().unwrap().len(), 4);
        assert_eq!(cancel_with_list(&mut store, meal, TUESDAY, None).unwrap_err().code(), "INVALID_INPUT");
    }
}
