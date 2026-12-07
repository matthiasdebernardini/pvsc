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
/// The seeds the one-trip versus two-trip comparison runs: `SEED` first.
pub const SEEDS: &[u64] = &[42, 1, 7, 13, 99];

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
pub const SUBSTITUTE: Question = Question {
    title: "Substitute",
    file: "queries/6-substitute.cypher",
    cypher: include_str!("../queries/6-substitute.cypher"),
};
pub const ONE_PURCHASE: Question = Question {
    title: "One purchase, start to finish",
    file: "queries/7-one-purchase.cypher",
    cypher: include_str!("../queries/7-one-purchase.cypher"),
};

/// The planned meals' holds on some lots: per lot and meal, the servings.
const HOLDS_ON: &str = "MATCH (m:Meal {status: 'planned'})-[p:PLANS_TO_USE]->(l:Lot) WHERE l.id IN $lots
                        RETURN l.id AS lot, m.id AS meal, toString(m.date) AS date, sum(p.servings) AS servings
                        ORDER BY lot, date, meal";

/// Load the committed catalogue, pairings and dishes, built into the binary.
pub fn load_committed(store: &mut Store) -> Result<()> {
    catalog::load(store, &catalog::parse(catalog::BUILT_IN)?)?;
    pairings::load(store, &pairings::parse_csv(pairings::BUILT_IN)?)?;
    dishes::load(store, &dishes::parse(dishes::BUILT_IN)?)?;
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

fn run(seed: u64, trips: usize) -> Options<'static> {
    Options { start: START, weeks: WEEKS, seed, trips, modes: None }
}

/// Build the demo: two trips a week into `store`, one trip into `one`, both
/// fresh, for `SEED`; the other `SEEDS` in memory, for the comparison; then
/// plan the next week in `store` and ask the graph questions.
pub fn demo(store: &mut Store, one: &mut Store) -> Result<Json> {
    load_committed(store)?;
    load_committed(one)?;
    let two_trips = simulate::simulate(store, &run(SEED, 2))?;
    let one_trip = simulate::simulate(one, &run(SEED, 1))?;
    let mut seeds = vec![seed_row(SEED, store, one, &two_trips, &one_trip)?];
    for &seed in SEEDS.iter().filter(|s| **s != SEED) {
        let (mut a, mut b) = (Store::open(":memory:")?, Store::open(":memory:")?);
        load_committed(&mut a)?;
        load_committed(&mut b)?;
        let x = simulate::simulate(&mut a, &run(seed, 2))?;
        let y = simulate::simulate(&mut b, &run(seed, 1))?;
        seeds.push(seed_row(seed, &mut a, &mut b, &x, &y)?);
    }
    let comparison = compare(seeds, &two_trips, &one_trip);

    // The Monday after: plan the next week in the cycle's next mode.
    let today = text(&store.rows("RETURN toString(date($d) + duration({days: 1})) AS d", json!({"d": two_trips["end"]}))?[0], "d");
    let mode = MODE_CYCLE[WEEKS as usize % MODE_CYCLE.len()];
    let next_week = plan::week(store, &today, Some(mode))?;
    shop::reserve(store, &today)?;
    let (person, _) = profile::get(store)?;
    let w = person.weights();

    let questions = vec![
        one_purchase(store, &today, &person.shop_days)?,
        ask(store, &GROCERY_LOOP, json!({"today": today}))?,
        ask(store, &USE_IT_UP, use_it_up_params(&today, &w))?,
        ask(store, &FOLLOW_THE_DOLLAR, json!({}))?,
        cancel_a_meal(store, &today, &person.shop_days)?,
        why_this_suggestion(store, &today)?,
        substitute(store, &today)?,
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
                "binned_items": wk["binned_items"], "fallbacks": wk["fallbacks"],
            })).collect::<Vec<_>>(),
            "totals": one_trip["totals"],
        },
        "comparison": comparison,
        "next_week": next_week,
        "questions": questions,
        "aggregates": "waste per week and liking per ingredient are plain aggregates (`pvsc log`, `pvsc likes`), not graph questions",
    }))
}

fn total(run: &Json, key: &str) -> f64 {
    run["totals"][key].as_f64().unwrap_or(0.0)
}

fn weeks(run: &Json) -> impl Iterator<Item = &Json> {
    run["weeks"].as_array().into_iter().flatten()
}

/// How many planned dishes a run ate through `suggest` instead.
fn suggested(run: &Json) -> i64 {
    weeks(run).map(|w| w["eaten"]["from_suggest"].as_i64().unwrap_or(0)).sum()
}

/// One seed's two runs side by side: `a` two trips a week into `two`, `b` one
/// trip into `one`.
fn seed_row(seed: u64, two: &mut Store, one: &mut Store, a: &Json, b: &Json) -> Result<Json> {
    let stock = "MATCH (l:Lot) WHERE l.servings_left > 0 RETURN sum(l.servings_left * l.cost / l.servings)";
    Ok(json!({
        "seed": seed,
        "binned": {
            "two_trips": total(a, "binned"), "one_trip": total(b, "binned"),
            "one_trip_minus_two": cents(total(b, "binned") - total(a, "binned")),
        },
        "groceries": {"two_trips": total(a, "groceries"), "one_trip": total(b, "groceries")},
        "trips": {"two_trips": total(a, "trips"), "one_trip": total(b, "trips")},
        "from_suggest": {"two_trips": suggested(a), "one_trip": suggested(b)},
        "in_stock_after": {"two_trips": dollars(two, stock)?, "one_trip": dollars(one, stock)?},
    }))
}

/// One run's working for the comparison: binned dollars week by week, the
/// first stocking trip (the empty kitchen's first day) apart from the rest of
/// the groceries, every binned item from its `Binning`, and why each planned
/// dish was not eaten as planned.
fn working(run: &Json) -> Json {
    let first = weeks(run).next().and_then(|w| w["trips"].as_array()).and_then(|t| t.first()).cloned().unwrap_or(Json::Null);
    let first_total = first["total"].as_f64().unwrap_or(0.0);
    let all = |key: &str| -> Vec<Json> { weeks(run).flat_map(|w| w[key].as_array().cloned().unwrap_or_default()).collect() };
    json!({
        "binned_by_week": weeks(run).map(|w| json!({"week": w["week"], "mode": w["mode"], "binned": w["binned"]})).collect::<Vec<_>>(),
        "groceries": {
            "first_stocking_trip": {"trip": first["trip"], "date": first["date"], "total": first_total},
            "the_rest": cents(total(run, "groceries") - first_total),
        },
        "binned_items": all("binned_items"),
        "fallbacks": all("fallbacks"),
    })
}

/// The video's two-trip claim, by the simulator's own rules: binned dollars
/// with one trip and with two from the same seed, for every seed in `SEEDS`
/// (`seeds`, one `seed_row` each), and for `SEED` the working of both runs
/// (`a` two trips, `b` one). Every simulated week runs to its Sunday, so
/// every week is finished; what is still in stock after the last day is
/// shown apart, not counted as waste.
fn compare(seeds: Vec<Json>, a: &Json, b: &Json) -> Json {
    let gaps: Vec<f64> = seeds.iter().map(|s| s["binned"]["one_trip_minus_two"].as_f64().unwrap_or(0.0)).collect();
    let count = |f: fn(f64) -> bool| gaps.iter().filter(|g| f(**g)).count();
    // The seed draws the skips, the busy days, the hidden taste and the
    // prices of meals out; how many different binned results they give
    // shows here.
    let mut outcomes: Vec<String> = seeds.iter().map(|s| s["binned"].to_string()).collect();
    outcomes.sort();
    outcomes.dedup();
    json!({
        "finished_weeks": weeks(a).count(),
        "seeds": seeds,
        "summary": {
            "seeds": gaps.len(),
            "two_trips_binned_less": count(|g| g > 0.0),
            "one_trip_binned_less": count(|g| g < 0.0),
            "same": count(|g| g == 0.0),
            "mean_one_trip_minus_two": cents(gaps.iter().sum::<f64>() / gaps.len().max(1) as f64),
            "distinct_binned_results": outcomes.len(),
            "what_the_seed_changes": format!(
                "which planned home dishes are skipped for a meal out (chance {} each), which days are busy (chance {} each: a dish longer than the profile's minutes gives way to the first suggestion), the hidden taste behind each rating, the rating noise and the price of each meal out; nothing else in a run is random",
                simulate::SKIP_CHANCE,
                simulate::BUSY_CHANCE
            ),
        },
        "working": {"seed": SEED, "two_trips": working(a), "one_trip": working(b)},
        "honesty": "plain aggregates over simulated weeks: the simulator eats what the planner offers and follows its own rules, so this shows what those rules give, not what real kitchens do",
    })
}

/// Question 2's parameters from the profile: the household's servings, the
/// diet's excluded animal kinds and the longest a meal may take.
pub fn use_it_up_params(today: &str, w: &profile::Weights) -> Json {
    json!({"today": today, "days": EXPIRING_DAYS, "store": w.store, "servings": w.servings, "excluded": w.excluded, "max": w.max_minutes})
}

/// Question 7, asked first: one purchase, start to finish. The purchase is
/// the bought lot with the lowest id number that has a leftover of a
/// leftover down its chain and that a planned meal on or after `today`
/// still holds. Then that
/// meal's cancel, inside a transaction that is rolled back: the holds it
/// frees (with dollars) and the planned meals that could take each lot
/// (question 4's Cypher), the holds the allocation gives other meals once
/// it is rewritten, and the lines that leave the list of the trip that
/// shops for the meal. The meal is the first holder, in date order, that a
/// trip after `today` shops for and whose cancel drops a purchase, else the
/// first such holder.
fn one_purchase(store: &mut Store, today: &str, shop_days: &[String]) -> Result<Json> {
    let picked = store.rows(
        "MATCH (:Trip)-[:BOUGHT]->(l:Lot)<-[:MADE_FROM*2..]-(:Lot)
         MATCH (m:Meal {status: 'planned'})-[:PLANS_TO_USE]->(l) WHERE m.date >= date($today)
         RETURN DISTINCT l.id AS lot ORDER BY size(lot), lot LIMIT 1",
        json!({"today": today}),
    )?;
    let Some(lot) = picked.first().map(|r| text(r, "lot")) else {
        return Ok(json!({"question": ONE_PURCHASE.title, "file": ONE_PURCHASE.file, "cypher": ONE_PURCHASE.cypher,
                         "rows": [], "message": "no purchase with a leftover of a leftover is held by a planned meal"}));
    };
    let mut answer = ask(store, &ONE_PURCHASE, json!({"lot": lot}))?;

    // The holders a trip after today shops for, each with that trip.
    let first_trip = shop::next_trip(store, today, shop_days)?;
    let holders = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}})-[:PLANS_TO_USE]->(:Lot {{id: $lot}}) WHERE m.date >= date($trip)
             WITH DISTINCT m, m.time AS time
             RETURN m.id AS meal, toString(m.date) AS date ORDER BY m.date, {}, m.id",
            plan::TIME_ORDER
        ),
        json!({"lot": lot, "trip": first_trip}),
    )?;
    let mut chosen = None;
    for h in &holders {
        let (meal, date) = (text(h, "meal"), text(h, "date"));
        let mut trip = first_trip.clone();
        loop {
            let next = shop::next_trip(store, &trip, shop_days)?;
            if next > date {
                break;
            }
            trip = next;
        }
        let holds = store.rows(
            "MATCH (m:Meal {id: $meal})-[p:PLANS_TO_USE]->(l:Lot)
             OPTIONAL MATCH (l)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
             RETURN l.id AS lot, coalesce(l.name, i.name) AS name, p.need AS need, p.servings AS servings,
                    round(p.servings * l.cost / l.servings, 2) AS dollars
             ORDER BY lot, need",
            json!({"meal": meal}),
        )?;
        let lots: Vec<String> = holds.iter().map(|r| text(r, "lot")).collect();
        let before = store.rows(HOLDS_ON, json!({"lots": lots}))?;
        let (list, after) = store.rolled_back(|s| {
            let list = shop::cancel_with_list(s, &meal, &trip, None)?;
            shop::reserve(s, today)?;
            Ok((list, s.rows(HOLDS_ON, json!({"lots": lots}))?))
        })?;
        let drops = list["dropped"].as_array().is_some_and(|d| !d.is_empty());
        let found = (meal, date, trip, holds, before, list, after);
        if drops {
            chosen = Some(found);
            break;
        }
        chosen.get_or_insert(found);
    }
    let Some((meal, date, trip, holds, before, list, after)) = chosen else {
        answer["cancel"] = json!({"message": format!("no planned meal a trip after {today} shops for holds {lot}")});
        return Ok(answer);
    };

    // Who could take each freed lot: question 4's rows for the meal.
    let could = store.rows(CANCEL_A_MEAL.cypher, json!({"meal": meal}))?;
    let could_take = |lot: &Json| -> Json {
        could
            .iter()
            .flat_map(|r| r["holds"].as_array().cloned().unwrap_or_default())
            .find(|h| &h["lot"] == lot)
            .map_or(json!([]), |h| h["other_planned_meals"].clone())
    };
    let freed: Vec<Json> = holds
        .iter()
        .map(|h| {
            let mut row = Json::Object(h.clone());
            row["could_take"] = could_take(&h["lot"]);
            row
        })
        .collect();
    // What the rewritten allocation gives the other meals: holds that grew.
    let servings = |rows: &[Row], lot: &Json, m: &Json| -> f64 {
        rows.iter().filter(|r| &r["lot"] == lot && &r["meal"] == m).fold(0.0, |s, r| s + r["servings"].as_f64().unwrap_or(0.0))
    };
    let taken: Vec<Json> = after
        .iter()
        .filter_map(|r| {
            let was = servings(&before, &r["lot"], &r["meal"]);
            let now = r["servings"].as_f64().unwrap_or(0.0);
            (now > was + 1e-9).then(|| json!({"lot": r["lot"], "meal": r["meal"], "date": r["date"], "servings_before": was, "servings_after": now}))
        })
        .collect();
    let dish = store.scalar("MATCH (:Meal {id: $id})-[:OF_DISH]->(d:Dish) RETURN d.name", json!({"id": meal}))?;
    answer["cancel"] = json!({
        "meal": meal, "dish": dish, "date": date, "trip": trip, "rolled_back": true,
        "freed": freed, "taken_after": taken,
        "list": {"dropped": list["dropped"], "added": list["added"], "saved": list["saved"],
                 "before": list["before"]["total"], "after": list["after"]["total"]},
    });
    answer["why_this_lot"] = json!(
        "the bought lot with the lowest id number that has a leftover of a leftover down its MADE_FROM chain and that a planned meal on or after today still holds"
    );
    Ok(answer)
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

/// Question 6: what could take the place of one need of a planned meal. The
/// need is the first one, in meal order (from `today`) and then by name,
/// that the meal holds stock for and that some other lot in stock could
/// replace.
fn substitute(store: &mut Store, today: &str) -> Result<Json> {
    let held = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}})-[r:PLANS_TO_USE]->(:Lot) WHERE m.date >= date($today)
             WITH DISTINCT m, m.time AS time, r.need AS need
             RETURN m.id AS meal, need ORDER BY m.date, {}, m.id, need",
            plan::TIME_ORDER
        ),
        json!({"today": today}),
    )?;
    let mut first = None;
    for h in &held {
        let params = crate::swap::params(store, &text(h, "meal"), &text(h, "need"))?;
        let answer = ask(store, &SUBSTITUTE, params)?;
        if answer["rows"][0]["lot"].is_string() {
            return Ok(answer);
        }
        first.get_or_insert(answer);
    }
    Ok(first.unwrap_or_else(|| {
        json!({"question": SUBSTITUTE.title, "file": SUBSTITUTE.file, "cypher": SUBSTITUTE.cypher,
               "rows": [], "message": "no planned meal holds any stock"})
    }))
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
        assert!(num(&cmp["seeds"][0]["trips"]["two_trips"]) > num(&cmp["seeds"][0]["trips"]["one_trip"]));
        assert!(demo["next_week"]["planned"]["meals"].as_i64().unwrap() > 0);
        let all = demo["questions"].as_array().unwrap();
        assert_eq!(all.len(), 7);
        let files = ["7-one-purchase", "1-grocery-loop", "2-use-it-up", "3-follow-the-dollar", "4-cancel-a-meal", "5-why-this-suggestion", "6-substitute"];
        for (answer, file) in all.iter().zip(files) {
            assert!(answer["file"].as_str().unwrap().contains(file));
            assert!(answer["cypher"].as_str().unwrap().contains("MATCH"));
            assert!(!answer["rows"].as_array().unwrap().is_empty(), "{file} answered nothing");
        }
        let (trace, q) = (&all[0], &all[1..]);

        // The store holds a leftover made from a leftover.
        let deep = store.scalar("MATCH p = (:Lot)-[:MADE_FROM]->(:Lot)-[:MADE_FROM]->(:Lot) RETURN count(p)", Json::Null).unwrap();
        assert!(deep.as_i64().unwrap() > 0, "a depth-2 leftover chain");

        // 7, asked first: one purchase, start to finish. Its leaves add up to
        // the price paid, its chain goes two leftovers deep, a planned meal
        // holds it, and the steps read in order.
        let story = &trace["rows"][0];
        assert_eq!(story["adds_up"], true, "{story}");
        assert_eq!(story["deepest_leftover"], 2, "{story}");
        let steps = story["steps"].as_array().unwrap();
        assert_eq!(steps[0]["kind"], "bought");
        assert_eq!(steps[0]["dollars"], story["paid"]);
        assert!(steps.iter().any(|s| s["kind"] == "eaten" && s["hop"] == 3), "a meal fed by the leftover of a leftover");
        assert!(steps.iter().any(|s| s["kind"] == "held"), "a planned meal holds it");
        let leaves: f64 = steps.iter().filter(|s| ["eaten", "binned", "in stock"].contains(&s["kind"].as_str().unwrap())).map(|s| num(&s["dollars"])).sum();
        assert!((leaves - num(&story["paid"])).abs() < 0.05, "{leaves} vs {}", story["paid"]);
        let past: Vec<&str> = steps.iter().filter(|s| !["in stock", "held"].contains(&s["kind"].as_str().unwrap())).map(|s| s["date"].as_str().unwrap()).collect();
        assert!(past.windows(2).all(|w| w[0] <= w[1]), "the story runs by date: {past:?}");
        // The cancel of a meal holding it was rolled back; it freed the
        // purchase and dropped a line from the list.
        let cancel = &trace["cancel"];
        assert_eq!(cancel["rolled_back"], true);
        assert!(cancel["freed"].as_array().unwrap().iter().any(|f| f["lot"] == trace["params"]["lot"] && num(&f["dollars"]) > 0.0), "{cancel}");
        assert!(!cancel["list"]["dropped"].as_array().unwrap().is_empty(), "{cancel}");
        assert!(num(&cancel["list"]["saved"]) > 0.0);
        let status = store.scalar("MATCH (m:Meal {id: $id}) RETURN m.status", json!({"id": cancel["meal"]})).unwrap();
        assert_eq!(status, "planned", "the cancel was rolled back");
        // Every purchase in the store adds up the same way.
        let lots = store.rows("MATCH (:Trip)-[:BOUGHT]->(l:Lot) RETURN l.id AS lot", Json::Null).unwrap();
        for l in &lots {
            let r = rows(&mut store, &ONE_PURCHASE, json!({"lot": l["lot"]}));
            assert_eq!(r[0]["adds_up"], true, "{:?}", r[0]);
        }

        // The seed drives what happens: the five seeds bin five different amounts.
        assert!(cmp["summary"]["distinct_binned_results"].as_u64().unwrap() > 1, "{}", cmp["summary"]);

        // 1. One row per bought lot; a lot fed through a leftover names it,
        // through two leftovers somewhere.
        let bought = store.scalar("MATCH (:Trip)-[:BOUGHT]->(l:Lot) RETURN count(l)", Json::Null).unwrap();
        let loop_rows = q[0]["rows"].as_array().unwrap();
        assert_eq!(json!(loop_rows.len()), bought);
        assert!(loop_rows.iter().any(|r| r["after_next_trip"].as_i64().unwrap() > 0));
        let two_deep = loop_rows
            .iter()
            .find(|r| r["fed"].as_array().unwrap().iter().any(|f| f["via"].as_array().unwrap().len() >= 2))
            .expect("a lot fed a meal through two leftovers");

        // 2. Every row is due within two days and still has servings; its
        // stock holds the household's servings; the profile gives the params.
        assert_eq!(q[1]["params"]["servings"], json!(1.0));
        assert_eq!(q[1]["params"]["excluded"], json!([]));
        assert_eq!(q[1]["params"]["max"], json!(20));
        for r in q[1]["rows"].as_array().unwrap() {
            assert!(r["use_by"].as_str().unwrap() <= "2027-01-06" && r["use_by"].as_str().unwrap() >= "2027-01-04", "{r}");
            assert!(num(&r["servings_left"]) > 0.0);
            assert!(r["with_stock"].as_array().unwrap().iter().all(|s| s["lot"].is_string() && num(&s["servings_left"]) >= 1.0), "{r}");
        }

        // 3. Each trip's dollars end eaten, binned or in stock, before rounding.
        let dollar_rows = q[2]["rows"].as_array().unwrap();
        for r in dollar_rows {
            assert_eq!(r["adds_up"], true, "{r}");
        }
        let paid: f64 = dollar_rows.iter().map(|r| num(&r["paid"])).sum();
        assert!((paid - num(&demo["two_trips"]["totals"]["groceries"])).abs() < 0.05);
        let trip = dollar_rows.iter().find(|r| r["trip"] == two_deep["trip"]).unwrap();
        assert!(num(&trip["eaten_as_leftovers"]) > 0.0, "{trip}");

        // 4. The cancel drops a purchase and was rolled back; each need lists
        // what the meal reserves and who else could use it.
        let cancel = &q[3];
        let meal = cancel["params"]["meal"].as_str().unwrap();
        assert!(!cancel["list"]["dropped"].as_array().unwrap().is_empty());
        assert!(cancel["list"]["before"].is_object() && cancel["list"]["after"].is_object());
        assert!(cancel["rows"].as_array().unwrap().iter().all(|r| r["meal"] == meal && r["holds"].is_array()));
        let status = store.scalar("MATCH (m:Meal {id: $id}) RETURN m.status", json!({"id": meal})).unwrap();
        assert_eq!(status, "planned", "the cancel was rolled back");

        // 5. One row per lot of the suggestion; the lot due first starts the path, with no score.
        let why = &q[4];
        assert_eq!(why["rows"].as_array().unwrap().len(), why["params"]["lots"].as_array().unwrap().len());
        assert_eq!(why["rows"][0]["path"].as_array().unwrap().len(), 1, "the lot due first starts the path");
        assert_eq!(why["rows"][0]["scores"], json!([]));
        for r in why["rows"].as_array().unwrap().iter().filter(|r| !r["path"].is_null()) {
            assert_eq!(r["scores"].as_array().unwrap().len() + 1, r["path"].as_array().unwrap().len(), "a score per link: {r}");
        }

        // 6. Candidates for one held need, best paired first, none the meal holds.
        let sub = &q[5];
        let sub_rows = sub["rows"].as_array().unwrap();
        assert!(sub_rows[0]["lot"].is_string(), "a need some stock could replace: {sub}");
        let held: Vec<&Json> = sub_rows[0]["replaces"].as_array().unwrap().iter().map(|r| &r["lot"]).collect();
        assert!(sub_rows.iter().all(|r| !held.contains(&&r["lot"]) && num(&r["free_servings"]) >= num(&r["servings"])), "{sub}");
        assert!(sub_rows.windows(2).all(|w| num(&w[0]["score"]) >= num(&w[1]["score"])), "{sub}");

        // The comparison: five seeds, and seed 42's working.
        let seeds = cmp["seeds"].as_array().unwrap();
        assert_eq!(seeds.iter().map(|s| s["seed"].as_u64().unwrap()).collect::<Vec<_>>(), SEEDS);
        for s in seeds {
            for key in ["binned", "groceries", "trips", "from_suggest", "in_stock_after"] {
                assert!(s[key]["two_trips"].is_number() && s[key]["one_trip"].is_number(), "{key}: {s}");
            }
        }
        assert_eq!(cmp["summary"]["seeds"], 5);
        let counted = ["two_trips_binned_less", "one_trip_binned_less", "same"].iter().map(|k| cmp["summary"][k].as_u64().unwrap()).sum::<u64>();
        assert_eq!(counted, 5);
        assert_eq!(seeds[0]["binned"]["two_trips"], demo["two_trips"]["totals"]["binned"], "seed 42 is the committed run");
        for (name, run) in [("two_trips", &demo["two_trips"]), ("one_trip", &demo["one_trip"])] {
            let w = &cmp["working"][name];
            assert_eq!(w["binned_by_week"].as_array().unwrap().len(), 4);
            assert_eq!(w["groceries"]["first_stocking_trip"]["date"], START);
            let groceries = num(&w["groceries"]["first_stocking_trip"]["total"]) + num(&w["groceries"]["the_rest"]);
            assert!((groceries - num(&run["totals"]["groceries"])).abs() < 0.01);
            let items = w["binned_items"].as_array().unwrap();
            let binned: f64 = items.iter().map(|i| num(&i["dollars"])).sum();
            assert!((binned - num(&run["totals"]["binned"])).abs() < 0.05, "{name}: {binned}");
            assert!(items.iter().all(|i| i["lot"].is_string() && i["name"].is_string() && i["date"].is_string()));
            // Every planned dish not eaten as planned says why.
            let fell_back: i64 = run["weeks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| ["from_suggest", "out_instead", "busy", "skipped"].iter().map(|k| w["eaten"][k].as_i64().unwrap_or(0)).sum::<i64>())
                .sum();
            let reasons = w["fallbacks"].as_array().unwrap();
            assert_eq!(reasons.len() as i64, fell_back, "{name}");
            assert!(reasons.iter().all(|r| r["meal"].is_string() && r["dish"].is_string() && r["uncovered"].is_array()));
        }
        assert!(demo["one_trip"]["weeks"].as_array().unwrap().iter().all(|w| w["binned_items"].is_array()));

        // Trip summaries keep where each line goes, what was left unmet, and a
        // weekend trip's overlap and fun-only lines.
        let trips: Vec<&Json> = demo["two_trips"]["weeks"].as_array().unwrap().iter().flat_map(|w| w["trips"].as_array().unwrap()).collect();
        assert!(trips.iter().all(|t| t["unmet"].is_array() && t["lines"].as_array().unwrap().iter().all(|l| l["keep_in"].is_string())));
        assert!(trips.iter().any(|t| t["kind"] == "weekend"));
        assert!(trips.iter().filter(|t| t["kind"] == "weekend").all(|t| t["overlap"].is_array() && t["fun_only"].is_array()));
    }

    fn rows(store: &mut Store, q: &Question, params: Json) -> Vec<Row> {
        store.rows(q.cypher, params).unwrap()
    }

    fn ids(lots: &[&str]) -> Vec<String> {
        lots.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn the_grocery_loop_tells_every_fate() {
        use crate::meals::{Leftover, ate};
        let mut store = crate::testing::kitchen_with(&[
            ("chicken thighs", "2026-12-07"), // lot-1: binned, never eaten
            ("bok choy", "2026-12-07"),       // lot-2: expired, not binned
            ("lettuce", "2026-12-12"),        // lot-3: not eaten yet
            ("spaghetti", "2026-12-07"),      // lot-4: eaten, the rest in a leftover in stock
            ("cucumbers", "2026-12-07"),      // lot-5: eaten, part binned
            ("bok choy", "2026-12-07"),       // lot-6: eaten, rest expired
            ("marinara", "2026-12-07"),       // lot-7: binned as a leftover
            ("chicken thighs", "2026-12-12"), // lot-8: eaten through two leftovers
            ("lettuce", "2026-12-15"),        // lot-9: after today
        ]);
        let sauce = Leftover { name: "sauce", servings: 2.0, made_from: Some(ids(&["lot-7"])), ..Default::default() };
        ate(&mut store, &ids(&["lot-5"]), "2026-12-08", None, None, Some(&sauce)).unwrap(); // lot-10
        ate(&mut store, &ids(&["lot-6"]), "2026-12-08", None, None, None).unwrap();
        crate::kitchen::bin(&mut store, "lot-5", None, "2026-12-09").unwrap();
        crate::kitchen::bin(&mut store, "lot-1", None, "2026-12-10").unwrap();
        let pasta = Leftover { name: "pasta", servings: 3.0, ..Default::default() };
        ate(&mut store, &ids(&["lot-4"]), "2026-12-12", None, None, Some(&pasta)).unwrap(); // lot-11
        let chicken = Leftover { name: "chicken", servings: 2.0, ..Default::default() };
        ate(&mut store, &ids(&["lot-8"]), "2026-12-12", None, None, Some(&chicken)).unwrap(); // lot-12
        crate::kitchen::bin(&mut store, "lot-10", None, "2026-12-13").unwrap();
        let again = Leftover { name: "chicken again", servings: 1.0, ..Default::default() };
        ate(&mut store, &ids(&["lot-12"]), "2026-12-13", None, None, Some(&again)).unwrap(); // lot-13
        ate(&mut store, &ids(&["lot-13"]), "2026-12-14", None, None, None).unwrap();

        let found = rows(&mut store, &GROCERY_LOOP, json!({"today": "2026-12-14"}));
        let fate = |lot: &str| found.iter().find(|r| r["lot"] == lot).map(|r| r["fate"].as_str().unwrap().to_string());
        assert_eq!(fate("lot-1").as_deref(), Some("binned, never eaten"));
        assert_eq!(fate("lot-2").as_deref(), Some("expired, not binned"));
        assert_eq!(fate("lot-3").as_deref(), Some("not eaten yet"));
        assert_eq!(fate("lot-4").as_deref(), Some("eaten, some still in stock"));
        assert_eq!(fate("lot-5").as_deref(), Some("eaten, part binned"));
        assert_eq!(fate("lot-6").as_deref(), Some("eaten, rest expired, not binned"));
        assert_eq!(fate("lot-7").as_deref(), Some("binned as a leftover"));
        assert_eq!(fate("lot-8").as_deref(), Some("eaten"));
        assert_eq!(fate("lot-9"), None, "bought after today");
        let spaghetti = found.iter().find(|r| r["lot"] == "lot-4").unwrap();
        assert_eq!(spaghetti["left"], json!(0.0));
        assert_eq!(spaghetti["in_stock"][0]["name"], "pasta", "the leftover holding it is named");
        let chicken = found.iter().find(|r| r["lot"] == "lot-8").unwrap();
        let vias: Vec<&Json> = chicken["fed"].as_array().unwrap().iter().map(|f| &f["via"]).collect();
        assert_eq!(vias, [&json!([]), &json!(["chicken"]), &json!(["chicken", "chicken again"])]);
    }

    #[test]
    fn use_it_up_keeps_to_the_household_the_diet_and_the_day() {
        use crate::meals::{Leftover, ate};
        let mut store = crate::testing::kitchen_with(&[]);
        // A vegetable with a strong link to chicken thighs.
        let veg = store
            .scalar(
                "MATCH (:Ingredient {name: 'chicken thighs'})-[:PAIRS_WITH]-(v:Ingredient {slot: 'vegetable'})
                 WHERE v.home = 'Fridge' AND v.fridge_days = 7 RETURN v.name ORDER BY v.name LIMIT 1",
                Json::Null,
            )
            .unwrap();
        let veg = veg.as_str().expect("chicken thighs pair with a vegetable that keeps a week").to_string();
        for (ingredient, date) in [(veg.as_str(), "2026-12-07"), ("chicken thighs", "2026-12-11"), ("bell peppers", "2026-12-13")] {
            crate::kitchen::add(&mut store, crate::kitchen::NewLot { ingredient, date: Some(date), ..Default::default() }).unwrap();
        }
        // lot-1 the vegetable, due 12-14; lot-2 chicken; lot-3 bought after today. lot-4: a leftover of 2.
        let roast = Leftover { name: "roast chicken", servings: 2.0, ..Default::default() };
        ate(&mut store, &ids(&["lot-2"]), "2026-12-12", None, None, Some(&roast)).unwrap();
        let w = profile::weights(&mut store).unwrap();
        let ask = |store: &mut Store, today: &str, w: &profile::Weights| rows(store, &USE_IT_UP, use_it_up_params(today, w));

        let found = ask(&mut store, "2026-12-12", &w);
        let row = found.iter().find(|r| r["lot"] == "lot-1").expect("the vegetable is due");
        let roast_row = row["with_stock"].as_array().unwrap().iter().find(|s| s["lot"] == "lot-4").expect("the leftover goes with it");
        assert_eq!(roast_row["name"], "roast chicken", "a leftover is named as itself");
        assert_eq!(roast_row["via"], json!([veg, "chicken thighs"]), "it pairs through what it was made from");
        assert!(!format!("{found:?}").contains("lot-3"), "bought after today");
        // Due itself two days later, the leftover pairs as what it was made from.
        let later = ask(&mut store, "2026-12-14", &w);
        let left = later.iter().find(|r| r["lot"] == "lot-4").expect("the leftover is due");
        assert_eq!((left["use_up"].clone(), left["pairs_as"].clone()), (json!("roast chicken"), json!(["chicken thighs"])));

        // A household of three: the leftover's 2 servings are not enough.
        profile::set(&mut store, &profile::Answers { household: Some(3), ..Default::default() }).unwrap();
        let w3 = profile::weights(&mut store).unwrap();
        let found = ask(&mut store, "2026-12-12", &w3);
        let row = found.iter().find(|r| r["lot"] == "lot-1").unwrap();
        assert!(row["with_stock"].as_array().unwrap().iter().all(|s| s["lot"] != "lot-4" && num(&s["servings_left"]) >= 3.0));

        // Vegetarian and 5 minutes: no meat in stock or to buy, nothing slow to buy.
        profile::set(&mut store, &profile::Answers { household: Some(1), diet: Some("vegetarian"), ..Default::default() }).unwrap();
        let mut veg_w = profile::weights(&mut store).unwrap();
        veg_w.max_minutes = 5;
        let found = ask(&mut store, "2026-12-12", &veg_w);
        for r in &found {
            assert!(r["with_stock"].as_array().unwrap().iter().all(|s| s["lot"] != "lot-4"), "{r:?}");
            if let Some(b) = r["buy"]["ingredient"].as_str() {
                let facts = store.rows("MATCH (i:Ingredient {name: $n}) RETURN i.animal AS animal, i.minutes AS minutes", json!({"n": b})).unwrap();
                assert!(!["meat", "fish"].contains(&facts[0]["animal"].as_str().unwrap()), "{b}");
                assert!(facts[0]["minutes"].as_i64().unwrap() <= 5, "{b}");
            }
        }

        // A disliked lot is not offered, nor a leftover made from something disliked.
        crate::learning::dislike(&mut store, &veg, false).unwrap();
        crate::learning::dislike(&mut store, "chicken thighs", false).unwrap();
        assert!(ask(&mut store, "2026-12-12", &w).iter().all(|r| r["lot"] != "lot-1"));
        assert!(ask(&mut store, "2026-12-14", &w).iter().all(|r| r["lot"] != "lot-4"));
    }

    #[test]
    fn cancel_a_meal_counts_every_planned_meal_that_could_use_a_lot() {
        let mut store = crate::testing::kitchen_with(&[
            ("lettuce", "2026-12-07"),         // lot-1, due 12-14
            ("marinara", "2026-12-07"),        // lot-2
            ("spaghetti", "2026-12-07"),       // lot-3
            ("canned chickpeas", "2026-12-07"), // lot-4
            ("flour tortillas", "2026-12-07"), // lot-5
            ("salsa", "2026-12-07"),           // lot-6
        ]);
        let plan = |store: &mut Store, dish: &str, date: &str| plan::add(store, dish, date, None).unwrap()["meal"].as_str().unwrap().to_string();
        let pasta = plan(&mut store, "pasta marinara", "2026-12-08");
        let tacos = plan(&mut store, "tacos", "2026-12-09");
        let salad = plan(&mut store, "big salad", "2026-12-10");
        let late = plan(&mut store, "tacos", "2026-12-20");
        shop::reserve(&mut store, "2026-12-07").unwrap();

        let lettuce = |store: &mut Store| -> Json {
            let found = rows(store, &CANCEL_A_MEAL, json!({"meal": pasta}));
            let need = found.iter().find(|r| r["need"] == "any vegetable").unwrap();
            assert_eq!(need["holds"][0]["lot"], "lot-1");
            need["holds"][0].clone()
        };
        let held = lettuce(&mut store);
        let others: Vec<(&str, &str, bool)> = held["other_planned_meals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| (o["meal"].as_str().unwrap(), o["need"].as_str().unwrap(), o["reserves"].as_bool().unwrap()))
            .collect();
        assert_eq!(others, [(tacos.as_str(), "any vegetable", true), (salad.as_str(), "lettuce", true)], "not {late}, after the use-by");
        assert_eq!(held["use_sooner"], false);

        plan::cancel(&mut store, &tacos).unwrap();
        plan::cancel(&mut store, &salad).unwrap();
        shop::reserve(&mut store, "2026-12-07").unwrap();
        let held = lettuce(&mut store);
        assert_eq!(held["other_planned_meals"], json!([]));
        assert_eq!(held["use_sooner"], true, "no other meal can use the lettuce by 12-14");
    }
}
