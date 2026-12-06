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
use crate::{plan, profile};
use crate::store::{Row, Store};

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
pub struct Leftover<'a> {
    pub name: &'a str,
    pub servings: f64,
    /// The Fridge when absent.
    pub location: Option<&'a str>,
    /// The slot it counts as; when absent, the most important slot its
    /// source lots fill.
    pub slot: Option<&'a str>,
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
             RETURN l.id AS lot, coalesce(l.slot, i.slot) AS slot, i.name AS ingredient,
                    CASE WHEN l.kind = 'leftover' THEN [] ELSE i.preps END AS preps,
                    coalesce(l.minutes, i.minutes) AS minutes, l.servings_left AS left,
                    l.cost / l.servings AS per_serving"
        ),
        json!({"ids": ids}),
    )?;
    if let Some(missing) = ids.iter().find(|id| !found.iter().any(|r| r["lot"] == json!(id))) {
        return Err(Error::not_found("lot", missing.as_str()));
    }
    Ok(ids.iter().filter_map(|id| found.iter().find(|r| r["lot"] == json!(id)).cloned()).collect())
}

pub fn check_time(time: &str) -> Result<()> {
    if MEAL_TIMES.contains(&time) {
        Ok(())
    } else {
        Err(Error::invalid(format!("unknown meal time {time:?}"), format!("Use one of {}.", MEAL_TIMES.join(", "))))
    }
}

fn num(row: &Row, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(0.0)
}

/// Record a home meal made from these lots: a `Meal` node that `USED` each
/// lot, with the slot it filled and, for a vegetable, how it was prepared.
/// Each lot gives the profile's servings, or what it has left if that is
/// less. With a leftover, the leftover takes up to its servings from each
/// lot it is made from, after the meal.
pub fn ate(
    store: &mut Store,
    lots: &[String],
    date: &str,
    time: Option<&str>,
    prep: Option<&str>,
    leftover: Option<&Leftover>,
) -> Result<Row> {
    let (id, seq) = plan::next_meal(store)?;
    record(store, &id, seq, lots, date, time.unwrap_or("dinner"), prep, leftover)
}

/// Eat a planned meal: the same as `ate`, but the planned `Meal` becomes the
/// eaten one, keeping its dish and, when `time` is absent, its time. With no
/// `leftover`, the dish's own leftover (ramen leaves pork broth) is kept.
pub fn ate_planned(
    store: &mut Store,
    meal: &str,
    lots: &[String],
    date: &str,
    time: Option<&str>,
    prep: Option<&str>,
    leftover: Option<&Leftover>,
) -> Result<Row> {
    let planned = plan::planned(store, meal)?;
    if planned["out"] == true {
        return Err(Error::invalid(
            format!("{meal} is planned as a meal out"),
            format!("Record it with `pvsc ate --out --meal={meal} --cost=<usd>`."),
        ));
    }
    let dish = store.rows(
        "MATCH (:Meal {id: $id})-[:OF_DISH]->(d:Dish)
         RETURN d.leftover AS name, d.leftover_slot AS slot, d.leftover_servings AS servings",
        json!({"id": meal}),
    )?;
    let own = dish.first().filter(|d| d["name"].is_string()).map(|d| Leftover {
        name: d["name"].as_str().unwrap_or_default(),
        servings: num(d, "servings"),
        slot: d["slot"].as_str(),
        ..Default::default()
    });
    let time = time.or(planned["time"].as_str()).unwrap_or("dinner").to_string();
    let (_, seq) = plan::next_meal(store)?;
    record(store, meal, seq, lots, date, &time, prep, leftover.or(own.as_ref()))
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
) -> Result<Row> {
    if lots.is_empty() {
        return Err(Error::invalid("a meal needs at least one lot", "Pass the lot ids `pvsc suggest` gave, or --out --cost=<usd> for a meal out."));
    }
    check_time(time)?;
    let w = profile::weights(store)?;
    let found = lot_facts(store, lots)?;
    let mut uses = Vec::new();
    let mut minutes = 0;
    let mut cost = 0.0;
    for r in &found {
        let left = num(r, "left");
        if left <= 0.0 {
            return Err(Error::invalid(format!("{} is used up", r["lot"]), "Pick lots with servings left from `pvsc kitchen`."));
        }
        let preps: Vec<&str> = r["preps"].as_array().map(|a| a.iter().filter_map(Json::as_str).collect()).unwrap_or_default();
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
        let servings = left.min(w.servings);
        cost += servings * num(r, "per_serving");
        uses.push(json!({"lot": r["lot"], "slot": r["slot"], "prep": this_prep, "servings": servings}));
    }
    let made = leftover.map(|l| plan_leftover(store, l, lots, &uses)).transpose()?;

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
    let leftover_row = match made {
        Some(plan) => Some(make_leftover(store, id, date, plan)?),
        None => None,
    };
    let rows = store.rows(
        &format!(
            "MATCH (m:Meal {{id: $id}})-[u:USED]->(l:Lot), {LOT_INGREDIENT}
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             WITH m, d, u, l, i ORDER BY u.slot
             RETURN m.id AS meal, m.status AS status, toString(m.date) AS date, m.time AS time, m.minutes AS minutes,
                    round(m.cost, 2) AS cost, d.name AS dish,
                    collect({{slot: u.slot, ingredient: coalesce(l.name, i.name), lot: l.id, prep: u.prep,
                              servings: u.servings, servings_left: l.servings_left}}) AS used"
        ),
        json!({"id": id}),
    )?;
    let mut row = rows.into_iter().next().ok_or_else(|| Error::not_found("meal", id))?;
    row.insert("leftover".into(), json!(leftover_row));
    Ok(row)
}

/// A checked leftover, ready to write.
struct LeftoverPlan {
    name: String,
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
fn plan_leftover(store: &mut Store, l: &Leftover, meal_lots: &[String], uses: &[Json]) -> Result<LeftoverPlan> {
    let name = l.name.trim();
    if name.is_empty() {
        return Err(Error::invalid("a leftover needs a name", "Pass --leftover=<name>, like \"pork broth\"."));
    }
    if !(l.servings > 0.0 && l.servings.is_finite()) {
        return Err(Error::invalid(format!("leftover servings must be above zero, got {}", l.servings), "Pass --leftover-servings with a positive number."));
    }
    let location = location_name(l.location.unwrap_or("Fridge"))?;
    let days = LEFTOVER_DAYS.iter().find(|(loc, _)| *loc == location).map(|(_, d)| *d).ok_or_else(|| {
        Error::invalid(format!("leftovers do not keep in the {location}"), "Use --leftover-location=Fridge or Freezer.")
    })?;
    let sources = l.made_from.clone().unwrap_or_else(|| meal_lots.to_vec());
    if sources.is_empty() {
        return Err(Error::invalid("a leftover is made from at least one lot", "Pass --made-from=<lot,lot>, or leave it out to use the meal's lots."));
    }
    let facts = lot_facts(store, &sources)?;
    let slot_of = |r: &Row| r["slot"].as_str().unwrap_or_default().to_string();
    let slot = match l.slot {
        Some(s) if LEFTOVER_SLOTS.contains(&s) => s.to_string(),
        Some(s) => {
            return Err(Error::invalid(format!("a leftover cannot count as {s:?}"), format!("Use one of {}.", LEFTOVER_SLOTS.join(", "))));
        }
        None => LEFTOVER_SLOTS
            .iter()
            .find(|s| facts.iter().any(|r| slot_of(r) == **s))
            .map(|s| s.to_string())
            .ok_or_else(|| Error::invalid("the source lots fill no PCSV slot", "Pass --leftover-slot=<slot>."))?,
    };
    // The ingredient it provides: a source in that slot, else the most important source.
    let rank = |r: &Row| if slot_of(r) == slot { 0 } else { 1 + LEFTOVER_SLOTS.iter().position(|s| *s == slot_of(r)).unwrap_or(LEFTOVER_SLOTS.len()) };
    let ingredient = facts.iter().min_by_key(|r| rank(r)).map(|r| r["ingredient"].clone()).unwrap_or(Json::Null);
    let mut takes = Vec::new();
    let mut cost = 0.0;
    for r in &facts {
        let eaten: f64 = uses.iter().filter(|u| u["lot"] == r["lot"]).map(|u| u["servings"].as_f64().unwrap_or(0.0)).sum();
        let take = l.servings.min(num(r, "left") - eaten).max(0.0);
        cost += take * num(r, "per_serving");
        takes.push(json!({"lot": r["lot"], "servings": take}));
    }
    Ok(LeftoverPlan { name: name.to_string(), servings: l.servings, location, days, slot, ingredient, takes, cost })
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
    Ok(row)
}

/// Record a meal eaten out, with what it cost.
pub fn ate_out(store: &mut Store, date: &str, time: Option<&str>, cost: f64) -> Result<Row> {
    let (id, seq) = plan::next_meal(store)?;
    record_out(store, &id, seq, date, time.unwrap_or("dinner"), cost)
}

/// Eat a planned meal out: a planned meal out, or a planned dish eaten out
/// instead (it loses its dish). Keeps the planned time when `time` is absent.
pub fn ate_out_planned(store: &mut Store, meal: &str, date: &str, time: Option<&str>, cost: f64) -> Result<Row> {
    let planned = plan::planned(store, meal)?;
    let time = time.or(planned["time"].as_str()).unwrap_or("dinner").to_string();
    let (_, seq) = plan::next_meal(store)?;
    record_out(store, meal, seq, date, &time, cost)
}

fn record_out(store: &mut Store, id: &str, seq: i64, date: &str, time: &str, cost: f64) -> Result<Row> {
    check_time(time)?;
    if !(cost >= 0.0 && cost.is_finite()) {
        return Err(Error::invalid(format!("cost must be zero or more, got {cost}"), "Pass --cost=<usd>, like --cost=14.50."));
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
    rows.into_iter().next().ok_or_else(|| Error::not_found("meal", id))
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
        let err = ate(&mut store, &ids(&["lot-1"]), TODAY, None, Some("fresh"), None).unwrap_err();
        assert!(err.fix().contains("sauteed"), "{}", err.fix());
        let meal = ate(&mut store, &ids(&["lot-1", "lot-2"]), TODAY, None, Some("roasted"), None).unwrap();
        assert_eq!(meal["minutes"], json!(25));
        assert_eq!(meal["status"], "eaten");
        let used = meal["used"].as_array().unwrap();
        assert_eq!(used.len(), 2);
        assert!(used.iter().any(|u| u["ingredient"] == "zucchini" && u["servings_left"] == json!(1.0)));
        assert_eq!(ate(&mut store, &ids(&["lot-9"]), TODAY, None, None, None).unwrap_err().code(), "LOT_NOT_FOUND");
    }

    #[test]
    fn a_leftover_inherits_its_cost_and_the_dollars_add_up() {
        // Chicken: 3 servings for $2.49. Rice: 20 servings for $2.19. One serving a meal.
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-05"), ("rice", "2026-12-01")]);
        let bowl = Leftover { name: "chicken rice", servings: 2.0, ..Default::default() };
        let meal = ate(&mut store, &ids(&["lot-1", "lot-2"]), "2026-12-05", Some("dinner"), None, Some(&bowl)).unwrap();
        assert_eq!(meal["cost"], json!(0.94), "2.49/3 + 2.19/20");
        let left = &meal["leftover"];
        assert_eq!(left["lot"], "lot-3");
        assert_eq!(left["kind"], "leftover");
        assert_eq!(left["name"], "chicken rice");
        assert_eq!(left["slot"], "protein", "the most important slot its sources fill");
        assert_eq!(left["ingredient"], "chicken thighs");
        assert_eq!(left["location"], "Fridge");
        assert_eq!(left["made"], "2026-12-05");
        assert_eq!(left["use_by"], "2026-12-09", "fridge leftovers keep 4 days");
        assert_eq!(left["store"], Json::Null, "a leftover is no store product");
        assert_eq!(left["cost"], json!(1.88), "two servings of each source");
        assert_eq!(left["made_from"], json!([{"lot": "lot-1", "servings": 2.0}, {"lot": "lot-2", "servings": 2.0}]));
        let chicken = kitchen::lot_by_id(&mut store, "lot-1", TODAY).unwrap();
        assert_eq!(chicken["servings_left"], json!(0.0), "one eaten, two into the leftover");

        // Eat one serving of the leftover, bin the other.
        let second = ate(&mut store, &ids(&["lot-3"]), TODAY, Some("lunch"), None, None).unwrap();
        assert_eq!(second["cost"], json!(0.94));
        assert_eq!(second["minutes"], json!(LEFTOVER_MINUTES));
        let binned = kitchen::bin(&mut store, "lot-3", None, TODAY).unwrap();
        assert_eq!(binned["dollars"], json!(0.94));

        // Follow the dollar: what the trips paid is what was eaten, binned or is still in stock.
        let paid = store.scalar("MATCH (:Trip)-[b:BOUGHT]->() RETURN sum(b.price)", Json::Null).unwrap().as_f64().unwrap();
        let eaten = store.scalar("MATCH (m:Meal) RETURN sum(m.cost)", Json::Null).unwrap().as_f64().unwrap();
        let binned = store.scalar("MATCH (l:Lot) WHERE l.binned > 0 RETURN sum(l.binned * l.cost / l.servings)", Json::Null).unwrap().as_f64().unwrap();
        let stock = store.scalar("MATCH (l:Lot {kind: 'bought'}) RETURN sum(l.servings_left * l.cost / l.servings)", Json::Null).unwrap().as_f64().unwrap();
        assert!((paid - (eaten + binned + stock)).abs() < 1e-9, "{paid} = {eaten} + {binned} + {stock}");

        let lineage = count(&mut store, "MATCH (:Meal {id: 'meal-1'})-[:LEFT]->(:Lot)-[:MADE_FROM]->(:Lot)<-[:BOUGHT]-(:Trip) RETURN count(*)");
        assert_eq!(lineage, 2);
    }

    #[test]
    fn a_leftover_of_a_leftover_and_its_own_slot() {
        let mut store = kitchen_with(&[("pork bones", "2026-12-05"), ("carrots", "2026-12-05")]);
        let broth = Leftover { name: "pork broth", servings: 1.0, location: Some("freezer"), slot: Some("sauce"), ..Default::default() };
        let meal = ate(&mut store, &ids(&["lot-1"]), TODAY, None, None, Some(&broth)).unwrap();
        let left = &meal["leftover"];
        assert_eq!(left["slot"], "sauce");
        assert_eq!(left["ingredient"], "pork bones");
        assert_eq!(left["location"], "Freezer");
        assert_eq!(left["use_by"], "2027-02-04", "freezer leftovers keep 60 days");
        // A soup from the broth and the carrots: made from a leftover and a bought lot.
        let soup = Leftover {
            name: "carrot soup", servings: 1.0, made_from: Some(ids(&["lot-3", "lot-2"])), ..Default::default()
        };
        let meal = ate(&mut store, &ids(&["lot-2"]), TODAY, None, Some("roasted"), Some(&soup)).unwrap();
        assert_eq!(meal["leftover"]["slot"], "vegetable", "carrots fill the most important slot");
        let chain = count(
            &mut store,
            "MATCH (:Lot {name: 'carrot soup'})-[:MADE_FROM*]->(l:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient {name: 'pork bones'}) RETURN count(l)",
        );
        assert_eq!(chain, 1, "the soup goes back to the pork bones through the broth");
    }

    #[test]
    fn a_bad_leftover_writes_nothing() {
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-05")]);
        let lots = ids(&["lot-1"]);
        for (bad, code) in [
            (Leftover { name: "x", servings: 1.0, location: Some("Pantry"), ..Default::default() }, "INVALID_INPUT"),
            (Leftover { name: "x", servings: 1.0, slot: Some("seasoning"), ..Default::default() }, "INVALID_INPUT"),
            (Leftover { name: " ", servings: 1.0, ..Default::default() }, "INVALID_INPUT"),
            (Leftover { name: "x", servings: 0.0, ..Default::default() }, "INVALID_INPUT"),
            (Leftover { name: "x", servings: 1.0, made_from: Some(ids(&["lot-9"])), ..Default::default() }, "LOT_NOT_FOUND"),
        ] {
            assert_eq!(ate(&mut store, &lots, TODAY, None, None, Some(&bad)).unwrap_err().code(), code, "{bad:?}");
        }
        assert_eq!(count(&mut store, "MATCH (m:Meal) RETURN count(m)"), 0);
        assert_eq!(count(&mut store, "MATCH (l:Lot) RETURN count(l)"), 1);
    }

    #[test]
    fn a_meal_out_has_a_cost_and_no_lots() {
        let mut store = kitchen_with(&[]);
        let meal = ate_out(&mut store, TODAY, Some("lunch"), 14.5).unwrap();
        assert_eq!(meal["status"], "out");
        assert_eq!(meal["cost"], json!(14.5));
        assert_eq!(ate_out(&mut store, TODAY, None, -1.0).unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(ate_out(&mut store, TODAY, Some("brunch"), 3.0).unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(count(&mut store, "MATCH (m:Meal)-[:USED]->() RETURN count(m)"), 0);
    }
}
