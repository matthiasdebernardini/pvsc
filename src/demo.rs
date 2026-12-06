//! The demo: the store judges inspect, built from nothing in one command
//! with no model key and no network.
//!
//! It loads the committed catalogue, pairings and dishes, simulates four
//! weeks from 2026-12-07 with a fixed seed and two trips a week, and the same
//! weeks with one trip into a second store, for the comparison. Then, on the
//! Monday after, it plans the next week and asks the graph questions, each
//! with its Cypher beside its answer. The Cypher lives in `queries/`, one
//! file per question, so the same text runs with `relate query --read-only`
//! against the committed `data/pvsc.rl`.

use serde_json::{Value as Json, json};

use crate::error::Result;
use crate::kitchen::{EXPIRING_DAYS, cents};
use crate::simulate::{self, MODE_CYCLE, Options};
use crate::store::{Row, Store};
use crate::{catalog, dishes, pairings, plan, profile, shop, suggest};

/// The first simulated day, a Monday.
pub const START: &str = "2026-12-07";
pub const WEEKS: i64 = 4;
pub const SEED: u64 = 42;

/// One graph question: its title, its file under `queries/`, and its Cypher.
pub struct Question {
    pub title: &'static str,
    pub file: &'static str,
    pub cypher: &'static str,
}

pub const GROCERY_LOOP: Question = Question {
    title: "Follow the grocery loop",
    file: "queries/1-grocery-loop.cypher",
    cypher: include_str!("../queries/1-grocery-loop.cypher"),
};
pub const USE_IT_UP: Question = Question {
    title: "Use it up",
    file: "queries/2-use-it-up.cypher",
    cypher: include_str!("../queries/2-use-it-up.cypher"),
};
pub const FOLLOW_THE_DOLLAR: Question = Question {
    title: "Follow the dollar",
    file: "queries/3-follow-the-dollar.cypher",
    cypher: include_str!("../queries/3-follow-the-dollar.cypher"),
};
pub const CANCEL_A_MEAL: Question = Question {
    title: "Cancel a meal",
    file: "queries/4-cancel-a-meal.cypher",
    cypher: include_str!("../queries/4-cancel-a-meal.cypher"),
};
pub const WHY_THIS_SUGGESTION: Question = Question {
    title: "Why this suggestion",
    file: "queries/5-why-this-suggestion.cypher",
    cypher: include_str!("../queries/5-why-this-suggestion.cypher"),
};

/// Load the committed catalogue, pairings and dishes, built into the binary.
pub fn load_committed(store: &mut Store) -> Result<()> {
    catalog::load(store, &catalog::parse(include_str!("../data/catalog.csv"))?)?;
    pairings::load(store, &pairings::parse_csv(include_str!("../data/pairings.csv"))?)?;
    dishes::load(store, &dishes::parse(include_str!("../data/dishes.csv"))?)?;
    Ok(())
}

/// Run a question with its parameters: the answer with its Cypher beside it.
fn ask(store: &mut Store, q: &Question, params: Json) -> Result<Json> {
    let rows = store.rows(q.cypher, params.clone())?;
    Ok(json!({"question": q.title, "file": q.file, "params": params, "cypher": q.cypher, "rows": rows}))
}

fn text(row: &Row, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

fn dollars(store: &mut Store, cypher: &str) -> Result<f64> {
    Ok(cents(store.scalar(cypher, Json::Null)?.as_f64().unwrap_or(0.0)))
}

/// Build the demo: two trips a week into `store`, one trip into `one`, both
/// fresh; then plan the next week in `store` and ask the graph questions.
pub fn demo(store: &mut Store, one: &mut Store) -> Result<Json> {
    load_committed(store)?;
    load_committed(one)?;
    let run = |trips| Options { start: START, weeks: WEEKS, seed: SEED, trips, modes: None };
    let two_trips = simulate::simulate(store, &run(2))?;
    let one_trip = simulate::simulate(one, &run(1))?;
    let comparison = compare(store, one, &two_trips, &one_trip)?;

    // The Monday after: plan the next week in the cycle's next mode.
    let today = text(&store.rows("RETURN toString(date($d) + duration({days: 1})) AS d", json!({"d": two_trips["end"]}))?[0], "d");
    let mode = MODE_CYCLE[WEEKS as usize % MODE_CYCLE.len()];
    let next_week = plan::week(store, &today, Some(mode))?;
    let (person, _) = profile::get(store)?;
    let w = person.weights();

    let questions = vec![
        ask(store, &GROCERY_LOOP, json!({"today": today}))?,
        ask(store, &USE_IT_UP, json!({"today": today, "days": EXPIRING_DAYS, "store": w.store}))?,
        ask(store, &FOLLOW_THE_DOLLAR, json!({}))?,
        cancel_a_meal(store, &today, &person.shop_days)?,
        why_this_suggestion(store, &today)?,
    ];

    Ok(json!({
        "start": START,
        "weeks": WEEKS,
        "seed": SEED,
        "today": today,
        "two_trips": two_trips,
        "one_trip": {
            "weeks": one_trip["weeks"].as_array().into_iter().flatten().map(|wk| json!({
                "week": wk["week"], "mode": wk["mode"], "trips": wk["trips"].as_array().map_or(0, Vec::len),
                "groceries": wk["groceries"], "eat_out": wk["eat_out"], "binned": wk["binned"], "eaten": wk["eaten"],
            })).collect::<Vec<_>>(),
            "totals": one_trip["totals"],
        },
        "comparison": comparison,
        "next_week": next_week,
        "questions": questions,
        "aggregates": "waste per week and liking per ingredient are plain aggregates (`pvsc log`, `pvsc likes`), not graph questions",
    }))
}

/// The video's two-trip claim, by the simulator's own rules: binned dollars
/// week by week from the same seed with one trip and with two. Every
/// simulated week runs to its Sunday, so every week is finished; what is
/// still in stock after the last day is shown apart, not counted as waste.
fn compare(two: &mut Store, one: &mut Store, a: &Json, b: &Json) -> Result<Json> {
    let weeks: Vec<Json> = a["weeks"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(b["weeks"].as_array().into_iter().flatten())
        .map(|(x, y)| {
            json!({
                "week": x["week"], "mode": x["mode"],
                "binned": {"two_trips": x["binned"], "one_trip": y["binned"]},
                "trips": {"two_trips": x["trips"].as_array().map_or(0, Vec::len), "one_trip": y["trips"].as_array().map_or(0, Vec::len)},
                "from_suggest": {"two_trips": x["eaten"]["from_suggest"].as_i64().unwrap_or(0), "one_trip": y["eaten"]["from_suggest"].as_i64().unwrap_or(0)},
            })
        })
        .collect();
    let total = |run: &Json, key: &str| run["totals"][key].as_f64().unwrap_or(0.0);
    let suggested = |run: &Json| -> i64 {
        run["weeks"].as_array().into_iter().flatten().map(|w| w["eaten"]["from_suggest"].as_i64().unwrap_or(0)).sum()
    };
    let stock = "MATCH (l:Lot) WHERE l.servings_left > 0 RETURN sum(l.servings_left * l.cost / l.servings)";
    Ok(json!({
        "finished_weeks": weeks.len(),
        "weeks": weeks,
        "binned": {
            "two_trips": total(a, "binned"), "one_trip": total(b, "binned"),
            "one_trip_minus_two": cents(total(b, "binned") - total(a, "binned")),
        },
        "groceries": {"two_trips": total(a, "groceries"), "one_trip": total(b, "groceries")},
        "trips": {"two_trips": total(a, "trips"), "one_trip": total(b, "trips")},
        "from_suggest": {"two_trips": suggested(a), "one_trip": suggested(b)},
        "in_stock_after": {"two_trips": dollars(two, stock)?, "one_trip": dollars(one, stock)?},
        "honesty": "plain aggregates over simulated weeks: the simulator eats what the planner offers and follows its own rules, so this shows what those rules give, not what real kitchens do",
    }))
}

/// Question 4: the stock a planned meal holds (the Cypher), and what
/// cancelling it does to the next trip's PCSV list. The cancel runs inside a
/// transaction that is rolled back, so the store keeps the meal planned. The
/// meal is the first planned dish in the trip's window whose cancel drops a
/// purchase.
fn cancel_a_meal(store: &mut Store, today: &str, shop_days: &[String]) -> Result<Json> {
    let trip = shop::next_trip(store, today, shop_days)?;
    let until = shop::next_trip(store, &trip, shop_days)?;
    let candidates = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}})-[:OF_DISH]->(:Dish)
             WHERE m.date >= date($from) AND m.date < date($to)
             WITH m, m.time AS time
             RETURN m.id AS meal ORDER BY m.date, {}, m.id",
            plan::TIME_ORDER
        ),
        json!({"from": trip, "to": until}),
    )?;
    let mut chosen = None;
    for c in &candidates {
        let meal = text(c, "meal");
        let list = store.rolled_back(|s| shop::cancel_with_list(s, &meal, &trip, None))?;
        if list["dropped"].as_array().is_some_and(|d| !d.is_empty()) {
            chosen = Some((meal, list));
            break;
        }
    }
    let Some((meal, list)) = chosen else {
        return Ok(json!({"question": CANCEL_A_MEAL.title, "file": CANCEL_A_MEAL.file, "cypher": CANCEL_A_MEAL.cypher,
                         "rows": [], "message": "no planned meal in the next trip's window drops a purchase"}));
    };
    let mut answer = ask(store, &CANCEL_A_MEAL, json!({"meal": meal}))?;
    answer["list"] = json!({
        "trip": trip, "dropped": list["dropped"], "added": list["added"], "saved": list["saved"],
        "before": list["before"], "after": list["after"],
    });
    answer["rolled_back"] = json!(true);
    Ok(answer)
}

/// Question 5: the first meal `suggest` offers on `today`, and the path
/// behind it.
fn why_this_suggestion(store: &mut Store, today: &str) -> Result<Json> {
    let offer = suggest::suggest(store, today, 1)?;
    let meal = offer["meals"][0].clone();
    let lots: Vec<Json> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
        .iter()
        .filter_map(|slot| meal[*slot]["lot"].as_str().map(|l| json!(l)))
        .collect();
    let mut answer = ask(store, &WHY_THIS_SUGGESTION, json!({"lots": lots}))?;
    answer["suggestion"] = meal;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(v: &Json) -> f64 {
        v.as_f64().unwrap_or(0.0)
    }

    #[test]
    fn the_demo_answers_every_graph_question_from_its_query_file() {
        let mut store = Store::open(":memory:").unwrap();
        let mut one = Store::open(":memory:").unwrap();
        let demo = demo(&mut store, &mut one).unwrap();
        assert_eq!(demo["today"], "2027-01-04", "the Monday after four weeks");
        assert_eq!(demo["two_trips"]["weeks"].as_array().unwrap().len(), 4);
        let cmp = &demo["comparison"];
        assert_eq!(cmp["finished_weeks"], 4);
        assert!(num(&cmp["trips"]["two_trips"]) > num(&cmp["trips"]["one_trip"]));
        assert!(demo["next_week"]["planned"]["meals"].as_i64().unwrap() > 0);
        let q = demo["questions"].as_array().unwrap();
        assert_eq!(q.len(), 5);
        for (answer, file) in q.iter().zip(["1-grocery-loop", "2-use-it-up", "3-follow-the-dollar", "4-cancel-a-meal", "5-why-this-suggestion"]) {
            assert!(answer["file"].as_str().unwrap().contains(file));
            assert!(answer["cypher"].as_str().unwrap().contains("MATCH"));
            assert!(!answer["rows"].as_array().unwrap().is_empty(), "{file} answered nothing");
        }

        // 1. One row per bought lot; a lot fed through a leftover names it.
        let bought = store.scalar("MATCH (:Trip)-[:BOUGHT]->(l:Lot) RETURN count(l)", Json::Null).unwrap();
        let loop_rows = q[0]["rows"].as_array().unwrap();
        assert_eq!(json!(loop_rows.len()), bought);
        assert!(loop_rows.iter().any(|r| r["fed"].as_array().unwrap().iter().any(|f| !f["via"].as_array().unwrap().is_empty())));
        assert!(loop_rows.iter().any(|r| r["after_next_trip"].as_i64().unwrap() > 0));

        // 2. Every row is due within two days and still has servings.
        for r in q[1]["rows"].as_array().unwrap() {
            assert!(r["use_by"].as_str().unwrap() <= "2027-01-06" && r["use_by"].as_str().unwrap() >= "2027-01-04", "{r}");
            assert!(num(&r["servings_left"]) > 0.0);
        }

        // 3. Each trip's dollars end eaten, binned or in stock.
        for r in q[2]["rows"].as_array().unwrap() {
            let sum = num(&r["eaten"]) + num(&r["binned"]) + num(&r["in_stock"]);
            assert!((sum - num(&r["paid"])).abs() <= 0.02, "{r}");
        }
        let paid: f64 = q[2]["rows"].as_array().unwrap().iter().map(|r| num(&r["paid"])).sum();
        assert!((paid - num(&demo["two_trips"]["totals"]["groceries"])).abs() < 0.05);

        // 4. The cancel drops a purchase and was rolled back.
        let cancel = &q[3];
        let meal = cancel["params"]["meal"].as_str().unwrap();
        assert!(!cancel["list"]["dropped"].as_array().unwrap().is_empty());
        assert!(cancel["rows"].as_array().unwrap().iter().all(|r| r["meal"] == meal));
        let status = store.scalar("MATCH (m:Meal {id: $id}) RETURN m.status", json!({"id": meal})).unwrap();
        assert_eq!(status, "planned", "the cancel was rolled back");

        // 5. One row per lot of the suggestion, each joined to the lot due first or saying it is not.
        let why = &q[4];
        assert_eq!(why["rows"].as_array().unwrap().len(), why["params"]["lots"].as_array().unwrap().len());
        assert_eq!(why["rows"][0]["path"].as_array().unwrap().len(), 1, "the lot due first starts the path");
    }
}
