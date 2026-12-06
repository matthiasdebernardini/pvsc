//! `suggest`: the next meal from what is in stock, answered by one Cypher
//! pattern query.
//!
//! The pattern takes one in-stock lot per PCSV slot (protein, carb, sauce,
//! vegetable), scores every pair of the chosen ingredients by
//! `PAIRS_WITH`, leaves out what the person `DISLIKES` and what their diet
//! excludes, skips the sauces and carbs of the last few meals, keeps to the
//! profile's minutes (20 by default), and ranks by how soon the lots must be
//! used and how well they pair. When no four-slot meal exists, it asks again
//! with fewer slots, so thin stock gives a simpler meal rather than nothing.
//! A seasoning and a vegetable prep (fresh, pickled, sauteed, roasted) finish
//! the meal. `ate` records a meal, so the next suggestion rotates.

use serde_json::{Map, Value as Json, json};

use crate::catalog::PREPS;
use crate::error::{Error, Result};
use crate::profile::{self, PERSON, Weights};
use crate::store::{Row, Store};

/// The four PCSV slots, each with its pattern variable and how much a meal
/// misses it when it has to be left out (higher is kept longer).
const SLOTS: &[(&str, &str, u32)] = &[("protein", "p", 8), ("carb", "c", 4), ("vegetable", "v", 2), ("sauce", "s", 1)];

/// Epicure scores fall between 0 and about 0.6; the 90th percentile of all
/// pairs is about 0.19. A mean of this much counts as a perfect pairing.
const PAIRING_FULL: f64 = 0.3;

pub const MEAL_TIMES: &[&str] = &["breakfast", "lunch", "dinner"];

/// The slot sets to try, fullest first; within one size, the sets that keep
/// the more important slots come first. A sauce alone is not a meal.
fn slot_sets() -> Vec<Vec<usize>> {
    let mut sets: Vec<Vec<usize>> = (1u32..16)
        .map(|mask| (0..SLOTS.len()).filter(|i| mask & (1 << i) != 0).collect::<Vec<_>>())
        .filter(|set| set != &[3])
        .collect();
    let weight = |set: &Vec<usize>| set.iter().map(|&i| SLOTS[i].2).sum::<u32>();
    sets.sort_by(|a, b| b.len().cmp(&a.len()).then(weight(b).cmp(&weight(a))));
    sets
}

/// The pattern query for one set of slots. Parameters: `$today`,
/// `$servings`, `$max`, `$excluded`, `$person`, `$recent_sauces`,
/// `$recent_carbs`, `$preps_ok`, `$prep_minutes`, the weights `$w_waste`,
/// `$w_taste`, `$w_time`, and `$limit`.
pub fn pattern_query(set: &[usize]) -> String {
    let mut q = String::new();
    let vars: Vec<&str> = set.iter().map(|&i| SLOTS[i].1).collect();
    for &i in set {
        let (slot, x, _) = SLOTS[i];
        q.push_str(&format!(
            "MATCH ({x}l:Lot)-[:IS]->(:Product)-[:OF]->({x}:Ingredient {{slot: '{slot}'}})
             WHERE {x}l.servings_left >= $servings AND {x}l.use_by >= date($today)
               AND NOT {x}.animal IN $excluded AND {x}.minutes <= $max
               AND NOT EXISTS {{ MATCH (:Person {{name: $person}})-[:DISLIKES]->({x}) }}\n"
        ));
        match slot {
            "sauce" => q.push_str("   AND NOT s.name IN $recent_sauces\n"),
            "carb" => q.push_str("   AND NOT c.name IN $recent_carbs\n"),
            "vegetable" => q.push_str("   AND any(x IN v.preps WHERE x IN $preps_ok)\n"),
            _ => {}
        }
    }
    let pairs: Vec<String> = (0..vars.len())
        .flat_map(|a| ((a + 1)..vars.len()).map(move |b| (a, b)))
        .map(|(a, b)| format!("coalesce(head([({})-[r:PAIRS_WITH]-({}) | r.score]), 0.0)", vars[a], vars[b]))
        .collect();
    let lots: Vec<String> = vars.iter().map(|x| format!("{x}l")).collect();
    let minutes: Vec<String> = vars
        .iter()
        .map(|x| {
            if *x == "v" {
                "reduce(m = 1000, x IN [y IN v.preps WHERE y IN $preps_ok] | CASE WHEN $prep_minutes[x] < m THEN $prep_minutes[x] ELSE m END)".to_string()
            } else {
                format!("{x}.minutes")
            }
        })
        .collect();
    q.push_str(&format!(
        "WITH {all},
              [{pairs}] AS pair_scores,
              [l IN [{lots}] | duration.inDays(date($today), l.use_by).days] AS days,
              [{minutes}] AS minutes
         WITH {all}, pair_scores, minutes,
              reduce(m = 100000, d IN days | CASE WHEN d < m THEN d ELSE m END) AS days_left,
              reduce(t = 0.0, d IN days | t + 1.0 / (1.0 + d)) AS urgency,
              CASE WHEN size(pair_scores) = 0 THEN 0.0
                   ELSE reduce(t = 0.0, x IN pair_scores | t + x) / size(pair_scores) END AS pairing,
              reduce(m = 0, x IN minutes | CASE WHEN x > m THEN x ELSE m END) AS meal_minutes
         WITH {all}, days_left, pairing, meal_minutes,
              $w_waste * urgency
              + $w_taste * CASE WHEN pairing / {full} > 1.0 THEN 1.0 ELSE pairing / {full} END
              - $w_time * toFloat(meal_minutes) / $max AS score
         RETURN {returns}, days_left, pairing, meal_minutes, score
         ORDER BY score DESC, days_left ASC, {order}
         LIMIT $limit",
        all = vars.iter().flat_map(|x| [format!("{x}l"), x.to_string()]).collect::<Vec<_>>().join(", "),
        pairs = pairs.join(", "),
        lots = lots.join(", "),
        minutes = minutes.join(", "),
        full = PAIRING_FULL,
        returns = set
            .iter()
            .map(|&i| {
                let (slot, x, _) = SLOTS[i];
                format!(
                    "{{lot: {x}l.id, ingredient: {x}.name, use_by: toString({x}l.use_by), servings_left: {x}l.servings_left, preps: {x}.preps}} AS {slot}"
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
        order = lots.iter().map(|l| format!("{l}.id")).collect::<Vec<_>>().join(", "),
    ));
    q
}

/// The sauces or carbs of the last `n` meals.
fn recent(store: &mut Store, slot: &str, n: i64) -> Result<Vec<Json>> {
    let names = store.scalar(
        "MATCH (m:Meal) WITH m ORDER BY m.seq DESC LIMIT $n
         OPTIONAL MATCH (m)-[:USED {slot: $slot}]->(:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
         RETURN collect(DISTINCT i.name) AS names",
        json!({"n": n, "slot": slot}),
    )?;
    Ok(names.as_array().cloned().unwrap_or_default())
}

/// The vegetable preps used in the last meal.
fn last_preps(store: &mut Store) -> Result<Vec<String>> {
    let preps = store.scalar(
        "MATCH (m:Meal) WITH m ORDER BY m.seq DESC LIMIT 1
         MATCH (m)-[u:USED {slot: 'vegetable'}]->()
         RETURN collect(u.prep)",
        Json::Null,
    )?;
    Ok(preps.as_array().map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect()).unwrap_or_default())
}

fn prep_minutes(prep: &str) -> i64 {
    PREPS.iter().find(|(p, _)| *p == prep).map(|(_, m)| *m).unwrap_or(0)
}

/// The best in-stock seasoning for the meal's ingredients: highest mean
/// pairing, then the earliest use-by.
fn seasoning(store: &mut Store, w: &Weights, today: &str, names: &[String]) -> Result<Option<Row>> {
    let rows = store.rows(
        "MATCH (l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient {slot: 'seasoning'})
         WHERE l.servings_left > 0 AND l.use_by >= date($today) AND NOT i.animal IN $excluded
           AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(i) }
         OPTIONAL MATCH (i)-[r:PAIRS_WITH]-(o:Ingredient) WHERE o.name IN $names
         WITH l, i, coalesce(avg(r.score), 0.0) AS pairing
         RETURN l.id AS lot, i.name AS ingredient, toString(l.use_by) AS use_by, pairing
         ORDER BY pairing DESC, use_by, lot LIMIT 1",
        json!({"today": today, "excluded": w.excluded, "person": PERSON, "names": names}),
    )?;
    Ok(rows.into_iter().next())
}

/// Up to `limit` meals from what is in stock on `today`, best first. Every
/// meal has the same slots: the fullest set the kitchen can fill.
pub fn suggest(store: &mut Store, today: &str, limit: i64) -> Result<Json> {
    let w = profile::weights(store)?;
    let recent_sauces = recent(store, "sauce", w.sauce_window)?;
    let recent_carbs = recent(store, "carb", w.carb_window)?;
    let preps_ok: Vec<&str> = PREPS.iter().filter(|(_, m)| *m <= w.max_minutes).map(|(p, _)| *p).collect();
    let prep_map: Map<String, Json> = PREPS.iter().map(|(p, m)| (p.to_string(), json!(m))).collect();
    let params = json!({
        "today": today, "servings": w.servings, "max": w.max_minutes, "excluded": w.excluded,
        "person": PERSON, "recent_sauces": recent_sauces, "recent_carbs": recent_carbs,
        "preps_ok": preps_ok, "prep_minutes": prep_map,
        "w_waste": w.waste, "w_taste": w.variety + w.quality, "w_time": w.time, "limit": limit,
    });
    let avoid_preps = last_preps(store)?;

    for set in slot_sets() {
        let rows = store.rows(&pattern_query(&set), params.clone())?;
        if rows.is_empty() {
            continue;
        }
        let mut meals = Vec::new();
        for row in rows {
            meals.push(finish(store, &w, today, &set, row, &preps_ok, &avoid_preps)?);
        }
        let filled: Vec<&str> = set.iter().map(|&i| SLOTS[i].0).collect();
        let missing: Vec<&str> = SLOTS.iter().map(|s| s.0).filter(|s| !filled.contains(s)).collect();
        return Ok(json!({
            "slots": filled,
            "missing": missing,
            "simpler": !missing.is_empty(),
            "meals": meals,
            "rules": {
                "max_minutes": w.max_minutes, "servings": w.servings,
                "not_repeating_sauces": recent_sauces, "not_repeating_carbs": recent_carbs,
                "excluded": w.excluded,
            },
        }));
    }
    Err(Error::not_found("meal", format!("nothing in stock on {today} fills a PCSV slot")))
}

/// Add the seasoning and the vegetable prep to one pattern row.
fn finish(
    store: &mut Store,
    w: &Weights,
    today: &str,
    set: &[usize],
    row: Row,
    preps_ok: &[&str],
    avoid: &[String],
) -> Result<Json> {
    let mut meal = Map::new();
    let mut names = Vec::new();
    let mut minutes = row["meal_minutes"].as_i64().unwrap_or(0);
    for &i in set {
        let slot = SLOTS[i].0;
        let mut pick = row[slot].clone();
        names.push(pick["ingredient"].as_str().unwrap_or_default().to_string());
        if slot == "vegetable" {
            let preps: Vec<String> = pick["preps"]
                .as_array()
                .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let allowed: Vec<&String> = preps.iter().filter(|p| preps_ok.contains(&p.as_str())).collect();
            // Rotate: not the prep of the last meal when another one fits.
            let prep = allowed.iter().find(|p| !avoid.contains(p)).or(allowed.first()).map(|p| p.to_string());
            if let Some(p) = &prep {
                minutes = minutes.max(prep_minutes(p));
            }
            pick["prep"] = json!(prep);
        }
        if let Some(o) = pick.as_object_mut() {
            o.remove("preps");
        }
        meal.insert(slot.to_string(), pick);
    }
    meal.insert("seasoning".into(), json!(seasoning(store, w, today, &names)?));
    meal.insert("minutes".into(), json!(minutes));
    meal.insert("days_left".into(), row["days_left"].clone());
    meal.insert("pairing".into(), row["pairing"].clone());
    meal.insert("score".into(), row["score"].clone());
    Ok(Json::Object(meal))
}

/// Record a meal made from these lots: a `Meal` node that `USED` each lot,
/// with the slot it filled and, for a vegetable, how it was prepared. Each lot
/// gives the profile's servings, or what it has left if that is less.
pub fn ate(store: &mut Store, lots: &[String], date: &str, time: Option<&str>, prep: Option<&str>) -> Result<Row> {
    if lots.is_empty() {
        return Err(Error::invalid("a meal needs at least one lot", "Pass the lot ids `pvsc suggest` gave."));
    }
    let time = time.unwrap_or("dinner");
    if !MEAL_TIMES.contains(&time) {
        return Err(Error::invalid(format!("unknown meal time {time:?}"), format!("Use one of {}.", MEAL_TIMES.join(", "))));
    }
    let w = profile::weights(store)?;
    let found = store.rows(
        "UNWIND $ids AS id
         MATCH (l:Lot {id: id})-[:IS]->(:Product)-[:OF]->(i:Ingredient)
         RETURN l.id AS lot, i.slot AS slot, i.preps AS preps, i.minutes AS minutes, l.servings_left AS left",
        json!({"ids": lots}),
    )?;
    if let Some(missing) = lots.iter().find(|id| !found.iter().any(|r| r["lot"] == json!(id))) {
        return Err(Error::not_found("lot", missing.as_str()));
    }
    let mut uses = Vec::new();
    let mut minutes = 0;
    for r in &found {
        let left = r["left"].as_f64().unwrap_or(0.0);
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
            minutes = minutes.max(prep_minutes(p));
            Some(p)
        };
        minutes = minutes.max(r["minutes"].as_i64().unwrap_or(0));
        uses.push(json!({"lot": r["lot"], "slot": r["slot"], "prep": this_prep, "qty": left.min(w.servings)}));
    }
    let seq = store.scalar("MATCH (m:Meal) RETURN count(m)", Json::Null)?.as_i64().unwrap_or(0) + 1;
    let id = format!("meal-{seq}");
    store.run(
        "CREATE (m:Meal {id: $id, seq: $seq, date: date($date), time: $time, effort: 'low', minutes: $minutes})
         WITH m
         UNWIND $uses AS u
         MATCH (l:Lot {id: u.lot})
         CREATE (m)-[:USED {qty: u.qty, slot: u.slot, prep: u.prep}]->(l)
         SET l.servings_left = l.servings_left - u.qty",
        json!({"id": id, "seq": seq, "date": date, "time": time, "minutes": minutes, "uses": uses}),
    )?;
    let rows = store.rows(
        "MATCH (m:Meal {id: $id})-[u:USED]->(l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
         WITH m, u, l, i ORDER BY u.slot
         RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, m.minutes AS minutes,
                collect({slot: u.slot, ingredient: i.name, lot: l.id, prep: u.prep, servings: u.qty,
                         servings_left: l.servings_left}) AS used",
        json!({"id": id}),
    )?;
    rows.into_iter().next().ok_or_else(|| Error::not_found("meal", id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitchen::{self, NewLot};
    use crate::{catalog, pairings};

    const TODAY: &str = "2026-12-06";

    fn kitchen_with(lots: &[(&str, &str)]) -> Store {
        let mut store = Store::open(":memory:").unwrap();
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        catalog::load(&mut store, &ingredients).unwrap();
        let saved = pairings::parse_csv(include_str!("../data/pairings.csv")).unwrap();
        pairings::load(&mut store, &saved).unwrap();
        for (ingredient, date) in lots {
            kitchen::add(&mut store, NewLot { ingredient, date: Some(date), ..Default::default() }).unwrap();
        }
        store
    }

    fn first(result: &Json) -> &Json {
        &result["meals"][0]
    }

    fn name<'a>(meal: &'a Json, slot: &str) -> &'a str {
        meal[slot]["ingredient"].as_str().unwrap_or("-")
    }

    #[test]
    fn slot_sets_go_from_full_to_simple() {
        let sets = slot_sets();
        assert_eq!(sets[0], vec![0, 1, 2, 3]);
        assert_eq!(sets[1], vec![0, 1, 2], "the sauce goes first");
        assert!(!sets.contains(&vec![3]), "a sauce alone is not a meal");
        assert_eq!(sets.len(), 14);
    }

    #[test]
    fn a_full_pcsv_meal_from_stock() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
            ("salt", "2026-11-01"),
        ]);
        let result = suggest(&mut store, TODAY, 3).unwrap();
        assert_eq!(result["missing"], json!([]));
        let meal = first(&result);
        assert_eq!(name(meal, "protein"), "chicken thighs");
        assert_eq!(name(meal, "carb"), "rice");
        assert_eq!(name(meal, "sauce"), "salsa");
        assert_eq!(name(meal, "vegetable"), "lettuce");
        assert_eq!(meal["vegetable"]["prep"], "fresh");
        assert_eq!(meal["seasoning"]["ingredient"], "salt");
        assert!(meal["minutes"].as_i64().unwrap() <= 20);
    }

    #[test]
    fn the_oldest_lot_goes_first() {
        let mut store = kitchen_with(&[
            ("ground beef", "2026-12-06"), // lot-1, use by 12-08
            ("ground beef", "2026-12-05"), // lot-2, use by 12-07
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
        ]);
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(meal["protein"]["lot"], "lot-2");
        assert_eq!(meal["days_left"], json!(1));
    }

    #[test]
    fn every_aging_lot_counts_not_only_the_oldest() {
        // Lettuce is the oldest either way; the chicken is also due, the eggs are not.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("eggs", "2026-12-05"),
            ("spaghetti", "2026-12-01"),
            ("soy sauce", "2026-12-01"),
            ("lettuce", "2026-12-01"),
        ]);
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(name(&meal, "protein"), "chicken thighs");
    }

    #[test]
    fn dislikes_and_diet_are_left_out() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("eggs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("pesto", "2026-12-05"),
            ("lettuce", "2026-12-04"),
        ]);
        profile::set(&mut store, &profile::Answers { diet: Some("vegetarian"), ..Default::default() }).unwrap();
        store
            .run("MATCH (p:Person {name: 'me'}), (i:Ingredient {name: 'pesto'}) CREATE (p)-[:DISLIKES]->(i)", Json::Null)
            .unwrap();
        let result = suggest(&mut store, TODAY, 5).unwrap();
        for meal in result["meals"].as_array().unwrap() {
            assert_eq!(name(meal, "protein"), "eggs");
            assert_eq!(name(meal, "sauce"), "salsa");
        }
    }

    #[test]
    fn sauces_and_carbs_rotate_after_a_meal() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("spaghetti", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("soy sauce", "2026-12-01"),
            ("broccoli", "2026-12-04"),
        ]);
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        let lots: Vec<String> = ["protein", "carb", "sauce", "vegetable"]
            .iter()
            .map(|s| meal[*s]["lot"].as_str().unwrap().to_string())
            .collect();
        let eaten = ate(&mut store, &lots, TODAY, Some("lunch"), meal["vegetable"]["prep"].as_str()).unwrap();
        assert_eq!(eaten["meal"], "meal-1");
        let next = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_ne!(name(&next, "sauce"), name(&meal, "sauce"));
        assert_ne!(name(&next, "carb"), name(&meal, "carb"));
        assert_ne!(next["vegetable"]["prep"], meal["vegetable"]["prep"], "the prep rotates too");
    }

    #[test]
    fn thin_stock_gives_a_simpler_meal() {
        // The only sauce was in the last meal, and the only protein takes 8 hours.
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("carrots", "2026-12-04"),
            ("canned chickpeas", "2026-12-01"),
        ]);
        ate(&mut store, &["lot-3".into(), "lot-5".into()], TODAY, None, None).unwrap();
        let result = suggest(&mut store, TODAY, 1).unwrap();
        assert_eq!(result["missing"], json!(["sauce"]));
        assert!(result["simpler"].as_bool().unwrap());
        let meal = first(&result);
        assert_eq!(name(meal, "protein"), "canned chickpeas", "pork bones take longer than 20 minutes");

        let mut bare = kitchen_with(&[("carrots", "2026-12-04")]);
        let result = suggest(&mut bare, TODAY, 1).unwrap();
        assert_eq!(result["slots"], json!(["vegetable"]));
    }

    #[test]
    fn an_empty_kitchen_has_no_meal() {
        let mut store = kitchen_with(&[]);
        assert_eq!(suggest(&mut store, TODAY, 1).unwrap_err().code(), "MEAL_NOT_FOUND");
    }

    #[test]
    fn ate_takes_servings_and_checks_preps() {
        let mut store = kitchen_with(&[("zucchini", "2026-12-04"), ("rice", "2026-12-01")]);
        let err = ate(&mut store, &["lot-1".into()], TODAY, None, Some("fresh")).unwrap_err();
        assert!(err.fix().contains("sauteed"), "{}", err.fix());
        let meal = ate(&mut store, &["lot-1".into(), "lot-2".into()], TODAY, None, Some("roasted")).unwrap();
        assert_eq!(meal["minutes"], json!(25));
        let used = meal["used"].as_array().unwrap();
        assert_eq!(used.len(), 2);
        assert!(used.iter().any(|u| u["ingredient"] == "zucchini" && u["servings_left"] == json!(1.0)));
        assert_eq!(ate(&mut store, &["lot-9".into()], TODAY, None, None).unwrap_err().code(), "LOT_NOT_FOUND");
    }
}
