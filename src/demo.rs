//! The demo: the store judges inspect, built from nothing in one command
//! with no model key and no network.
//!
//! It loads the committed catalogue, pairings and dishes and simulates eight
//! weeks from 2026-12-07 (the four week modes twice) with a fixed seed and
//! two trips a week. For the comparison it runs the same weeks on five seeds
//! in three arms (`ARMS`: two trips, one on Tuesday, one on Saturday), each
//! other run in memory. Then, on the Monday after, it plans the next week and
//! asks the graph questions, each with its Cypher beside its answer. The
//! Cypher lives in `queries/`, one file per question, so the same text runs
//! with `relate query --read-only` against the committed `data/pvsc.rl`.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use crate::error::Result;
use crate::kitchen::{EXPIRING_DAYS, cents};
use crate::simulate::{self, MODE_CYCLE, Options};
use crate::store::{Row, Store};
use crate::{catalog, dishes, pairings, plan, profile, shop, suggest};

/// The first simulated day, a Monday.
pub const START: &str = "2026-12-07";
/// Eight weeks: the four week modes twice, so the cut-off does not decide
/// what a run bins.
pub const WEEKS: i64 = 8;
/// The run kept in the store: seed 1 is the one seed whose two-trip run
/// fires all three of the person's rules (swap, dislike, bored), so the
/// store holds a `SWAP`, `DISLIKES` and `BORED_OF` link. Seed 42 fires no
/// swap and no dislike.
pub const SEED: u64 = 1;
/// The seeds the comparison runs: `SEED` first.
pub const SEEDS: &[u64] = &[1, 42, 7, 13, 99];
/// The comparison's arms, by name and shop days: the first is the run kept
/// in the store.
pub const ARMS: &[(&str, &str)] = &[("two", "tue,sat"), ("one_tue", "tue"), ("one_sat", "sat")];
/// The money and counts the comparison reports per arm, per seed and summed.
const MEASURES: &[&str] = &[
    "binned",
    "missed",
    "missed_cost",
    "unmet_needs",
    "groceries",
    "eat_out",
    "cooked",
    "end_stock",
    "trips",
];
/// How many foods the comparison lists by binned dollars.
const TOP_FOODS: usize = 10;

/// One graph question: its title, its file under `queries/`, and its Cypher.
#[non_exhaustive]
pub struct Question {
    pub title: &'static str,
    pub file: &'static str,
    pub cypher: &'static str,
}

/// Question 1: the meals each bought lot fed, through leftover chains of any length.
pub const GROCERY_LOOP: Question = Question {
    title: "Follow the grocery loop",
    file: "queries/1-grocery-loop.cypher",
    cypher: include_str!("../queries/1-grocery-loop.cypher"),
};
/// Question 2: for each lot due soon, what in stock pairs with it and the slots still missing.
pub const USE_IT_UP: Question = Question {
    title: "Use it up",
    file: "queries/2-use-it-up.cypher",
    cypher: include_str!("../queries/2-use-it-up.cypher"),
};
/// Question 3: each trip's spend, carried through lots and leftovers to eaten, binned or still kept.
pub const FOLLOW_THE_DOLLAR: Question = Question {
    title: "Follow the dollar",
    file: "queries/3-follow-the-dollar.cypher",
    cypher: include_str!("../queries/3-follow-the-dollar.cypher"),
};
/// Question 4: the lots one planned meal holds, need by need: what cancelling it frees.
pub const CANCEL_A_MEAL: Question = Question {
    title: "Cancel a meal",
    file: "queries/4-cancel-a-meal.cypher",
    cypher: include_str!("../queries/4-cancel-a-meal.cypher"),
};
/// Question 5: the path behind one suggestion, over strong pairing links.
pub const WHY_THIS_SUGGESTION: Question = Question {
    title: "Why this suggestion",
    file: "queries/5-why-this-suggestion.cypher",
    cypher: include_str!("../queries/5-why-this-suggestion.cypher"),
};
/// Question 6: for one need of a planned meal, the lots in stock that could take its place.
pub const SUBSTITUTE: Question = Question {
    title: "Substitute",
    file: "queries/6-substitute.cypher",
    cypher: include_str!("../queries/6-substitute.cypher"),
};
/// Question 7: one bought lot, forward to its trip, its meals and its leftovers at any depth.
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
    Ok(
        json!({"question": q.title, "file": q.file, "params": params, "cypher": q.cypher, "rows": rows}),
    )
}

fn text(row: &Row, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

fn options(seed: u64, shop_days: &str) -> Options<'_> {
    Options {
        start: START,
        weeks: WEEKS,
        seed,
        shop_days: Some(shop_days),
        modes: None,
    }
}

/// Build the demo into the fresh `store`: the first arm for `SEED` there,
/// every other arm and seed in memory, for the comparison; then plan the
/// next week in `store` and ask the graph questions.
pub fn demo(store: &mut Store) -> Result<Json> {
    load_committed(store)?;
    // runs[seed][arm], in the order of SEEDS and ARMS. The other runs are
    // independent, each in its own store, so they run at the same time.
    let kept = SEEDS.iter().position(|s| *s == SEED).unwrap_or(0);
    let others: Vec<(usize, usize)> = (0..SEEDS.len())
        .flat_map(|s| (0..ARMS.len()).map(move |a| (s, a)))
        .filter(|p| *p != (kept, 0))
        .collect();
    let (run, done) = std::thread::scope(|scope| {
        let handles: Vec<_> = others
            .iter()
            .map(|&(s, a)| {
                scope.spawn(move || -> Result<Json> {
                    let mut other = Store::open(":memory:")?;
                    load_committed(&mut other)?;
                    simulate::simulate(&mut other, &options(SEEDS[s], ARMS[a].1))
                })
            })
            .collect();
        let run = simulate::simulate(store, &options(SEED, ARMS[0].1));
        let done: Vec<Result<Json>> = handles
            .into_iter()
            .map(|h| h.join().expect("a simulation thread panicked"))
            .collect();
        (run, done)
    });
    let run = run?;
    let mut runs: Vec<Vec<Json>> = vec![vec![Json::Null; ARMS.len()]; SEEDS.len()];
    runs[kept][0] = run.clone();
    for (&(s, a), r) in others.iter().zip(done) {
        runs[s][a] = r?;
    }
    let comparison = compare(&runs, kept);

    // The Monday after: plan the next week in the cycle's next mode.
    let today = text(
        &store.rows(
            "RETURN toString(date($d) + duration({days: 1})) AS d",
            json!({"d": run["end"]}),
        )?[0],
        "d",
    );
    let mode = MODE_CYCLE[WEEKS as usize % MODE_CYCLE.len()];
    let next_week = plan::week(store, &today, Some(mode))?;
    shop::reserve(store, &today)?;
    let (person, _) = profile::get(store)?;
    let w = person.weights();

    let questions = vec![
        one_purchase(store, &today, &person.shop_days, &w)?,
        ask(store, &GROCERY_LOOP, json!({"today": today}))?,
        ask(store, &USE_IT_UP, use_it_up_params(&today, &w))?,
        ask(store, &FOLLOW_THE_DOLLAR, json!({}))?,
        cancel_a_meal(store, &today, &person.shop_days, &w)?,
        why_this_suggestion(store, &today)?,
        substitute(store, &today)?,
    ];

    Ok(json!({
        "start": START,
        "weeks": WEEKS,
        "seed": SEED,
        "today": today,
        "arm": ARMS[0].0,
        "run": run,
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

/// One of `MEASURES` from a run's totals: `end_stock` is its total.
fn measure(run: &Json, key: &str) -> f64 {
    if key == "end_stock" {
        run["totals"]["end_stock"]["total"].as_f64().unwrap_or(0.0)
    } else {
        total(run, key)
    }
}

/// Whether a measure is a count, not dollars.
fn is_count(key: &str) -> bool {
    ["missed", "unmet_needs", "trips"].contains(&key)
}

fn value(key: &str, x: f64) -> Json {
    if is_count(key) {
        json!(x.round() as i64)
    } else {
        json!(cents(x))
    }
}

/// One run in the comparison: each of `MEASURES`, the end stock split by
/// when it is due, the fallbacks by reason, and the person's swaps,
/// dislikes and bored-of.
fn arm_row(run: &Json) -> Json {
    let mut row = json!({});
    for key in MEASURES {
        row[*key] = value(key, measure(run, key));
    }
    let t = &run["totals"];
    row["end_stock_split"] = t["end_stock"].clone();
    row["past_due_not_binned"] = t["past_due_not_binned"].clone();
    row["fallbacks"] = t["fallbacks"].clone();
    for key in ["swaps", "dislikes", "bored", "thawed"] {
        row[key] = t[key].clone();
    }
    row
}

/// One run's working for the comparison: binned dollars week by week, the
/// first stocking trip (the empty kitchen's first day) apart from the rest of
/// the groceries, every binned item from its `Binning`, and why each planned
/// dish was not eaten as planned.
fn working(run: &Json) -> Json {
    let first = weeks(run)
        .next()
        .and_then(|w| w["trips"].as_array())
        .and_then(|t| t.first())
        .cloned()
        .unwrap_or(Json::Null);
    let first_total = first["total"].as_f64().unwrap_or(0.0);
    let all = |key: &str| -> Vec<Json> {
        weeks(run)
            .flat_map(|w| w[key].as_array().cloned().unwrap_or_default())
            .collect()
    };
    json!({
        "by_week": weeks(run)
            .map(|w| json!({"week": w["week"], "mode": w["mode"], "binned": w["binned"], "missed": w["missed"],
                            "missed_cost": w["missed_cost"], "unmet_needs": w["unmet_needs"], "trips": w["trips"].as_array().map_or(0, Vec::len)}))
            .collect::<Vec<_>>(),
        "groceries": {
            "first_stocking_trip": {"trip": first["trip"], "date": first["date"], "total": first_total},
            "the_rest": cents(total(run, "groceries") - first_total),
        },
        "binned_items": all("binned_items"),
        "fallbacks": all("fallbacks"),
    })
}

/// The shop-days question, by the simulator's own rules: every arm in
/// `ARMS` on every seed in `SEEDS` (`runs[seed][arm]`), each arm planning at
/// the same moments and running the same list commands. Per seed and summed
/// over the seeds: binned dollars beside the misses (planned meals not
/// eaten for want of stock) and what the meals eaten instead cost, the
/// needs the bought lists left unmet, groceries, eating out and the stock
/// left at the end in dollars. Then binned dollars by week mode and the
/// foods binned most, per arm, and for `SEED` (`runs[kept]`) each arm's
/// working, week by week. Every simulated week runs to its Sunday.
fn compare(runs: &[Vec<Json>], kept: usize) -> Json {
    let names: Vec<&str> = ARMS.iter().map(|(n, _)| *n).collect();
    let seeds: Vec<Json> = SEEDS
        .iter()
        .zip(runs)
        .map(|(seed, arms)| {
            let rows: serde_json::Map<String, Json> = names
                .iter()
                .zip(arms)
                .map(|(n, r)| (n.to_string(), arm_row(r)))
                .collect();
            let minus: serde_json::Map<String, Json> = names
                .iter()
                .zip(arms)
                .skip(1)
                .map(|(n, r)| {
                    (
                        n.to_string(),
                        json!(cents(total(r, "binned") - total(&arms[0], "binned"))),
                    )
                })
                .collect();
            json!({"seed": seed, "arms": rows, "binned_minus_two": minus})
        })
        .collect();

    let mut sums = json!({});
    let mut by_mode = json!({});
    let mut top = json!({});
    for (k, name) in names.iter().enumerate() {
        let arm: Vec<&Json> = runs.iter().map(|arms| &arms[k]).collect();
        let mut sum = json!({});
        for key in MEASURES {
            sum[*key] = value(key, arm.iter().map(|r| measure(r, key)).sum());
        }
        let mut reasons: BTreeMap<String, i64> = BTreeMap::new();
        for r in &arm {
            for (reason, n) in r["totals"]["fallbacks"].as_object().into_iter().flatten() {
                *reasons.entry(reason.clone()).or_default() += n.as_i64().unwrap_or(0);
            }
        }
        sum["fallbacks"] = json!(reasons);
        for key in ["swaps", "dislikes", "bored", "thawed"] {
            sum[key] = json!(
                arm.iter()
                    .map(|r| r["totals"][key].as_i64().unwrap_or(0))
                    .sum::<i64>()
            );
        }
        sums[*name] = sum;

        let mut modes: BTreeMap<String, f64> = BTreeMap::new();
        let mut foods: BTreeMap<String, (f64, usize)> = BTreeMap::new();
        let arm_weeks = arm.iter().flat_map(|r| weeks(r));
        for w in arm_weeks {
            *modes
                .entry(w["mode"].as_str().unwrap_or_default().to_string())
                .or_default() += w["binned"].as_f64().unwrap_or(0.0);
            for item in w["binned_items"].as_array().into_iter().flatten() {
                let food = foods
                    .entry(item["name"].as_str().unwrap_or_default().to_string())
                    .or_default();
                food.0 += item["dollars"].as_f64().unwrap_or(0.0);
                food.1 += 1;
            }
        }
        by_mode[*name] = json!(
            modes
                .into_iter()
                .map(|(m, d)| (m, json!(cents(d))))
                .collect::<serde_json::Map<_, _>>()
        );
        let mut foods: Vec<(String, f64, usize)> =
            foods.into_iter().map(|(n, (d, c))| (n, d, c)).collect();
        foods.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        top[*name] = json!(
            foods
                .iter()
                .take(TOP_FOODS)
                .map(|(n, d, c)| json!({"food": n, "binned": cents(*d), "binnings": c}))
                .collect::<Vec<_>>()
        );
    }

    // Per arm after the first: on how many seeds it binned less, more or the same.
    let mut signs = json!({});
    for name in &names[1..] {
        let gaps: Vec<f64> = seeds
            .iter()
            .map(|s| s["binned_minus_two"][*name].as_f64().unwrap_or(0.0))
            .collect();
        signs[*name] = json!({
            "binned_less": gaps.iter().filter(|g| **g < 0.0).count(),
            "binned_more": gaps.iter().filter(|g| **g > 0.0).count(),
            "same": gaps.iter().filter(|g| **g == 0.0).count(),
            "per_seed": gaps,
        });
    }
    // The seed draws the skips, the busy days, the hidden taste and the
    // prices of meals out; how many different binned results they give
    // shows here.
    let mut outcomes: Vec<String> = seeds
        .iter()
        .map(|s| {
            names
                .iter()
                .map(|n| s["arms"][*n]["binned"].to_string())
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    outcomes.sort();
    outcomes.dedup();
    let working: serde_json::Map<String, Json> = names
        .iter()
        .zip(&runs[kept])
        .map(|(n, r)| (n.to_string(), working(r)))
        .collect();
    json!({
        "arms": ARMS.iter().map(|(n, d)| json!({"arm": n, "shop_days": d})).collect::<Vec<_>>(),
        "weeks": WEEKS,
        "finished_weeks": weeks(&runs[kept][0]).count(),
        "seeds": seeds,
        "sums": sums,
        "binned_vs_first_arm": signs,
        "binned_by_mode": by_mode,
        "top_binned_foods": top,
        "distinct_binned_results": outcomes.len(),
        "what_the_seed_changes": format!(
            "which planned home dishes are skipped for a meal out (chance {} each), which days are busy (chance {} each: a dish longer than the profile's minutes gives way to the first suggestion), the hidden taste behind each rating (and so what the person comes to dislike), the rating noise and the price of each meal out; nothing else in a run is random",
            simulate::SKIP_CHANCE,
            simulate::BUSY_CHANCE
        ),
        "working": {"seed": SEED, "arms": working},
        "honesty": "plain aggregates over simulated weeks: the simulator eats what the planner offers and follows its own rules, so this shows what those rules give, not what real kitchens do",
    })
}

/// Question 2's parameters from the profile: the household's servings, the
/// diet's excluded animal kinds and the longest a meal may take.
pub fn use_it_up_params(today: &str, w: &profile::Weights) -> Json {
    json!({"today": today, "days": EXPIRING_DAYS, "store": w.store, "servings": w.servings, "excluded": w.excluded, "max": w.max_minutes})
}

/// Question 4's parameters: the meal, and from the profile the household's
/// servings and the diet's excluded animal kinds.
pub fn cancel_params(meal: &str, w: &profile::Weights) -> Json {
    json!({"meal": meal, "servings": w.servings, "excluded": w.excluded})
}

/// Question 7, asked first: one purchase, start to finish. The purchase is
/// the bought lot that a planned meal on or after `today` still holds with
/// the deepest leftover chain down its `MADE_FROM` (at least one leftover),
/// then the lowest id number. Then that
/// meal's cancel, inside a transaction that is rolled back: the holds it
/// frees (with dollars) and the planned meals that could take each lot
/// (question 4's Cypher), the holds the allocation gives other meals once
/// it is rewritten, and the lines that leave the list of the trip that
/// shops for the meal. The meal is the first holder, in date order, that a
/// trip after `today` shops for and whose cancel drops a purchase, else the
/// first such holder.
fn one_purchase(
    store: &mut Store,
    today: &str,
    shop_days: &[String],
    w: &profile::Weights,
) -> Result<Json> {
    let picked = store.rows(
        "MATCH (:Trip)-[:BOUGHT]->(l:Lot)<-[f:MADE_FROM*1..]-(:Lot)
         MATCH (m:Meal {status: 'planned'})-[:PLANS_TO_USE]->(l) WHERE m.date >= date($today)
         WITH l.id AS lot, max(size(f)) AS deepest
         RETURN lot ORDER BY deepest DESC, size(lot), lot LIMIT 1",
        json!({"today": today}),
    )?;
    let Some(lot) = picked.first().map(|r| text(r, "lot")) else {
        return Ok(
            json!({"question": ONE_PURCHASE.title, "file": ONE_PURCHASE.file, "cypher": ONE_PURCHASE.cypher,
                         "rows": [], "message": "no purchase with a leftover down its chain is held by a planned meal"}),
        );
    };
    let mut answer = ask(store, &ONE_PURCHASE, json!({"lot": lot}))?;

    // The holders a trip after today shops for, each with that trip.
    let first_trip = shop::next_trip(today, shop_days);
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
            let next = shop::next_trip(&trip, shop_days);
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
    let could = store.rows(CANCEL_A_MEAL.cypher, cancel_params(&meal, w))?;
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
        rows.iter()
            .filter(|r| &r["lot"] == lot && &r["meal"] == m)
            .fold(0.0, |s, r| s + r["servings"].as_f64().unwrap_or(0.0))
    };
    let taken: Vec<Json> = after
        .iter()
        .filter_map(|r| {
            let was = servings(&before, &r["lot"], &r["meal"]);
            let now = r["servings"].as_f64().unwrap_or(0.0);
            (now > was + 1e-9).then(|| json!({"lot": r["lot"], "meal": r["meal"], "date": r["date"], "servings_before": was, "servings_after": now}))
        })
        .collect();
    let dish = store.scalar(
        "MATCH (:Meal {id: $id})-[:OF_DISH]->(d:Dish) RETURN d.name",
        json!({"id": meal}),
    )?;
    answer["cancel"] = json!({
        "meal": meal, "dish": dish, "date": date, "trip": trip, "rolled_back": true,
        "freed": freed, "taken_after": taken,
        "list": {"dropped": list["dropped"], "added": list["added"], "saved": list["saved"],
                 "before": list["before"]["total"], "after": list["after"]["total"]},
    });
    answer["why_this_lot"] = json!(
        "of the bought lots a planned meal on or after today still holds and that have a leftover down their MADE_FROM chain, the one with the deepest chain, then the lowest id number"
    );
    Ok(answer)
}

/// Question 4: the stock a planned meal holds (the Cypher), and what
/// cancelling it does to the next trip's PCSV list. The cancel runs inside a
/// transaction that is rolled back, so the store keeps the meal planned. The
/// meal is the first planned dish in the trip's window whose cancel drops a
/// purchase.
fn cancel_a_meal(
    store: &mut Store,
    today: &str,
    shop_days: &[String],
    w: &profile::Weights,
) -> Result<Json> {
    let trip = shop::next_trip(today, shop_days);
    let until = shop::next_trip(&trip, shop_days);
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
        return Ok(
            json!({"question": CANCEL_A_MEAL.title, "file": CANCEL_A_MEAL.file, "cypher": CANCEL_A_MEAL.cypher,
                         "rows": [], "message": "no planned meal in the next trip's window drops a purchase"}),
        );
    };
    let mut answer = ask(store, &CANCEL_A_MEAL, cancel_params(&meal, w))?;
    answer["list"] = json!({
        "trip": trip, "dropped": list["dropped"], "added": list["added"], "saved": list["saved"],
        "before": list["before"], "after": list["after"],
    });
    answer["rolled_back"] = json!(true);
    Ok(answer)
}

/// How many of `suggest`'s meals question 5 looks through.
const SUGGESTIONS: i64 = 5;

/// Question 5: the path behind one of the meals `suggest` offers on
/// `today`. Of its top `SUGGESTIONS`, the first whose answer has a pairing
/// path of 2 or more hops, so the walk over the graph shows; else the first.
fn why_this_suggestion(store: &mut Store, today: &str) -> Result<Json> {
    let offer = suggest::suggest(store, today, SUGGESTIONS)?;
    let mut first = None;
    for (k, meal) in offer["meals"].as_array().into_iter().flatten().enumerate() {
        let lots: Vec<Json> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
            .iter()
            .filter_map(|slot| meal[*slot]["lot"].as_str().map(|l| json!(l)))
            .collect();
        let mut answer = ask(store, &WHY_THIS_SUGGESTION, json!({"lots": lots}))?;
        answer["suggestion"] = meal.clone();
        answer["rank"] = json!(k + 1);
        let deep = answer["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["hops"].as_i64().is_some_and(|h| h >= 2));
        if deep {
            answer["chosen"] = json!(format!(
                "first of the top {SUGGESTIONS} with a path of 2+ hops"
            ));
            return Ok(answer);
        }
        first.get_or_insert(answer);
    }
    Ok(match first {
        Some(mut answer) => {
            answer["chosen"] = json!(format!(
                "the first of the top {SUGGESTIONS}: none has a path of 2+ hops"
            ));
            answer
        }
        None => {
            json!({"question": WHY_THIS_SUGGESTION.title, "file": WHY_THIS_SUGGESTION.file, "cypher": WHY_THIS_SUGGESTION.cypher,
                       "rows": [], "message": format!("suggest offers no meal on {today}")})
        }
    })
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
    use std::collections::BTreeSet;

    use crate::kitchen::NewLot;

    fn num(v: &Json) -> f64 {
        v.as_f64().unwrap_or(0.0)
    }

    #[test]
    fn the_demo_answers_every_graph_question_from_its_query_file() {
        let mut store = Store::open(":memory:").unwrap();
        let demo = demo(&mut store).unwrap();
        assert_eq!(demo["today"], "2027-02-01", "the Monday after eight weeks");
        assert_eq!(demo["run"]["weeks"].as_array().unwrap().len(), 8);
        let cmp = &demo["comparison"];
        assert_eq!(cmp["finished_weeks"], 8);
        assert!(
            num(&cmp["seeds"][0]["arms"]["two"]["trips"])
                > num(&cmp["seeds"][0]["arms"]["one_tue"]["trips"])
        );
        assert!(demo["next_week"]["planned"]["meals"].as_i64().unwrap() > 0);
        let all = demo["questions"].as_array().unwrap();
        assert_eq!(all.len(), 7);
        let files = [
            "7-one-purchase",
            "1-grocery-loop",
            "2-use-it-up",
            "3-follow-the-dollar",
            "4-cancel-a-meal",
            "5-why-this-suggestion",
            "6-substitute",
        ];
        for (answer, file) in all.iter().zip(files) {
            assert!(answer["file"].as_str().unwrap().contains(file));
            assert!(answer["cypher"].as_str().unwrap().contains("MATCH"));
            assert!(
                !answer["rows"].as_array().unwrap().is_empty(),
                "{file} answered nothing"
            );
        }
        let (trace, q) = (&all[0], &all[1..]);

        // The store holds a leftover made from a leftover.
        let deep = store
            .scalar(
                "MATCH p = (:Lot)-[:MADE_FROM]->(:Lot)-[:MADE_FROM]->(:Lot) RETURN count(p)",
                Json::Null,
            )
            .unwrap();
        assert!(deep.as_i64().unwrap() > 0, "a depth-2 leftover chain");

        // 7, asked first: one purchase, start to finish. Its leaves add up to
        // the price paid, a leftover was made from it, a planned meal holds
        // it, and the steps read in order.
        let story = &trace["rows"][0];
        assert_eq!(story["adds_up"], true, "{story}");
        assert!(story["deepest_leftover"].as_i64().unwrap() >= 1, "{story}");
        let steps = story["steps"].as_array().unwrap();
        let bought = steps.iter().find(|s| s["kind"] == "bought").unwrap();
        assert_eq!(bought["dollars"], story["paid"]);
        assert!(
            steps.iter().any(|s| s["kind"] == "leftover"),
            "a leftover made from it"
        );
        assert!(
            steps.iter().any(|s| s["kind"] == "held"),
            "a planned meal holds it"
        );
        let leaves: f64 = steps
            .iter()
            .filter(|s| ["eaten", "binned", "in stock"].contains(&s["kind"].as_str().unwrap()))
            .map(|s| num(&s["dollars"]))
            .sum();
        assert!(
            (leaves - num(&story["paid"])).abs() < 0.05,
            "{leaves} vs {}",
            story["paid"]
        );
        let past: Vec<&str> = steps
            .iter()
            .filter(|s| !["in stock", "held"].contains(&s["kind"].as_str().unwrap()))
            .map(|s| s["date"].as_str().unwrap())
            .collect();
        assert!(
            past.windows(2).all(|w| w[0] <= w[1]),
            "the story runs by date: {past:?}"
        );
        // The cancel of a meal holding it was rolled back; it freed the
        // purchase and dropped a line from the list.
        let cancel = &trace["cancel"];
        assert_eq!(cancel["rolled_back"], true);
        assert!(
            cancel["freed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["lot"] == trace["params"]["lot"] && num(&f["dollars"]) > 0.0),
            "{cancel}"
        );
        assert!(
            !cancel["list"]["dropped"].as_array().unwrap().is_empty(),
            "{cancel}"
        );
        assert!(num(&cancel["list"]["saved"]) > 0.0);
        let status = store
            .scalar(
                "MATCH (m:Meal {id: $id}) RETURN m.status",
                json!({"id": cancel["meal"]}),
            )
            .unwrap();
        assert_eq!(status, "planned", "the cancel was rolled back");
        // Every purchase in the store adds up the same way.
        let lots = store
            .rows(
                "MATCH (:Trip)-[:BOUGHT]->(l:Lot) RETURN l.id AS lot",
                Json::Null,
            )
            .unwrap();
        for l in &lots {
            let r = rows(&mut store, &ONE_PURCHASE, json!({"lot": l["lot"]}));
            assert_eq!(r[0]["adds_up"], true, "{:?}", r[0]);
        }

        // The seed drives what happens: the five seeds bin different amounts.
        assert!(
            cmp["distinct_binned_results"].as_u64().unwrap() > 1,
            "{}",
            cmp["distinct_binned_results"]
        );

        // 1. One row per bought lot; a lot fed through a leftover names it,
        // through two leftovers somewhere.
        let bought = store
            .scalar(
                "MATCH (:Trip)-[:BOUGHT]->(l:Lot) RETURN count(l)",
                Json::Null,
            )
            .unwrap();
        let loop_rows = q[0]["rows"].as_array().unwrap();
        assert_eq!(json!(loop_rows.len()), bought);
        assert!(
            loop_rows
                .iter()
                .any(|r| r["after_next_trip"].as_i64().unwrap() > 0)
        );
        let two_deep = loop_rows
            .iter()
            .find(|r| {
                r["fed"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f["via"].as_array().unwrap().len() >= 2)
            })
            .expect("a lot fed a meal through two leftovers");

        // 2. Every row is due within two days and still has servings; its
        // stock holds the household's servings; the profile gives the params.
        assert_eq!(q[1]["params"]["servings"], json!(1.0));
        assert_eq!(q[1]["params"]["excluded"], json!([]));
        assert_eq!(q[1]["params"]["max"], json!(20));
        for r in q[1]["rows"].as_array().unwrap() {
            assert!(
                r["use_by"].as_str().unwrap() <= "2027-02-03"
                    && r["use_by"].as_str().unwrap() >= "2027-02-01",
                "{r}"
            );
            assert!(num(&r["servings_left"]) > 0.0);
            assert!(
                r["with_stock"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|s| s["lot"].is_string() && num(&s["servings_left"]) >= 1.0),
                "{r}"
            );
        }

        // 3. Each trip's dollars end eaten, binned or in stock, before rounding.
        let dollar_rows = q[2]["rows"].as_array().unwrap();
        for r in dollar_rows {
            assert_eq!(r["adds_up"], true, "{r}");
        }
        let paid: f64 = dollar_rows.iter().map(|r| num(&r["paid"])).sum();
        assert!((paid - num(&demo["run"]["totals"]["groceries"])).abs() < 0.05);
        let trip = dollar_rows
            .iter()
            .find(|r| r["trip"] == two_deep["trip"])
            .unwrap();
        assert!(num(&trip["eaten_as_leftovers"]) > 0.0, "{trip}");

        // 4. The cancel drops a purchase and was rolled back; each need lists
        // what the meal reserves and who else could use it.
        let cancel = &q[3];
        let meal = cancel["params"]["meal"].as_str().unwrap();
        assert!(!cancel["list"]["dropped"].as_array().unwrap().is_empty());
        assert!(cancel["list"]["before"].is_object() && cancel["list"]["after"].is_object());
        assert!(
            cancel["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["meal"] == meal && r["holds"].is_array())
        );
        let status = store
            .scalar(
                "MATCH (m:Meal {id: $id}) RETURN m.status",
                json!({"id": meal}),
            )
            .unwrap();
        assert_eq!(status, "planned", "the cancel was rolled back");

        // 5. One row per lot of the suggestion; the lot due first starts the path, with no score.
        let why = &q[4];
        assert_eq!(
            why["rows"].as_array().unwrap().len(),
            why["params"]["lots"].as_array().unwrap().len()
        );
        assert_eq!(
            why["rows"][0]["path"].as_array().unwrap().len(),
            1,
            "the lot due first starts the path"
        );
        assert_eq!(why["rows"][0]["scores"], json!([]));
        let walked = why["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| !r["path"].is_null());
        for r in walked {
            assert_eq!(
                r["scores"].as_array().unwrap().len() + 1,
                r["path"].as_array().unwrap().len(),
                "a score per link: {r}"
            );
            assert_eq!(
                r["hops"],
                json!(r["scores"].as_array().unwrap().len()),
                "{r}"
            );
        }
        // The meal shown is the first of suggest's top 5 with a walk of 2+ links.
        let deep = why["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["hops"].as_i64().is_some_and(|h| h >= 2));
        assert_eq!(
            why["chosen"],
            format!("first of the top {SUGGESTIONS} with a path of 2+ hops"),
            "{why}"
        );
        assert!(
            deep && why["rank"].as_i64().unwrap() <= SUGGESTIONS,
            "{why}"
        );

        // 6. Candidates for one held need, best paired first, none the meal holds.
        let sub = &q[5];
        let sub_rows = sub["rows"].as_array().unwrap();
        assert!(
            sub_rows[0]["lot"].is_string(),
            "a need some stock could replace: {sub}"
        );
        let held: Vec<&Json> = sub_rows[0]["replaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["lot"])
            .collect();
        assert!(
            sub_rows
                .iter()
                .all(|r| !held.contains(&&r["lot"])
                    && num(&r["free_servings"]) >= num(&r["servings"])),
            "{sub}"
        );
        assert!(
            sub_rows
                .windows(2)
                .all(|w| num(&w[0]["score"]) >= num(&w[1]["score"])),
            "{sub}"
        );

        // The comparison: five seeds in three arms, and the kept seed's working.
        let seeds = cmp["seeds"].as_array().unwrap();
        assert_eq!(
            seeds
                .iter()
                .map(|s| s["seed"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            SEEDS
        );
        let arms: Vec<&str> = ARMS.iter().map(|(n, _)| *n).collect();
        for s in seeds {
            for arm in &arms {
                let r = &s["arms"][*arm];
                for key in MEASURES {
                    assert!(r[*key].is_number(), "{arm} {key}: {s}");
                }
                // Every dollar bought is eaten, binned or still in stock at the end (rounded to cents).
                let ends = num(&r["cooked"])
                    + num(&r["binned"])
                    + num(&r["end_stock"])
                    + num(&r["past_due_not_binned"]);
                assert!(
                    (num(&r["groceries"]) - ends).abs() < 0.011,
                    "seed {} {arm}: {r}",
                    s["seed"]
                );
                let split = num(&r["end_stock_split"]["due_within_7_days"])
                    + num(&r["end_stock_split"]["later"]);
                assert!((split - num(&r["end_stock"])).abs() < 0.011, "{r}");
            }
        }
        for arm in &arms[1..] {
            let signs = &cmp["binned_vs_first_arm"][*arm];
            let counted = ["binned_less", "binned_more", "same"]
                .iter()
                .map(|k| signs[*k].as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(counted, 5);
        }
        for arm in &arms {
            let sum = &cmp["sums"][*arm];
            let binned: f64 = seeds.iter().map(|s| num(&s["arms"][*arm]["binned"])).sum();
            assert!((num(&sum["binned"]) - binned).abs() < 0.05, "{arm}");
            let by_mode: f64 = cmp["binned_by_mode"][*arm]
                .as_object()
                .unwrap()
                .values()
                .map(num)
                .sum();
            assert!(
                (by_mode - binned).abs() < 0.05,
                "{arm}: {by_mode} by mode, {binned} in all"
            );
            let foods = cmp["top_binned_foods"][*arm].as_array().unwrap();
            assert!(
                foods.len() <= TOP_FOODS
                    && foods
                        .windows(2)
                        .all(|w| num(&w[0]["binned"]) >= num(&w[1]["binned"])),
                "{arm}"
            );
        }
        let run = &demo["run"];
        assert_eq!(
            seeds[0]["arms"]["two"]["binned"], run["totals"]["binned"],
            "SEED is the committed run"
        );
        for arm in &arms {
            let w = &cmp["working"]["arms"][*arm];
            let totals = &seeds[0]["arms"][*arm];
            assert_eq!(w["by_week"].as_array().unwrap().len(), 8);
            assert_eq!(w["groceries"]["first_stocking_trip"]["date"], START);
            let groceries = num(&w["groceries"]["first_stocking_trip"]["total"])
                + num(&w["groceries"]["the_rest"]);
            assert!((groceries - num(&totals["groceries"])).abs() < 0.01);
            let items = w["binned_items"].as_array().unwrap();
            let binned: f64 = items.iter().map(|i| num(&i["dollars"])).sum();
            assert!(
                (binned - num(&totals["binned"])).abs() < 0.05,
                "{arm}: {binned}"
            );
            assert!(
                items.iter().all(|i| i["lot"].is_string()
                    && i["name"].is_string()
                    && i["date"].is_string())
            );
            // Every planned dish not eaten as planned says why.
            let reasons = w["fallbacks"].as_array().unwrap();
            let counted: i64 = totals["fallbacks"]
                .as_object()
                .unwrap()
                .values()
                .map(|n| n.as_i64().unwrap())
                .sum();
            assert_eq!(reasons.len() as i64, counted, "{arm}");
            assert!(reasons.iter().all(|r| r["meal"].is_string()
                && r["dish"].is_string()
                && r["uncovered"].is_array()));
        }
        let fell_back: i64 = run["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                ["from_suggest", "out_instead", "busy", "skipped"]
                    .iter()
                    .map(|k| w["eaten"][k].as_i64().unwrap_or(0))
                    .sum::<i64>()
            })
            .sum();
        assert_eq!(
            cmp["working"]["arms"]["two"]["fallbacks"]
                .as_array()
                .unwrap()
                .len() as i64,
            fell_back
        );

        // The person's rules write their links: in the stored run one link per
        // swap and per dislike, one BORED_OF per ingredient, each at least
        // once, so the store holds every link type; over every run each rule
        // fires.
        let links = |store: &mut Store, t: &str| {
            store
                .scalar(&format!("MATCH ()-[r:{t}]->() RETURN count(r)"), Json::Null)
                .unwrap()
        };
        assert!(
            run["totals"]["swaps"].as_i64().unwrap() > 0
                && run["totals"]["dislikes"].as_i64().unwrap() > 0,
            "{}",
            run["totals"]
        );
        assert_eq!(links(&mut store, "SWAP"), run["totals"]["swaps"]);
        assert_eq!(links(&mut store, "DISLIKES"), run["totals"]["dislikes"]);
        let bored: BTreeSet<&str> = run["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|w| w["learned"].as_array().unwrap())
            .filter(|l| l["rule"] == "bored")
            .map(|l| l["ingredient"].as_str().unwrap())
            .collect();
        assert!(!bored.is_empty(), "the kept seed is bored of something");
        assert_eq!(links(&mut store, "BORED_OF"), json!(bored.len()));
        for rule in ["swaps", "dislikes", "bored"] {
            assert!(
                arms.iter()
                    .map(|a| cmp["sums"][*a][rule].as_i64().unwrap())
                    .sum::<i64>()
                    > 0,
                "{rule} never fired"
            );
        }

        // Trip summaries keep where each line goes, what was left unmet, and a
        // weekend trip's overlap and fun-only lines.
        let trips: Vec<&Json> = run["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|w| w["trips"].as_array().unwrap())
            .collect();
        assert!(trips.iter().all(|t| {
            t["unmet"].is_array()
                && t["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|l| l["keep_in"].is_string())
        }));
        assert!(trips.iter().any(|t| t["kind"] == "weekend"));
        assert!(
            trips
                .iter()
                .filter(|t| t["kind"] == "weekend")
                .all(|t| t["overlap"].is_array() && t["fun_only"].is_array())
        );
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
            ("chicken thighs", "2026-12-07"), // lot-1: never eaten, some binned
            ("bok choy", "2026-12-07"),       // lot-2: expired, not binned
            ("lettuce", "2026-12-12"),        // lot-3: not eaten yet
            ("spaghetti", "2026-12-07"),      // lot-4: eaten, the rest in a leftover in stock
            ("cucumbers", "2026-12-07"),      // lot-5: eaten, part binned
            ("bok choy", "2026-12-07"),       // lot-6: eaten, rest expired
            ("marinara", "2026-12-07"),       // lot-7: binned as a leftover
            ("chicken thighs", "2026-12-12"), // lot-8: eaten through two leftovers
            ("lettuce", "2026-12-15"),        // lot-9: after today
        ]);
        let sauce = Leftover {
            name: "sauce",
            servings: 2.0,
            made_from: Some(ids(&["lot-7"])),
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-5"]),
            "2026-12-08",
            None,
            None,
            Some(&sauce),
        )
        .unwrap(); // lot-10
        ate(&mut store, &ids(&["lot-6"]), "2026-12-08", None, None, None).unwrap();
        crate::kitchen::bin(&mut store, "lot-5", None, "2026-12-09").unwrap();
        crate::kitchen::bin(&mut store, "lot-1", None, "2026-12-10").unwrap();
        let pasta = Leftover {
            name: "pasta",
            servings: 3.0,
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-4"]),
            "2026-12-12",
            None,
            None,
            Some(&pasta),
        )
        .unwrap(); // lot-11
        let chicken = Leftover {
            name: "chicken",
            servings: 2.0,
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-8"]),
            "2026-12-12",
            None,
            None,
            Some(&chicken),
        )
        .unwrap(); // lot-12
        crate::kitchen::bin(&mut store, "lot-10", None, "2026-12-13").unwrap();
        let again = Leftover {
            name: "chicken again",
            servings: 1.0,
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-12"]),
            "2026-12-13",
            None,
            None,
            Some(&again),
        )
        .unwrap(); // lot-13
        ate(
            &mut store,
            &ids(&["lot-13"]),
            "2026-12-14",
            None,
            None,
            None,
        )
        .unwrap();

        let found = rows(&mut store, &GROCERY_LOOP, json!({"today": "2026-12-14"}));
        let fate = |lot: &str| {
            found
                .iter()
                .find(|r| r["lot"] == lot)
                .map(|r| r["fate"].as_str().unwrap().to_string())
        };
        assert_eq!(fate("lot-1").as_deref(), Some("never eaten, some binned"));
        assert_eq!(fate("lot-2").as_deref(), Some("expired, not binned"));
        assert_eq!(fate("lot-3").as_deref(), Some("not eaten yet"));
        assert_eq!(fate("lot-4").as_deref(), Some("eaten, some still in stock"));
        assert_eq!(fate("lot-5").as_deref(), Some("eaten, part binned"));
        assert_eq!(
            fate("lot-6").as_deref(),
            Some("eaten, rest expired, not binned")
        );
        assert_eq!(fate("lot-7").as_deref(), Some("binned as a leftover"));
        assert_eq!(fate("lot-8").as_deref(), Some("eaten"));
        assert_eq!(fate("lot-9"), None, "bought after today");
        let spaghetti = found.iter().find(|r| r["lot"] == "lot-4").unwrap();
        assert_eq!(spaghetti["left"], json!(0.0));
        assert_eq!(
            spaghetti["in_stock"][0]["name"], "pasta",
            "the leftover holding it is named"
        );
        let chicken = found.iter().find(|r| r["lot"] == "lot-8").unwrap();
        let vias: Vec<&Json> = chicken["fed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| &f["via"])
            .collect();
        assert_eq!(
            vias,
            [
                &json!([]),
                &json!(["chicken"]),
                &json!(["chicken", "chicken again"])
            ]
        );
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
        let veg = veg
            .as_str()
            .expect("chicken thighs pair with a vegetable that keeps a week")
            .to_string();
        for (ingredient, date) in [
            (veg.as_str(), "2026-12-07"),
            ("chicken thighs", "2026-12-11"),
            ("bell peppers", "2026-12-13"),
        ] {
            crate::kitchen::add(
                &mut store,
                NewLot {
                    ingredient,
                    date: Some(date),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // lot-1 the vegetable, due 12-14; lot-2 chicken; lot-3 bought after today. lot-4: a leftover of 2.
        let roast = Leftover {
            name: "roast chicken",
            servings: 2.0,
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-2"]),
            "2026-12-12",
            None,
            None,
            Some(&roast),
        )
        .unwrap();
        let w = profile::weights(&mut store).unwrap();
        let ask = |store: &mut Store, today: &str, w: &profile::Weights| {
            rows(store, &USE_IT_UP, use_it_up_params(today, w))
        };

        let found = ask(&mut store, "2026-12-12", &w);
        let row = found
            .iter()
            .find(|r| r["lot"] == "lot-1")
            .expect("the vegetable is due");
        let roast_row = row["with_stock"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["lot"] == "lot-4")
            .expect("the leftover goes with it");
        assert_eq!(
            roast_row["name"], "roast chicken",
            "a leftover is named as itself"
        );
        assert_eq!(
            roast_row["via"],
            json!([veg, "chicken thighs"]),
            "it pairs through what it was made from"
        );
        assert!(
            !format!("{found:?}").contains("lot-3"),
            "bought after today"
        );
        // Due itself two days later, the leftover pairs as what it was made from.
        let later = ask(&mut store, "2026-12-14", &w);
        let left = later
            .iter()
            .find(|r| r["lot"] == "lot-4")
            .expect("the leftover is due");
        assert_eq!(
            (left["use_up"].clone(), left["pairs_as"].clone()),
            (json!("roast chicken"), json!(["chicken thighs"]))
        );

        // A household of three: the leftover's 2 servings are not enough.
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        let w3 = profile::weights(&mut store).unwrap();
        let found = ask(&mut store, "2026-12-12", &w3);
        let row = found.iter().find(|r| r["lot"] == "lot-1").unwrap();
        assert!(
            row["with_stock"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["lot"] != "lot-4" && num(&s["servings_left"]) >= 3.0)
        );

        // Vegetarian and 5 minutes: no meat in stock or to buy, nothing slow to buy.
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(1),
                diet: Some("vegetarian"),
                ..Default::default()
            },
        )
        .unwrap();
        let mut veg_w = profile::weights(&mut store).unwrap();
        veg_w.max_minutes = 5;
        let found = ask(&mut store, "2026-12-12", &veg_w);
        for r in &found {
            assert!(
                r["with_stock"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|s| s["lot"] != "lot-4"),
                "{r:?}"
            );
            if let Some(b) = r["buy"]["ingredient"].as_str() {
                let facts = store.rows("MATCH (i:Ingredient {name: $n}) RETURN i.animal AS animal, i.minutes AS minutes", json!({"n": b})).unwrap();
                assert!(
                    !["meat", "fish"].contains(&facts[0]["animal"].as_str().unwrap()),
                    "{b}"
                );
                assert!(facts[0]["minutes"].as_i64().unwrap() <= 5, "{b}");
            }
        }

        // A disliked lot is not offered, nor a leftover made from something disliked.
        crate::learning::dislike(&mut store, &veg).unwrap();
        crate::learning::dislike(&mut store, "chicken thighs").unwrap();
        assert!(
            ask(&mut store, "2026-12-12", &w)
                .iter()
                .all(|r| r["lot"] != "lot-1")
        );
        assert!(
            ask(&mut store, "2026-12-14", &w)
                .iter()
                .all(|r| r["lot"] != "lot-4")
        );
    }

    #[test]
    fn cancel_a_meal_counts_every_planned_meal_that_could_use_a_lot() {
        let mut store = crate::testing::kitchen_with(&[
            ("lettuce", "2026-12-07"),          // lot-1, due 12-14
            ("marinara", "2026-12-07"),         // lot-2
            ("spaghetti", "2026-12-07"),        // lot-3
            ("canned chickpeas", "2026-12-07"), // lot-4
            ("flour tortillas", "2026-12-07"),  // lot-5
            ("salsa", "2026-12-07"),            // lot-6
        ]);
        let plan = |store: &mut Store, dish: &str, date: &str| {
            plan::add(store, dish, date, None).unwrap()["meal"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let pasta = plan(&mut store, "pasta marinara", "2026-12-08");
        let tacos = plan(&mut store, "tacos", "2026-12-09");
        let salad = plan(&mut store, "big salad", "2026-12-10");
        let late = plan(&mut store, "tacos", "2026-12-20");
        shop::reserve(&mut store, "2026-12-07").unwrap();

        let lettuce = |store: &mut Store| -> Json {
            let found = rows(
                store,
                &CANCEL_A_MEAL,
                json!({"meal": pasta, "servings": 1.0, "excluded": []}),
            );
            let need = found.iter().find(|r| r["need"] == "any vegetable").unwrap();
            assert_eq!(need["holds"][0]["lot"], "lot-1");
            need["holds"][0].clone()
        };
        let held = lettuce(&mut store);
        let others: Vec<(&str, &str, bool)> = held["other_planned_meals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                (
                    o["meal"].as_str().unwrap(),
                    o["need"].as_str().unwrap(),
                    o["reserves"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            others,
            [
                (tacos.as_str(), "any vegetable", true),
                (salad.as_str(), "lettuce", true)
            ],
            "not {late}, after the use-by"
        );
        assert!(
            held["other_planned_meals"]
                .as_array()
                .unwrap()
                .iter()
                .all(|o| o["short"] == json!(0.0)),
            "{held}"
        );
        assert_eq!(
            held["use_sooner"], true,
            "both already hold all they need: none takes the freed servings"
        );

        // Two more meals wanting a vegetable by 12-14: the lettuce's 4
        // servings cannot cover all five, so one is short and would take it.
        let more = [
            plan(&mut store, "tacos", "2026-12-11"),
            plan(&mut store, "tacos", "2026-12-12"),
        ];
        shop::reserve(&mut store, "2026-12-07").unwrap();
        let held = lettuce(&mut store);
        assert!(
            held["other_planned_meals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| num(&o["short"]) > 0.0),
            "{held}"
        );
        assert_eq!(held["use_sooner"], false);

        for m in [&tacos, &salad, &more[0], &more[1]] {
            plan::cancel(&mut store, m).unwrap();
        }
        shop::reserve(&mut store, "2026-12-07").unwrap();
        let held = lettuce(&mut store);
        assert_eq!(held["other_planned_meals"], json!([]));
        assert_eq!(
            held["use_sooner"], true,
            "no other meal can use the lettuce by 12-14"
        );
    }

    #[test]
    fn cancel_a_meal_offers_a_lot_only_to_a_dish_with_the_minutes_for_it() {
        let mut store = crate::testing::kitchen_with(&[
            ("spaghetti", "2026-12-07"), // lot-1: 12 minutes
            ("marinara", "2026-12-07"),  // lot-2
        ]);
        let pasta = plan::add(&mut store, "pasta marinara", "2026-12-08", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        plan::add(&mut store, "big salad", "2026-12-09", None).unwrap(); // 10 minutes, any carb
        shop::reserve(&mut store, "2026-12-07").unwrap();
        let found = rows(
            &mut store,
            &CANCEL_A_MEAL,
            json!({"meal": pasta, "servings": 1.0, "excluded": []}),
        );
        let need = found.iter().find(|r| r["need"] == "spaghetti").unwrap();
        assert_eq!(need["holds"][0]["lot"], "lot-1");
        assert_eq!(
            need["holds"][0]["other_planned_meals"],
            json!([]),
            "a 10-minute salad cannot take 12-minute spaghetti: {need:?}"
        );
    }

    #[test]
    fn one_purchase_puts_the_purchase_before_the_meals_of_its_day() {
        use crate::meals::ate;
        let mut store = crate::testing::kitchen_with(&[("black beans", "2026-12-07")]);
        ate(
            &mut store,
            &ids(&["lot-1"]),
            "2026-12-07",
            Some("breakfast"),
            None,
            None,
        )
        .unwrap();
        ate(
            &mut store,
            &ids(&["lot-1"]),
            "2026-12-07",
            Some("dinner"),
            None,
            None,
        )
        .unwrap();
        let found = rows(&mut store, &ONE_PURCHASE, json!({"lot": "lot-1"}));
        let steps: Vec<(&str, &str)> = found[0]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .take(3)
            .map(|s| (s["kind"].as_str().unwrap(), s["date"].as_str().unwrap()))
            .collect();
        assert_eq!(
            steps,
            [
                ("bought", "2026-12-07"),
                ("eaten", "2026-12-07"),
                ("eaten", "2026-12-07")
            ]
        );
    }

    /// A kitchen with pork bones and kombu (twice: one lot per pack) made
    /// into a sauce leftover, `lot-5`, and eggs, `lot-4`. Kombu pairs with
    /// eggs; pork bones, the ingredient the leftover provides, do not.
    fn broth_and_eggs() -> Store {
        use crate::meals::{Leftover, ate};
        let mut store = crate::testing::kitchen_with(&[
            ("pork bones", "2026-12-07"), // lot-1
            ("kombu", "2026-12-07"),      // lot-2
            ("kombu", "2026-12-07"),      // lot-3
            ("eggs", "2026-12-07"),       // lot-4
        ]);
        let pair = |store: &mut Store, a: &str, b: &str| {
            store
                .scalar("RETURN EXISTS { MATCH (:Ingredient {name: $a})-[:PAIRS_WITH]-(:Ingredient {name: $b}) }", json!({"a": a, "b": b}))
                .unwrap()
        };
        assert_eq!(pair(&mut store, "kombu", "eggs"), json!(true));
        assert_eq!(pair(&mut store, "pork bones", "eggs"), json!(false));
        let broth = Leftover {
            name: "broth",
            servings: 3.0,
            slot: Some("sauce"),
            made_from: Some(ids(&["lot-1", "lot-2", "lot-3"])),
            ..Default::default()
        };
        ate(
            &mut store,
            &ids(&["lot-1", "lot-2", "lot-3"]),
            "2026-12-07",
            None,
            None,
            Some(&broth),
        )
        .unwrap(); // lot-5
        let provides = store
            .scalar(
                "MATCH (:Lot {id: 'lot-5'})-[:PROVIDES]->(i:Ingredient) RETURN i.name",
                Json::Null,
            )
            .unwrap();
        assert_eq!(provides, "pork bones");
        store
    }

    #[test]
    fn why_this_suggestion_walks_from_what_a_leftover_was_made_from() {
        let mut store = broth_and_eggs();
        let found = rows(
            &mut store,
            &WHY_THIS_SUGGESTION,
            json!({"lots": ["lot-4", "lot-5"]}),
        );
        assert_eq!(found[0]["lot"], "lot-5", "the leftover is due first");
        let mut made_from: Vec<&str> = found[0]["made_from"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap())
            .collect();
        made_from.sort();
        assert_eq!(
            made_from,
            ["kombu", "pork bones"],
            "each once, though two kombu lots went in"
        );
        assert_eq!(found[1]["lot"], "lot-4");
        assert_eq!(found[1]["path"], json!(["kombu", "eggs"]), "{:?}", found[1]);
        assert_eq!(found[1]["hops"], json!(1));
    }

    #[test]
    fn substitute_pairs_a_leftover_through_what_it_was_made_from() {
        let mut store = broth_and_eggs();
        let meal = plan::add(&mut store, "big salad", "2026-12-08", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        store
            .run(
                "MATCH (m:Meal {id: $m}), (l:Lot {id: 'lot-4'}) CREATE (m)-[:PLANS_TO_USE {need: 'any protein', slot: 'protein', servings: 1.0}]->(l)",
                json!({"m": meal}),
            )
            .unwrap();
        let params = json!({"meal": meal, "ingredient": "any sauce", "servings": 1.0, "excluded": [], "store": "Kroger"});
        let found = rows(&mut store, &SUBSTITUTE, params);
        let broth = found
            .iter()
            .find(|r| r["lot"] == "lot-5")
            .expect("the broth can take the sauce's place");
        assert!(
            broth["links"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["path"] == json!(["broth", "kombu", "eggs"])),
            "{broth:?}"
        );
        assert!(num(&broth["score"]) > 0.0);
    }

    #[test]
    fn substitute_buys_an_ingredient_whose_only_lot_another_meal_holds() {
        let mut store = crate::testing::kitchen_with(&[("lettuce", "2026-12-07")]);
        let plan = |store: &mut Store, date: &str| {
            plan::add(store, "big salad", date, None).unwrap()["meal"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let salad = plan(&mut store, "2026-12-08");
        let params = json!({"meal": salad, "ingredient": "any sauce", "servings": 1.0, "excluded": [], "store": "Kroger"});
        let found = rows(&mut store, &SUBSTITUTE, params.clone());
        assert!(found[0]["lot"].is_null());
        let best = found[0]["buy"]["ingredient"]
            .as_str()
            .expect("a sauce to buy")
            .to_string();

        // One lot of it, all held by another meal: it is still the one to buy.
        crate::kitchen::add(
            &mut store,
            NewLot {
                ingredient: &best,
                date: Some("2026-12-07"),
                ..Default::default()
            },
        )
        .unwrap();
        let other = plan(&mut store, "2026-12-09");
        store
            .run(
                "MATCH (m:Meal {id: $m}), (l:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient {name: $b})
                 CREATE (m)-[:PLANS_TO_USE {need: 'any sauce', slot: 'sauce', servings: l.servings_left}]->(l)",
                json!({"m": other, "b": best}),
            )
            .unwrap();
        let found = rows(&mut store, &SUBSTITUTE, params);
        assert!(found[0]["lot"].is_null(), "{found:?}");
        assert_eq!(found[0]["buy"]["ingredient"], best.as_str(), "{found:?}");
    }

    #[test]
    fn use_it_up_lists_no_stock_slower_than_max_and_no_due_lot_off_the_diet() {
        let mut store = crate::testing::kitchen_with(&[
            ("baby spinach", "2026-12-07"), // lot-1, due 12-12; pairs with bread flour
            ("bread flour", "2026-12-07"),  // lot-2, 60 minutes
            ("chicken thighs", "2026-12-10"), // lot-3, due 12-12
        ]);
        let w = profile::weights(&mut store).unwrap();
        let slow = store
            .scalar(
                "MATCH (i:Ingredient {name: 'bread flour'}) RETURN i.minutes",
                Json::Null,
            )
            .unwrap()
            .as_i64()
            .unwrap();
        assert!(slow > w.max_minutes, "{slow}");
        let stock = |found: &[Row], lot: &str| -> Vec<String> {
            let row = found
                .iter()
                .find(|r| r["lot"] == lot)
                .unwrap_or_else(|| panic!("{lot} is due: {found:?}"));
            row["with_stock"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["name"].as_str().unwrap().to_string())
                .collect()
        };
        let found = rows(&mut store, &USE_IT_UP, use_it_up_params("2026-12-11", &w));
        assert!(
            !stock(&found, "lot-1").contains(&"bread flour".to_string()),
            "{found:?}"
        );
        // With time enough it is listed.
        let mut slow_ok = w.clone();
        slow_ok.max_minutes = slow;
        let found = rows(
            &mut store,
            &USE_IT_UP,
            use_it_up_params("2026-12-11", &slow_ok),
        );
        assert!(
            stock(&found, "lot-1").contains(&"bread flour".to_string()),
            "{found:?}"
        );
        // A vegetarian is not offered the due chicken to use up.
        assert!(found.iter().any(|r| r["lot"] == "lot-3"));
        let mut veg = w.clone();
        veg.excluded = vec!["meat".into(), "fish".into()];
        let found = rows(&mut store, &USE_IT_UP, use_it_up_params("2026-12-11", &veg));
        assert!(found.iter().all(|r| r["lot"] != "lot-3"), "{found:?}");
    }
}
