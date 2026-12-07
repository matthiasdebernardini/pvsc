//! Planned meals and weeks. A planned meal is a dish on a date at a time:
//! `(Meal {status: 'planned'})-[:OF_DISH]->(Dish)`, or a planned meal out
//! (`out: true`, no dish). Eating it (`meals::ate_planned`) turns it to
//! `eaten` or `out`; cancelling turns it to `cancelled`, so the plan keeps its
//! history.
//!
//! Every meal belongs to its week: `(Week {start, mode})-[:HAS]->(Meal)`,
//! weeks starting on Monday. `week` fills a week's empty meal times from the
//! profile (meals a day, busy days, diet, dislikes) and the week's mode. The
//! default mode follows the video: about one meal out, about 80% of the home
//! meals low effort and the rest high effort, the high-effort ones on the
//! weekend.

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::meals::MEAL_TIMES;
use crate::profile::{self, DAYS, PERSON};
use crate::store::{Row, Store};

/// Week modes, each with what it means for the plan.
pub const WEEK_MODES: &[(&str, &str)] = &[
    ("home", "the video's split: one meal out, about 80% of home meals low effort, the rest high effort"),
    ("economical", "no meals out; about 80% of home meals low effort, the rest high effort"),
    ("premium", "the video's split, shopping at the premium store"),
    ("out", "every meal eaten out"),
];

/// The mode of a week nobody set.
pub const DEFAULT_MODE: &str = "home";

/// The share of home meals that are low effort, rounded up.
pub const LOW_SHARE: f64 = 0.8;

/// The meal times of a day with this many meals.
pub fn times(meals_per_day: i64) -> &'static [&'static str] {
    match meals_per_day {
        1 => &MEAL_TIMES[2..],
        2 => &MEAL_TIMES[1..],
        _ => MEAL_TIMES,
    }
}

fn check_mode(mode: &str) -> Result<&'static str> {
    WEEK_MODES.iter().map(|(m, _)| *m).find(|m| *m == mode).ok_or_else(|| {
        Error::invalid(
            format!("unknown week mode {mode:?}"),
            format!("Use one of {}.", WEEK_MODES.iter().map(|(m, _)| *m).collect::<Vec<_>>().join(", ")),
        )
    })
}

fn mode_means(mode: &str) -> &'static str {
    WEEK_MODES.iter().find(|(m, _)| *m == mode).map(|(_, why)| *why).unwrap_or_default()
}

/// Put a meal in the week of its date (made, in the default mode, if
/// missing), out of any other week.
pub fn link_week(store: &mut Store, meal: &str) -> Result<()> {
    store.run(
        "MATCH (m:Meal {id: $id})
         OPTIONAL MATCH (:Week)-[old:HAS]->(m)
         DELETE old
         WITH DISTINCT m
         MERGE (w:Week {start: date.truncate('week', m.date)})
         ON CREATE SET w.mode = $mode
         MERGE (w)-[:HAS]->(m)",
        json!({"id": meal, "mode": DEFAULT_MODE}),
    )
}

/// The columns a meal answers in the plan. Binds `m`.
const MEAL_VIEW: &str = "
    OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
    OPTIONAL MATCH (w:Week)-[:HAS]->(m)
    RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, m.status AS status,
           coalesce(m.out, false) AS out, d.name AS dish, m.effort AS effort, d.minutes AS minutes,
           toString(w.start) AS week";

/// Meal times in day order, for `ORDER BY` over a `time` column.
pub const TIME_ORDER: &str ="CASE time WHEN 'breakfast' THEN 0 WHEN 'lunch' THEN 1 ELSE 2 END";

fn meal_by_id(store: &mut Store, id: &str) -> Result<Row> {
    let rows = store.rows(&format!("MATCH (m:Meal {{id: $id}}) {MEAL_VIEW}"), json!({"id": id}))?;
    rows.into_iter().next().ok_or_else(|| Error::not_found("plan", id))
}

/// The id and sequence number for the next meal.
pub fn next_meal(store: &mut Store) -> Result<(String, i64)> {
    let seq = store.scalar("MATCH (m:Meal) RETURN coalesce(max(m.seq), 0)", Json::Null)?.as_i64().unwrap_or(0) + 1;
    Ok((format!("meal-{seq}"), seq))
}

/// The meal at this date and time that is not cancelled, if any.
fn taken(store: &mut Store, date: &str, time: &str) -> Result<Option<String>> {
    let id = store.scalar(
        "MATCH (m:Meal) WHERE m.date = date($date) AND m.time = $time AND m.status <> 'cancelled' RETURN m.id",
        json!({"date": date, "time": time}),
    )?;
    Ok(id.as_str().map(str::to_string))
}

/// Plan a dish on a date at a time (dinner when absent).
pub fn add(store: &mut Store, dish: &str, date: &str, time: Option<&str>) -> Result<Row> {
    let time = time.unwrap_or("dinner");
    crate::meals::check_time(time)?;
    crate::dishes::get(store, dish)?;
    if let Some(other) = taken(store, date, time)? {
        return Err(Error::invalid(
            format!("{time} on {date} already has {other}"),
            format!("Pick another --date or --time, or cancel it first with `pvsc plan cancel {other}`."),
        ));
    }
    let (id, seq) = next_meal(store)?;
    store.run(
        "MATCH (d:Dish {name: $dish})
         CREATE (m:Meal {id: $id, seq: $seq, date: date($date), time: $time, status: 'planned', out: false,
                         effort: d.effort, minutes: d.minutes})-[:OF_DISH]->(d)",
        json!({"dish": dish, "id": id, "seq": seq, "date": date, "time": time}),
    )?;
    link_week(store, &id)?;
    let mut meal = meal_by_id(store, &id)?;
    // The dish is planned all the same; its needs the diet leaves out are
    // named, since the lists never buy them.
    let w = profile::weights(store)?;
    let off = store.rows(
        "MATCH (:Dish {name: $dish})-[:NEEDS]->(i:Ingredient) WHERE i.animal IN $excluded RETURN i.name AS name ORDER BY name",
        json!({"dish": dish, "excluded": w.excluded}),
    )?;
    let diet = profile::get(store)?.0.diet;
    let warnings: Vec<String> = off
        .iter()
        .map(|r| format!("{dish} needs {}, which a {diet} diet leaves out: the lists will not buy it", r["name"].as_str().unwrap_or_default()))
        .collect();
    meal.insert("warnings".into(), json!(warnings));
    Ok(meal)
}

/// A meal that is still planned, or why not.
pub fn planned(store: &mut Store, id: &str) -> Result<Row> {
    let meal = meal_by_id(store, id)?;
    if meal["status"] != "planned" {
        return Err(Error::invalid(
            format!("{id} is {}, not planned", meal["status"].as_str().unwrap_or("unknown")),
            "Pick a planned meal from `pvsc plan`.",
        ));
    }
    Ok(meal)
}

/// Cancel a planned meal: it stays in the graph as `cancelled`.
pub fn cancel(store: &mut Store, id: &str) -> Result<Row> {
    planned(store, id)?;
    store.run("MATCH (m:Meal {id: $id}) SET m.status = 'cancelled'", json!({"id": id}))?;
    meal_by_id(store, id)
}

/// The planned meals from `from` to `to` (both optional and inclusive), in
/// date and time order. Each planned dish also answers the lots reserved for
/// it (`reserved`, see `shop::reserve`) and the needs they leave short for
/// the household (`uncovered`).
pub fn list(store: &mut Store, from: Option<&str>, to: Option<&str>) -> Result<Vec<Row>> {
    let mut rows = store.rows(
        &format!(
            "MATCH (m:Meal {{status: 'planned'}})
             WHERE ($from IS NULL OR m.date >= date($from)) AND ($to IS NULL OR m.date <= date($to))
             {MEAL_VIEW}
             ORDER BY date, {TIME_ORDER}, meal"
        ),
        json!({"from": from, "to": to}),
    )?;
    let held = crate::shop::held(store, from, to)?;
    for row in &mut rows {
        if row["dish"].is_string() {
            let (reserved, uncovered) = held.get(row["meal"].as_str().unwrap_or_default()).cloned().unwrap_or_default();
            row.insert("reserved".into(), json!(reserved));
            row.insert("uncovered".into(), json!(uncovered));
        }
    }
    Ok(rows)
}

/// Every meal of the week starting `start` that is not cancelled, in order.
fn week_meals(store: &mut Store, start: &str) -> Result<Vec<Row>> {
    store.rows(
        &format!(
            "MATCH (:Week {{start: date($start)}})-[:HAS]->(m:Meal) WHERE m.status <> 'cancelled'
             {MEAL_VIEW}
             ORDER BY date, {TIME_ORDER}, meal"
        ),
        json!({"start": start}),
    )
}

/// The dishes of one effort the profile allows (diet, dislikes, and for low
/// effort the profile's minutes), least planned first, then least recent.
pub fn dishes_for(store: &mut Store, effort: &str, max: i64, excluded: &[String]) -> Result<Vec<String>> {
    let rows = store.rows(
        "MATCH (d:Dish {effort: $effort}) WHERE ($effort = 'high' OR d.minutes <= $max)
           AND NOT EXISTS { MATCH (d)-[:NEEDS]->(i:Ingredient) WHERE i.animal IN $excluded }
           AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(:Ingredient)<-[:NEEDS]-(d) }
         OPTIONAL MATCH (m:Meal)-[:OF_DISH]->(d) WHERE m.status <> 'cancelled'
         WITH d, count(m) AS times, max(m.date) AS last
         RETURN d.name AS dish ORDER BY times, last, dish",
        json!({"effort": effort, "max": max, "excluded": excluded, "person": PERSON}),
    )?;
    Ok(rows.into_iter().filter_map(|r| r["dish"].as_str().map(str::to_string)).collect())
}

/// An empty meal time of the week.
#[derive(Debug, Clone)]
struct Free {
    day: usize,
    date: String,
    time: &'static str,
    busy: bool,
}

/// Fill the empty meal times of the week holding `date`, and set the week's
/// mode when `mode` is given (else it keeps its own, or the default). Meals
/// already there count toward the split; rerunning adds nothing.
pub fn week(store: &mut Store, date: &str, mode: Option<&str>) -> Result<Json> {
    let mode = mode.map(check_mode).transpose()?;
    let (profile, _) = profile::get(store)?;
    let w = profile.weights();
    let start = store
        .scalar(
            "MERGE (w:Week {start: date.truncate('week', date($date))})
             ON CREATE SET w.mode = $default
             SET w.mode = coalesce($mode, w.mode)
             RETURN toString(w.start)",
            json!({"date": date, "mode": mode, "default": DEFAULT_MODE}),
        )?
        .as_str()
        .unwrap_or_default()
        .to_string();
    let mode = store
        .scalar("MATCH (w:Week {start: date($start)}) RETURN w.mode", json!({"start": start}))?
        .as_str()
        .unwrap_or(DEFAULT_MODE)
        .to_string();
    let dates: Vec<String> = store
        .rows("UNWIND range(0, 6) AS n RETURN toString(date($start) + duration({days: n})) AS d", json!({"start": start}))?
        .into_iter()
        .filter_map(|r| r["d"].as_str().map(str::to_string))
        .collect();

    let times = times(profile.meals_per_day);
    let existing = week_meals(store, &start)?;
    let mut free = Vec::new();
    for (day, d) in dates.iter().enumerate() {
        for time in times {
            if !existing.iter().any(|m| m["date"] == json!(d) && m["time"] == *time) {
                free.push(Free { day, date: d.clone(), time, busy: profile.busy_days.iter().any(|b| b == DAYS[day]) });
            }
        }
    }

    // The split over every meal time of the week; meals already there count.
    let total = dates.len() * times.len();
    let out_target = match mode.as_str() {
        "out" => total,
        "economical" => 0,
        _ => 1,
    };
    let home = total - out_target;
    let low_target = (home as f64 * LOW_SHARE).ceil() as usize;
    let high_target = home - low_target;
    let is_out = |m: &Row| m["out"] == true || m["status"] == "out";
    let have_out = existing.iter().filter(|m| is_out(m)).count();
    let have_high = existing.iter().filter(|m| !is_out(m) && m["effort"] == "high").count();
    let rank = |t: &str| MEAL_TIMES.iter().position(|x| *x == t).unwrap_or(0);

    // Meals out: busy days first, then Friday, dinner before lunch.
    let mut order = free.clone();
    order.sort_by_key(|f| (!f.busy, DAYS[f.day] != "fri", std::cmp::Reverse(rank(f.time)), f.day));
    let outs: Vec<Free> = order.into_iter().take(out_target.saturating_sub(have_out)).collect();
    let taken_by = |list: &[Free], f: &Free| list.iter().any(|o| o.date == f.date && o.time == f.time);

    // High effort: days with time to cook, the weekend first, dinner before lunch.
    let high_dishes = dishes_for(store, "high", w.max_minutes, &w.excluded)?;
    let mut order: Vec<Free> = free.iter().filter(|f| !f.busy && !taken_by(&outs, f)).cloned().collect();
    order.sort_by_key(|f| (!matches!(DAYS[f.day], "sat" | "sun"), std::cmp::Reverse(rank(f.time)), f.day));
    let want_high = if high_dishes.is_empty() { 0 } else { high_target.saturating_sub(have_high) };
    let highs: Vec<Free> = order.into_iter().take(want_high).collect();

    let lows: Vec<Free> = free.iter().filter(|f| !taken_by(&outs, f) && !taken_by(&highs, f)).cloned().collect();
    let low_dishes = dishes_for(store, "low", w.max_minutes, &w.excluded)?;
    if !lows.is_empty() && low_dishes.is_empty() {
        return Err(Error::invalid(
            "no everyday dish fits the profile's diet, dislikes and minutes",
            "Raise --cook-minutes or change --diet with `pvsc profile set`, or add dishes to data/dishes.csv.",
        ));
    }

    let mut new: Vec<(Free, Option<String>)> = Vec::new();
    new.extend(outs.into_iter().map(|f| (f, None)));
    let mut by_date = |list: Vec<Free>, dishes: &[String]| {
        let mut list = list;
        list.sort_by_key(|f| (f.day, rank(f.time)));
        for (n, f) in list.into_iter().enumerate() {
            new.push((f, Some(dishes[n % dishes.len()].clone())));
        }
    };
    by_date(highs, &high_dishes);
    by_date(lows, &low_dishes);
    new.sort_by_key(|(f, _)| (f.day, rank(f.time)));

    let (_, mut seq) = next_meal(store)?;
    let mut rows = Vec::new();
    for (f, dish) in &new {
        rows.push(json!({"id": format!("meal-{seq}"), "seq": seq, "date": f.date, "time": f.time, "dish": dish}));
        seq += 1;
    }
    store.run(
        "MATCH (w:Week {start: date($start)})
         UNWIND $rows AS r
         OPTIONAL MATCH (d:Dish {name: r.dish})
         CREATE (m:Meal {id: r.id, seq: r.seq, date: date(r.date), time: r.time, status: 'planned',
                         out: r.dish IS NULL, effort: d.effort, minutes: d.minutes})
         CREATE (w)-[:HAS]->(m)",
        json!({"start": start, "rows": rows}),
    )?;
    store.run(
        "UNWIND $rows AS r
         MATCH (m:Meal {id: r.id}), (d:Dish {name: r.dish})
         CREATE (m)-[:OF_DISH]->(d)",
        json!({"rows": rows}),
    )?;

    let meals = week_meals(store, &start)?;
    let count = |f: &dyn Fn(&Row) -> bool| meals.iter().filter(|m| f(m)).count();
    let out = count(&|m| is_out(m));
    let high = count(&|m| !is_out(m) && m["effort"] == "high");
    Ok(json!({
        "week": start,
        "mode": mode,
        "mode_means": mode_means(&mode),
        "meals_per_day": profile.meals_per_day,
        "times": times,
        "busy_days": profile.busy_days,
        "target": {"meals": total, "out": out_target, "home": home, "low": low_target, "high": high_target, "low_share": LOW_SHARE},
        "planned": {"meals": meals.len(), "out": out, "home": meals.len() - out, "low": meals.len() - out - high, "high": high},
        "added": rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>(),
        "meals": meals,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meals;
    use crate::testing::kitchen_with;

    const MONDAY: &str = "2026-12-07";

    fn of(week: &Json, f: impl Fn(&Json) -> bool) -> Vec<&Json> {
        week["meals"].as_array().unwrap().iter().filter(|m| f(m)).collect()
    }

    #[test]
    fn add_list_and_cancel_a_planned_meal() {
        let mut store = kitchen_with(&[]);
        let meal = add(&mut store, "tacos", "2026-12-08", None).unwrap();
        assert_eq!(meal["status"], "planned");
        assert_eq!(meal["dish"], "tacos");
        assert_eq!(meal["time"], "dinner");
        assert_eq!(meal["effort"], "low");
        assert_eq!(meal["week"], MONDAY, "weeks start on Monday");
        let ramen = add(&mut store, "ramen from scratch", "2026-12-12", Some("lunch")).unwrap();
        assert_eq!(ramen["effort"], "high");
        assert_eq!(add(&mut store, "tacos", "2026-12-08", Some("dinner")).unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(add(&mut store, "lasagne", "2026-12-09", None).unwrap_err().code(), "DISH_NOT_FOUND");
        assert_eq!(add(&mut store, "tacos", "2026-12-09", Some("supper")).unwrap_err().code(), "INVALID_INPUT");

        let all = list(&mut store, None, None).unwrap();
        assert_eq!(all.iter().map(|m| m["dish"].clone()).collect::<Vec<_>>(), [json!("tacos"), json!("ramen from scratch")]);
        assert_eq!(list(&mut store, Some("2026-12-10"), None).unwrap().len(), 1);
        assert_eq!(list(&mut store, None, Some("2026-12-07")).unwrap().len(), 0);

        let cancelled = cancel(&mut store, meal["meal"].as_str().unwrap()).unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(list(&mut store, None, None).unwrap().len(), 1);
        assert_eq!(cancel(&mut store, meal["meal"].as_str().unwrap()).unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(cancel(&mut store, "meal-99").unwrap_err().code(), "PLAN_NOT_FOUND");
        // The time is free again, and the new meal gets a new id.
        let again = add(&mut store, "rice bowl", "2026-12-08", None).unwrap();
        assert_eq!(again["meal"], "meal-3");
    }

    #[test]
    fn a_dish_the_diet_breaks_is_planned_with_warnings() {
        let mut store = kitchen_with(&[]);
        profile::set(&mut store, &profile::Answers { diet: Some("vegan"), ..Default::default() }).unwrap();
        let meal = add(&mut store, "ramen from scratch", "2026-12-12", None).unwrap();
        assert_eq!(meal["status"], "planned");
        let warnings: Vec<&str> = meal["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("eggs") && warnings[1].contains("pork bones"), "{warnings:?}");
        assert_eq!(add(&mut store, "rice bowl", "2026-12-13", None).unwrap()["warnings"], json!([]));
    }

    #[test]
    fn a_default_week_follows_the_video_split() {
        // Two meals a day: 14 meals, one out, 13 at home: 11 low effort, 2 high.
        let mut store = kitchen_with(&[]);
        let week = week(&mut store, "2026-12-10", None).unwrap();
        assert_eq!(week["week"], MONDAY);
        assert_eq!(week["mode"], "home");
        assert_eq!(week["target"], json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2, "low_share": 0.8}));
        assert_eq!(week["planned"], json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2}));
        let out = of(&week, |m| m["out"] == true);
        assert_eq!((out[0]["date"].as_str(), out[0]["time"].as_str()), (Some("2026-12-11"), Some("dinner")), "Friday dinner out");
        let high = of(&week, |m| m["effort"] == "high");
        let dates: Vec<&str> = high.iter().map(|m| m["date"].as_str().unwrap()).collect();
        assert_eq!(dates, ["2026-12-12", "2026-12-13"], "high effort on the weekend");
        assert!(high.iter().all(|m| m["time"] == "dinner"));
        let low: Vec<&str> = of(&week, |m| m["effort"] == "low").iter().map(|m| m["dish"].as_str().unwrap()).collect();
        let distinct: std::collections::BTreeSet<&&str> = low.iter().collect();
        assert_eq!(distinct.len(), 11, "every everyday dish differs: {low:?}");
        assert_eq!(week["added"].as_array().unwrap().len(), 14);
        let has = store.scalar("MATCH (:Week {start: date($s)})-[:HAS]->(m:Meal) RETURN count(m)", json!({"s": MONDAY})).unwrap();
        assert_eq!(has, json!(14));

        // Rerunning adds nothing.
        let again = super::week(&mut store, MONDAY, None).unwrap();
        assert_eq!(again["added"], json!([]));
        assert_eq!(again["planned"]["meals"], json!(14));
    }

    #[test]
    fn modes_meals_a_day_busy_days_and_diet_change_the_week() {
        let mut store = kitchen_with(&[]);
        profile::set(&mut store, &profile::Answers { meals_per_day: Some(3), busy_days: Some("sat"), ..Default::default() }).unwrap();
        let w = week(&mut store, MONDAY, Some("economical")).unwrap();
        assert_eq!(w["mode"], "economical");
        assert_eq!(w["times"], json!(["breakfast", "lunch", "dinner"]));
        // 21 meals at home: 17 low, 4 high.
        assert_eq!(w["planned"], json!({"meals": 21, "out": 0, "home": 21, "low": 17, "high": 4}));
        let high = of(&w, |m| m["effort"] == "high");
        assert!(high.iter().all(|m| m["date"] != "2026-12-12"), "nothing high effort on a busy day");
        assert_eq!(high.iter().filter(|m| m["date"] == "2026-12-13").count(), 3, "Sunday first: {high:?}");

        // No weekend dish is vegetarian, so a vegetarian week is all low effort.
        let mut store = kitchen_with(&[]);
        profile::set(&mut store, &profile::Answers { diet: Some("vegetarian"), ..Default::default() }).unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        assert_eq!(w["planned"], json!({"meals": 14, "out": 1, "home": 13, "low": 13, "high": 0}));
        let meat = store
            .scalar(
                "MATCH (:Week)-[:HAS]->(:Meal)-[:OF_DISH]->(:Dish)-[:NEEDS]->(i:Ingredient) WHERE i.animal IN ['meat', 'fish'] RETURN count(i)",
                Json::Null,
            )
            .unwrap();
        assert_eq!(meat, json!(0));

        let mut store = kitchen_with(&[]);
        profile::set(&mut store, &profile::Answers { busy_days: Some("tue"), ..Default::default() }).unwrap();
        let w = week(&mut store, MONDAY, Some("out")).unwrap();
        assert_eq!(w["planned"], json!({"meals": 14, "out": 14, "home": 0, "low": 0, "high": 0}));
        assert!(w["meals"].as_array().unwrap().iter().all(|m| m["dish"].is_null()));

        let mut store = kitchen_with(&[]);
        profile::set(&mut store, &profile::Answers { busy_days: Some("tue"), ..Default::default() }).unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        let out = of(&w, |m| m["out"] == true);
        assert_eq!(out[0]["date"], "2026-12-08", "the meal out goes on the busy day");
        assert_eq!(week(&mut store, MONDAY, Some("lazy")).unwrap_err().code(), "INVALID_INPUT");
    }

    #[test]
    fn meals_already_there_count_toward_the_split() {
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-07"), ("rice", "2026-12-07")]);
        add(&mut store, "ramen from scratch", "2026-12-09", Some("dinner")).unwrap();
        meals::ate_out(&mut store, "2026-12-07", Some("lunch"), 12.0).unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        assert_eq!(w["planned"], json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2}));
        assert_eq!(w["added"].as_array().unwrap().len(), 12);
    }

    #[test]
    fn eating_a_planned_meal_marks_it_eaten_and_keeps_the_dish_leftover() {
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-12"), // lot-1
            ("eggs", "2026-12-12"),
            ("bread flour", "2026-12-12"),
            ("soy sauce", "2026-12-12"),
            ("green onions", "2026-12-12"),
            ("kombu", "2026-12-12"),      // lot-6, 6 servings
            ("pork bones", "2026-12-12"), // lot-7: the meal takes lot-1's two servings, the broth these
        ]);
        let meal = add(&mut store, "ramen from scratch", "2026-12-12", None).unwrap();
        let id = meal["meal"].as_str().unwrap();
        let lots: Vec<String> = (1..=7).map(|n| format!("lot-{n}")).collect();
        let eaten = meals::ate_planned(&mut store, id, &lots, "2026-12-12", None, None, None, false).unwrap();
        assert_eq!(eaten["meal"], id);
        assert_eq!(eaten["status"], "eaten");
        assert_eq!(eaten["dish"], "ramen from scratch");
        assert_eq!(eaten["leftover"]["name"], "pork broth", "the dish's leftover by default");
        assert_eq!(eaten["leftover"]["slot"], "sauce");
        // The broth is made only from the pork bones and the kombu, as many
        // servings as the bones still hold (2 of the dish's 4); the eggs, flour,
        // soy sauce and green onions keep what the meal left.
        assert_eq!(eaten["leftover"]["servings"], json!(2.0));
        assert_eq!(eaten["leftover"]["made_from"], json!([{"lot": "lot-6", "servings": 2.0}, {"lot": "lot-7", "servings": 2.0}]));
        let used: Vec<(String, f64)> = eaten["used"].as_array().unwrap().iter().map(|u| (u["lot"].as_str().unwrap().to_string(), u["servings"].as_f64().unwrap())).collect();
        assert!(used.contains(&("lot-1".into(), 2.0)), "ramen needs 2 servings of pork bones a person: {used:?}");
        let left = |store: &mut Store, lot: &str| crate::kitchen::lot_by_id(store, lot, "2026-12-12").unwrap()["servings_left"].clone();
        assert_eq!(left(&mut store, "lot-2"), json!(5.0), "one egg eaten, none into the broth");
        assert_eq!(left(&mut store, "lot-5"), json!(3.0), "one green onion eaten, none into the broth");
        assert_eq!(list(&mut store, None, None).unwrap().len(), 0);
        assert_eq!(meals::ate_planned(&mut store, id, &lots, "2026-12-12", None, None, None, false).unwrap_err().code(), "INVALID_INPUT");
        let n = store.scalar("MATCH (m:Meal) RETURN count(m)", Json::Null).unwrap();
        assert_eq!(n, json!(1), "the planned meal became the eaten one");

        // A planned meal out is eaten out.
        let w = week(&mut store, MONDAY, None).unwrap();
        let out = of(&w, |m| m["out"] == true)[0]["meal"].as_str().unwrap().to_string();
        assert_eq!(meals::ate_planned(&mut store, &out, &lots, "2026-12-11", None, None, None, false).unwrap_err().code(), "INVALID_INPUT");
        let done = meals::ate_out_planned(&mut store, &out, "2026-12-11", None, 18.0).unwrap();
        assert_eq!(done["status"], "out");
        assert_eq!(done["cost"], json!(18.0));
    }
}
