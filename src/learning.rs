//! Learning: what the person rates, dislikes and is bored of.
//!
//! `(Person)-[:RATED {score}]->(Meal)` holds a 1 to 5 rating of a meal eaten
//! at home or out. Liking per ingredient is a plain aggregate over the rated
//! meals: each meal counts once for each ingredient it used, and a leftover
//! credits the ingredients it was made from, down its `MADE_FROM` chain to
//! the bought lots. The mean is shrunk towards the person's mean rating as if
//! `PRIOR_MEALS` more meals had scored that mean, so one good meal moves an
//! ingredient only a little. `lift` is liking minus the person's mean:
//! `suggest` adds it to a meal's score with the variety weight, and the
//! shopping lists prefer liked ingredients for a dish's any-ingredient needs.
//!
//! `(Person)-[:DISLIKES]->(Ingredient)` is never suggested or bought.
//! `(Person)-[:BORED_OF {until}]->(Ingredient)` is skipped by `suggest` and
//! by the lists' choices through the `until` date.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::profile::PERSON;
use crate::store::{Row, Store};

/// Rated meals an ingredient's liking starts from, all at the person's mean.
pub const PRIOR_MEALS: f64 = 3.0;

/// The ingredients a bound meal `m` used, a leftover crediting its sources.
/// Binds `i`.
pub const MEAL_INGREDIENTS: &str =
    "(m)-[:USED]->(:Lot)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)";

/// How many unrated meals `likes` lists.
const UNRATED_SHOWN: i64 = 5;

fn ingredient(store: &mut Store, name: &str) -> Result<Json> {
    let slot = store.scalar(
        "MATCH (i:Ingredient {name: $name}) RETURN i.slot",
        json!({"name": name}),
    )?;
    if slot.is_null() {
        return Err(Error::not_found("ingredient", name));
    }
    Ok(slot)
}

/// Rate a meal that was eaten (at home or out) from 1 to 5; a new rating
/// replaces the old one.
pub fn rate(store: &mut Store, meal: &str, score: i64) -> Result<Row> {
    if !(1..=5).contains(&score) {
        return Err(Error::invalid(
            format!("rating {score} is outside 1 to 5"),
            "Rate the meal from 1 (never again) to 5 (loved it).",
        ));
    }
    let status = store.scalar(
        "MATCH (m:Meal {id: $id}) RETURN m.status",
        json!({"id": meal}),
    )?;
    match status.as_str() {
        None => return Err(Error::not_found("eaten", meal)),
        Some("eaten" | "out") => {}
        Some(other) => {
            return Err(Error::invalid(
                format!("{meal} is {other}, not eaten"),
                format!("Eat it first with `pvsc ate --meal={meal}`, then rate it."),
            ));
        }
    }
    let rows = store.rows(
        &format!(
            "MERGE (p:Person {{name: $person}})
             WITH p MATCH (m:Meal {{id: $id}})
             MERGE (p)-[r:RATED]->(m)
             SET r.score = $score
             WITH m, r
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             OPTIONAL MATCH {MEAL_INGREDIENTS}
             WITH m, r, d, i ORDER BY i.name
             RETURN m.id AS meal, m.status AS status, toString(m.date) AS date, m.time AS time, d.name AS dish,
                    r.score AS score, collect(DISTINCT i.name) AS ingredients"
        ),
        json!({"person": PERSON, "id": meal, "score": score}),
    )?;
    rows.into_iter()
        .next()
        .ok_or_else(|| Error::not_found("eaten", meal))
}

/// Mark an ingredient disliked.
pub fn dislike(store: &mut Store, name: &str) -> Result<Row> {
    mark_disliked(store, name, false)
}

/// Take the dislike mark off an ingredient.
pub fn undo_dislike(store: &mut Store, name: &str) -> Result<Row> {
    mark_disliked(store, name, true)
}

fn mark_disliked(store: &mut Store, name: &str, undo: bool) -> Result<Row> {
    let slot = ingredient(store, name)?;
    let cypher = if undo {
        "MATCH (:Person {name: $person})-[d:DISLIKES]->(:Ingredient {name: $name}) DELETE d"
    } else {
        "MERGE (p:Person {name: $person}) WITH p MATCH (i:Ingredient {name: $name}) MERGE (p)-[:DISLIKES]->(i)"
    };
    store.run(cypher, json!({"person": PERSON, "name": name}))?;
    let mut row = Row::new();
    row.insert("ingredient".into(), json!(name));
    row.insert("slot".into(), slot);
    row.insert("disliked".into(), json!(!undo));
    row.insert("dislikes".into(), dislikes(store)?);
    Ok(row)
}

/// Skip an ingredient for `days` days from `today`, today included: the
/// `until` date is the last day it is skipped. A new call replaces the date.
pub fn bored(store: &mut Store, name: &str, today: &str, days: i64) -> Result<Row> {
    if !(1..=365).contains(&days) {
        return Err(Error::invalid(
            format!("{days} days is outside 1 to 365"),
            "Pass --days from 1 to 365, like --days=14.",
        ));
    }
    let slot = ingredient(store, name)?;
    let until = store.scalar(
        "MERGE (p:Person {name: $person}) WITH p MATCH (i:Ingredient {name: $name})
         MERGE (p)-[b:BORED_OF]->(i)
         SET b.until = date($today) + duration({days: $days - 1})
         RETURN toString(b.until)",
        json!({"person": PERSON, "name": name, "today": today, "days": days}),
    )?;
    let mut row = Row::new();
    row.insert("ingredient".into(), json!(name));
    row.insert("slot".into(), slot);
    row.insert("until".into(), until);
    row.insert("days".into(), json!(days));
    Ok(row)
}

fn dislikes(store: &mut Store) -> Result<Json> {
    store.scalar(
        "OPTIONAL MATCH (:Person {name: $person})-[:DISLIKES]->(i:Ingredient) WITH i ORDER BY i.name RETURN collect(i.name)",
        json!({"person": PERSON}),
    )
}

/// The rated meals, the person's mean rating, and the liking of every
/// ingredient a rated meal used, most liked first.
fn liking(store: &mut Store) -> Result<(i64, f64, Vec<Row>)> {
    let summary = store.rows(
        "OPTIONAL MATCH (:Person {name: $person})-[r:RATED]->(:Meal) RETURN count(r) AS meals, avg(r.score) AS mean",
        json!({"person": PERSON}),
    )?;
    let rated = summary
        .first()
        .and_then(|r| r["meals"].as_i64())
        .unwrap_or(0);
    let mean = summary
        .first()
        .and_then(|r| r["mean"].as_f64())
        .unwrap_or(0.0);
    if rated == 0 {
        return Ok((0, 0.0, Vec::new()));
    }
    let items = store.rows(
        &format!(
            "MATCH (:Person {{name: $person}})-[r:RATED]->(m:Meal), {MEAL_INGREDIENTS}
             WITH DISTINCT m, r.score AS score, i
             WITH i, count(m) AS meals, toFloat(sum(score)) AS total
             WITH i, meals, total / meals AS mean_rating, (total + $prior * $mean) / (meals + $prior) AS liking
             RETURN i.name AS ingredient, i.slot AS slot, meals, round(mean_rating, 2) AS mean_rating,
                    round(liking, 3) AS liking, round(liking - $mean, 3) AS lift
             ORDER BY lift DESC, meals DESC, ingredient"
        ),
        json!({"person": PERSON, "prior": PRIOR_MEALS, "mean": mean}),
    )?;
    Ok((rated, mean, items))
}

/// Each rated ingredient's lift over the person's mean rating.
pub fn lifts(store: &mut Store) -> Result<BTreeMap<String, f64>> {
    let (_, _, items) = liking(store)?;
    Ok(items
        .iter()
        .filter_map(|r| {
            Some((
                r["ingredient"].as_str()?.to_string(),
                r["lift"].as_f64().unwrap_or(0.0),
            ))
        })
        .collect())
}

/// What has been learned on `today`: liking per ingredient, the dislikes,
/// what the person is bored of now, and the latest meals not yet rated.
pub fn likes(store: &mut Store, today: &str) -> Result<Json> {
    let (rated, mean, items) = liking(store)?;
    let bored = store.rows(
        "MATCH (:Person {name: $person})-[b:BORED_OF]->(i:Ingredient) WHERE b.until >= date($today)
         RETURN i.name AS ingredient, i.slot AS slot, toString(b.until) AS until ORDER BY until, ingredient",
        json!({"person": PERSON, "today": today}),
    )?;
    let unrated = store.rows(
        "MATCH (m:Meal) WHERE m.status IN ['eaten', 'out']
           AND NOT EXISTS { MATCH (:Person {name: $person})-[:RATED]->(m) }
         OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
         RETURN m.id AS meal, m.status AS status, toString(m.date) AS date, m.time AS time, d.name AS dish
         ORDER BY m.seq DESC LIMIT $n",
        json!({"person": PERSON, "n": UNRATED_SHOWN}),
    )?;
    Ok(json!({
        "rated_meals": rated,
        "mean_rating": (mean * 1000.0).round() / 1000.0,
        "prior_meals": PRIOR_MEALS,
        "items": items,
        "dislikes": dislikes(store)?,
        "bored": bored,
        "unrated": unrated,
        "meaning": format!(
            "liking = (sum of the ratings of the meals that used the ingredient + {PRIOR_MEALS} x the mean rating) / (those meals + {PRIOR_MEALS}); \
             lift = liking - the mean rating. Each meal counts once per ingredient, and a leftover credits what it was made from. \
             A plain aggregate, not a graph question."
        ),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meals::{self, Leftover, ate};
    use crate::testing::kitchen_with;

    const TODAY: &str = "2026-12-06";

    fn ids(lots: &[&str]) -> Vec<String> {
        lots.iter().map(|s| s.to_string()).collect()
    }

    fn item<'a>(likes: &'a Json, name: &str) -> &'a Json {
        likes["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["ingredient"] == name)
            .unwrap_or(&Json::Null)
    }

    #[test]
    fn liking_is_shrunk_towards_the_mean_and_counts_each_meal_once() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"), // lot-1
            ("rice", "2026-12-01"),           // lot-2
            ("eggs", "2026-12-05"),           // lot-3
            ("rice", "2026-12-01"),           // lot-4
        ]);
        // meal-1: chicken and two lots of rice (rice counts once); meal-2: eggs.
        ate(
            &mut store,
            &ids(&["lot-1", "lot-2", "lot-4"]),
            TODAY,
            None,
            None,
            None,
        )
        .unwrap();
        ate(&mut store, &ids(&["lot-3"]), TODAY, None, None, None).unwrap();
        rate(&mut store, "meal-1", 5).unwrap();
        rate(&mut store, "meal-2", 1).unwrap();
        let learned = likes(&mut store, TODAY).unwrap();
        assert_eq!(learned["rated_meals"], 2);
        assert_eq!(learned["mean_rating"], json!(3.0));
        let rice = item(&learned, "rice");
        assert_eq!(rice["meals"], 1, "two lots of rice in one meal count once");
        // (5 + 3 x 3) / (1 + 3) = 3.5, a lift of 0.5: one meal moves it only a little.
        assert_eq!(rice["liking"], json!(3.5));
        assert_eq!(rice["lift"], json!(0.5));
        assert_eq!(item(&learned, "eggs")["lift"], json!(-0.5));
        assert_eq!(
            learned["items"][0]["ingredient"], "chicken thighs",
            "ties by meals, then name"
        );
        assert_eq!(lifts(&mut store).unwrap()["eggs"], -0.5);
        // A new rating replaces the old one.
        rate(&mut store, "meal-2", 3).unwrap();
        let learned = likes(&mut store, TODAY).unwrap();
        assert_eq!(learned["rated_meals"], 2);
        assert_eq!(learned["mean_rating"], json!(4.0));
        assert_eq!(learned["unrated"], json!([]));
    }

    #[test]
    fn a_leftover_credits_what_it_was_made_from() {
        let mut store = kitchen_with(&[("ground beef", "2026-12-05"), ("rice", "2026-12-01")]);
        let chili = Leftover {
            name: "beef and rice",
            servings: 1.0,
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-1", "lot-2"]),
            TODAY,
            None,
            None,
            Some(&chili),
        )
        .unwrap();
        let leftover = store
            .scalar(
                "MATCH (:Meal {id: 'meal-1'})-[:LEFT]->(l:Lot) RETURN l.id",
                Json::Null,
            )
            .unwrap();
        let next = ate(
            &mut store,
            &[leftover.as_str().unwrap().to_string()],
            "2026-12-07",
            None,
            None,
            None,
        )
        .unwrap();
        let rated = rate(&mut store, next["meal"].as_str().unwrap(), 5).unwrap();
        assert_eq!(rated["ingredients"], json!(["ground beef", "rice"]));
        let learned = likes(&mut store, TODAY).unwrap();
        assert_eq!(item(&learned, "rice")["meals"], 1);
        assert_eq!(item(&learned, "ground beef")["meals"], 1);
        assert_eq!(learned["unrated"][0]["meal"], "meal-1");
    }

    #[test]
    fn only_eaten_meals_are_rated_from_1_to_5() {
        let mut store = kitchen_with(&[("eggs", "2026-12-05")]);
        let planned = crate::plan::add(&mut store, "fried rice", "2026-12-08", None).unwrap();
        let err = rate(&mut store, planned["meal"].as_str().unwrap(), 4).unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(err.fix().contains("pvsc ate --meal="), "{}", err.fix());
        assert_eq!(
            rate(&mut store, "meal-99", 4).unwrap_err().code(),
            "EATEN_NOT_FOUND"
        );
        let out = meals::ate_out(&mut store, TODAY, None, 12.0).unwrap();
        assert_eq!(
            rate(&mut store, out["meal"].as_str().unwrap(), 6)
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        let rated = rate(&mut store, out["meal"].as_str().unwrap(), 4).unwrap();
        assert_eq!(
            rated["ingredients"],
            json!([]),
            "a meal out credits no ingredient"
        );
    }

    #[test]
    fn dislike_and_bored_mark_ingredients() {
        let mut store = kitchen_with(&[]);
        assert_eq!(
            dislike(&mut store, "cucumbers").unwrap()["dislikes"],
            json!(["cucumbers"])
        );
        assert_eq!(
            dislike(&mut store, "cucumbers").unwrap()["dislikes"],
            json!(["cucumbers"]),
            "once"
        );
        assert_eq!(
            undo_dislike(&mut store, "cucumbers").unwrap()["dislikes"],
            json!([])
        );
        assert_eq!(
            dislike(&mut store, "lasagne").unwrap_err().code(),
            "INGREDIENT_NOT_FOUND"
        );
        let skipped = bored(&mut store, "rice", TODAY, 7).unwrap();
        assert_eq!(skipped["until"], "2026-12-12", "seven days, today included");
        assert_eq!(
            likes(&mut store, "2026-12-12").unwrap()["bored"][0]["ingredient"],
            "rice"
        );
        assert_eq!(likes(&mut store, "2026-12-13").unwrap()["bored"], json!([]));
        assert_eq!(
            bored(&mut store, "rice", TODAY, 0).unwrap_err().code(),
            "INVALID_INPUT"
        );
        let (profile, saved) = crate::profile::get(&mut store).unwrap();
        assert!(!saved, "a Person made by a dislike has no answers yet");
        assert_eq!(profile, crate::profile::Profile::default());
    }
}
