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

use std::cmp::Reverse;
use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::meals::MEAL_TIMES;
use crate::profile::{self, DAYS, PERSON};
use crate::shop::{Lot, Need};
use crate::store::{Row, Store};

/// Week modes, each with what it means for the plan.
pub const WEEK_MODES: &[(&str, &str)] = &[
    (
        "home",
        "the video's split: one meal out, about 80% of home meals low effort, the rest high effort",
    ),
    (
        "economical",
        "no meals out; about 80% of home meals low effort, the rest high effort",
    ),
    (
        "premium",
        "the video's split, shopping at the premium store",
    ),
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
    WEEK_MODES
        .iter()
        .map(|(m, _)| *m)
        .find(|m| *m == mode)
        .ok_or_else(|| {
            Error::invalid(
                format!("unknown week mode {mode:?}"),
                format!(
                    "Use one of {}.",
                    WEEK_MODES
                        .iter()
                        .map(|(m, _)| *m)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        })
}

fn mode_means(mode: &str) -> &'static str {
    WEEK_MODES
        .iter()
        .find(|(m, _)| *m == mode)
        .map(|(_, why)| *why)
        .unwrap_or_default()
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
pub const TIME_ORDER: &str = "CASE time WHEN 'breakfast' THEN 0 WHEN 'lunch' THEN 1 ELSE 2 END";

fn meal_by_id(store: &mut Store, id: &str) -> Result<Row> {
    let rows = store.rows(
        &format!("MATCH (m:Meal {{id: $id}}) {MEAL_VIEW}"),
        json!({"id": id}),
    )?;
    rows.into_iter()
        .next()
        .ok_or_else(|| Error::not_found("plan", id))
}

/// The id and sequence number for the next meal.
pub fn next_meal(store: &mut Store) -> Result<(String, i64)> {
    let seq = store
        .scalar("MATCH (m:Meal) RETURN coalesce(max(m.seq), 0)", Json::Null)?
        .as_i64()
        .unwrap_or(0)
        + 1;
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
            format!(
                "Pick another --date or --time, or cancel it first with `pvsc plan cancel {other}`."
            ),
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
        .map(|r| {
            format!(
                "{dish} needs {}, which a {diet} diet leaves out: the lists will not buy it",
                r["name"].as_str().unwrap_or_default()
            )
        })
        .collect();
    meal.insert("warnings".into(), json!(warnings));
    Ok(meal)
}

/// A meal that is still planned, or why not.
pub fn planned(store: &mut Store, id: &str) -> Result<Row> {
    let meal = meal_by_id(store, id)?;
    if meal["status"] != "planned" {
        return Err(Error::invalid(
            format!(
                "{id} is {}, not planned",
                meal["status"].as_str().unwrap_or("unknown")
            ),
            "Pick a planned meal from `pvsc plan`.",
        ));
    }
    Ok(meal)
}

/// Cancel a planned meal: it stays in the graph as `cancelled`.
pub fn cancel(store: &mut Store, id: &str) -> Result<Row> {
    planned(store, id)?;
    store.run(
        "MATCH (m:Meal {id: $id}) SET m.status = 'cancelled'",
        json!({"id": id}),
    )?;
    meal_by_id(store, id)
}

/// Move a planned meal to `date` at `time` (its own time when absent): it
/// keeps its dish, joins the week of its new date, and the reservations are
/// rewritten from that date. Refused when another meal, planned or eaten, is
/// there. Answers the meal as `list` does, with its new holds and uncovered
/// needs, and where it was (`moved_from`).
pub fn move_meal(store: &mut Store, id: &str, date: &str, time: Option<&str>) -> Result<Row> {
    let meal = planned(store, id)?;
    let time = time
        .or(meal["time"].as_str())
        .unwrap_or("dinner")
        .to_string();
    crate::meals::check_time(&time)?;
    if let Some(other) = taken(store, date, &time)?
        && other != id
    {
        return Err(Error::invalid(
            format!("{time} on {date} already has {other}"),
            format!(
                "Pick another --date or --time, or cancel {other} first with `pvsc plan cancel {other}`."
            ),
        ));
    }
    store.run(
        "MATCH (m:Meal {id: $id}) SET m.date = date($date), m.time = $time",
        json!({"id": id, "date": date, "time": time}),
    )?;
    link_week(store, id)?;
    crate::shop::reserve(store, date)?;
    let mut moved = list(store, Some(date), Some(date))?
        .into_iter()
        .find(|m| m["meal"] == id)
        .ok_or_else(|| Error::not_found("plan", id))?;
    moved.insert(
        "moved_from".into(),
        json!({"date": meal["date"], "time": meal["time"]}),
    );
    Ok(moved)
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
            let (reserved, uncovered) = held
                .get(row["meal"].as_str().unwrap_or_default())
                .cloned()
                .unwrap_or_default();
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

/// Each need a dish shares with the week's other dishes (an ingredient
/// another names, or an any-slot need another's named ingredient of that slot
/// fills) counts as much as this share of a serving due today: its packs
/// carry over and the list has fewer lines.
pub const SHARE_WEIGHT: f64 = 0.2;

const EPS: f64 = 1e-9;

/// Days since 0000-03-01 of a `YYYY-MM-DD` date, so two dates subtract.
pub(crate) fn day_number(date: &str) -> i64 {
    let mut parts = date.splitn(3, '-').map(|x| x.parse::<i64>().unwrap_or(1));
    let (y, m, d) = (
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(1),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy
}

/// A dish as the planner sees it.
#[derive(Debug, Clone)]
struct Candidate {
    dish: String,
    effort: String,
    /// The profile allows it: diet, dislikes, and for low effort the minutes.
    allowed: bool,
    minutes: i64,
    /// Meals of it planned or eaten, and the last one's date ("" for never).
    times: i64,
    last: String,
    /// (slot, ingredient or `None` for any of the slot, servings per person),
    /// named needs first.
    needs: Vec<(String, Option<String>, f64)>,
    /// Strong `PAIRS_WITH` links of its named ingredients: (its ingredient,
    /// the other, score).
    links: Vec<(String, String, f64)>,
}

/// One lot a pick would use on the meal's day.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LotUse {
    /// The lot's id.
    pub lot: String,
    /// The servings the pick takes from it.
    pub servings: f64,
    /// 1 / (1 + days to the lot's use-by).
    pub urgency: f64,
}

/// A lot due soon that a pick uses and pairs with.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct LotPairing {
    /// The lot's id.
    pub lot: String,
    /// The lot's ingredient.
    pub ingredient: String,
    /// The dish's ingredient it pairs with.
    pub with: String,
    /// The pairing score.
    pub score: f64,
}

/// Why a dish was ranked where it was for one meal.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Pick {
    pub dish: String,
    pub score: f64,
    /// Lots it would use that day.
    pub uses: Vec<LotUse>,
    pub stock: f64,
    /// Named ingredients it shares with the week's other dishes.
    pub shares: Vec<String>,
    /// Lots due soon it uses and pairs with.
    pub pairs: Vec<LotPairing>,
    pub pairing: f64,
}

impl Pick {
    /// The pick as JSON, its scores rounded to three decimal places.
    pub fn to_json(&self) -> Json {
        json!({
            "dish": self.dish,
            "score": (self.score * 1000.0).round() / 1000.0,
            "stock": (self.stock * 1000.0).round() / 1000.0,
            "uses": self.uses.iter().map(|u| json!({"lot": u.lot, "servings": u.servings, "urgency": (u.urgency * 1000.0).round() / 1000.0})).collect::<Vec<_>>(),
            "shares": self.shares,
            "pairing": (self.pairing * 1000.0).round() / 1000.0,
            "pairs": self.pairs.iter().map(|p| json!({"lot": p.lot, "ingredient": p.ingredient, "with": p.with, "score": p.score})).collect::<Vec<_>>(),
        })
    }
}

/// Ranks dishes for a meal from the graph: the stock each would use on the
/// meal's day (each need's lots, in date and in the kitchen that day,
/// allowed by diet, dislikes and bored-of, reached by ingredient for a named
/// need or by slot for an any-slot need, weighted by urgency 1 / (1 + days to
/// the use-by)), the needs it shares with the week's other dishes (times
/// `SHARE_WEIGHT`), and its strong `PAIRS_WITH` links to the
/// lots due within `kitchen::SOON_DAYS` that it uses; then fewer times planned, an older
/// last time, and the name. Stock a pick would use is held for later meals.
pub struct Ranker {
    dishes: Vec<Candidate>,
    lots: Vec<Lot>,
    /// Servings of each lot no planned meal holds yet.
    free: BTreeMap<String, f64>,
    people: f64,
}

impl Ranker {
    /// Read every dish, the stock and the held servings from the store.
    pub fn load(store: &mut Store, w: &profile::Weights) -> Result<Ranker> {
        let rows = store.rows(
            "MATCH (d:Dish)
             OPTIONAL MATCH (m:Meal)-[:OF_DISH]->(d) WHERE m.status <> 'cancelled'
             WITH d, count(m) AS times, max(m.date) AS last
             RETURN d.name AS dish, d.effort AS effort, d.minutes AS minutes, times, toString(last) AS last,
                    (d.effort = 'high' OR d.minutes <= $max)
                    AND NOT EXISTS { MATCH (d)-[:NEEDS]->(i:Ingredient) WHERE i.animal IN $excluded }
                    AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(:Ingredient)<-[:NEEDS]-(d) } AS allowed,
                    [(d)-[r:NEEDS]->(x) | {slot: r.slot, ingredient: CASE WHEN x:Slot THEN null ELSE x.name END, servings: r.servings}] AS needs,
                    [(d)-[:NEEDS]->(i:Ingredient)-[r:PAIRS_WITH]-(o:Ingredient) | {from: i.name, other: o.name, score: r.score}] AS links
             ORDER BY dish",
            json!({"max": w.max_minutes, "excluded": w.excluded, "person": PERSON}),
        )?;
        let text = |v: &Json| v.as_str().unwrap_or_default().to_string();
        let dishes = rows
            .iter()
            .map(|r| {
                let mut needs: Vec<(String, Option<String>, f64)> = r["needs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|n| {
                        (
                            text(&n["slot"]),
                            n["ingredient"].as_str().map(str::to_string),
                            n["servings"].as_f64().unwrap_or(0.0),
                        )
                    })
                    .collect();
                needs.sort_by(|a, b| (a.1.is_none(), &a.0, &a.1).cmp(&(b.1.is_none(), &b.0, &b.1)));
                let links = r["links"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| {
                        (
                            text(&l["from"]),
                            text(&l["other"]),
                            l["score"].as_f64().unwrap_or(0.0),
                        )
                    })
                    .collect();
                Candidate {
                    dish: text(&r["dish"]),
                    effort: text(&r["effort"]),
                    allowed: r["allowed"] == true,
                    minutes: r["minutes"].as_i64().unwrap_or(0),
                    times: r["times"].as_i64().unwrap_or(0),
                    last: text(&r["last"]),
                    needs,
                    links,
                }
            })
            .collect();
        let lots = crate::shop::stock(store, None, w)?;
        let held = store.rows(
            "MATCH (:Meal {status: 'planned'})-[r:PLANS_TO_USE]->(l:Lot) RETURN l.id AS lot, sum(r.servings) AS held",
            Json::Null,
        )?;
        let mut free: BTreeMap<String, f64> = lots.iter().map(|l| (l.id.clone(), l.left)).collect();
        for h in held {
            if let Some(f) = free.get_mut(h["lot"].as_str().unwrap_or_default()) {
                *f -= h["held"].as_f64().unwrap_or(0.0);
            }
        }
        Ok(Ranker {
            dishes,
            lots,
            free,
            people: w.servings,
        })
    }

    /// Whether any dish of this effort is allowed.
    pub fn has(&self, effort: &str) -> bool {
        self.dishes.iter().any(|c| c.allowed && c.effort == effort)
    }

    fn score(&self, c: &Candidate, date: &str, week: &[String]) -> Pick {
        let today = day_number(date);
        let urgency = |l: &Lot| 1.0 / (1.0 + (day_number(&l.use_by) - today).max(0) as f64);
        let mut pick = Pick {
            dish: c.dish.clone(),
            ..Default::default()
        };
        let mut used: BTreeMap<&str, f64> = BTreeMap::new();
        for (slot, ingredient, per) in &c.needs {
            let need = Need {
                meal: 0,
                slot: slot.clone(),
                ingredient: ingredient.clone(),
                servings: per * self.people,
                minutes: c.minutes,
                days: 0,
                off_diet: false,
                window: String::new(),
                pin: None,
            };
            let mut want = need.servings;
            for lot in &self.lots {
                if want <= EPS {
                    break;
                }
                let avail = self.free.get(&lot.id).copied().unwrap_or(0.0)
                    - used.get(lot.id.as_str()).copied().unwrap_or(0.0);
                if avail <= EPS || !crate::shop::fits(&need, date, lot) {
                    continue;
                }
                let take = avail.min(want);
                want -= take;
                *used.entry(&lot.id).or_default() += take;
                pick.stock += take / need.servings * urgency(lot);
                pick.uses.push(LotUse {
                    lot: lot.id.clone(),
                    servings: take,
                    urgency: urgency(lot),
                });
            }
        }
        // Shared: a named ingredient another dish of the week names, and an
        // any-slot need another dish's named ingredient of that slot can fill
        // (an any-sauce need takes the week's salsa).
        let mut week_named: Vec<(&String, &String)> = self
            .dishes
            .iter()
            .filter(|d| week.contains(&d.dish))
            .flat_map(|d| {
                d.needs
                    .iter()
                    .filter_map(|(slot, name, _)| name.as_ref().map(|n| (slot, n)))
            })
            .collect();
        week_named.sort();
        for (slot, name, _) in &c.needs {
            let shared = match name {
                Some(n) => week_named.iter().any(|(_, w)| *w == n).then(|| n.clone()),
                None => week_named
                    .iter()
                    .find(|(s, _)| *s == slot)
                    .map(|(_, w)| format!("any {slot}: {w}")),
            };
            if let Some(s) = shared
                && !pick.shares.contains(&s)
            {
                pick.shares.push(s);
            }
        }
        // Lots due soon that the pick uses: a pairing counts only when the
        // dish eats the lot it pairs with.
        for lot in &self.lots {
            let days = day_number(&lot.use_by) - today;
            let uses = pick.uses.iter().any(|u| u.lot == lot.id);
            if !(uses && days <= crate::kitchen::SOON_DAYS) {
                continue;
            }
            // The strongest link from any of the dish's named ingredients.
            let best = c
                .links
                .iter()
                .filter(|(_, o, _)| *o == lot.ingredient)
                .max_by(|a, b| a.2.total_cmp(&b.2).then(b.0.cmp(&a.0)));
            if let Some((with, _, score)) = best {
                pick.pairing += score;
                pick.pairs.push(LotPairing {
                    lot: lot.id.clone(),
                    ingredient: lot.ingredient.clone(),
                    with: with.clone(),
                    score: *score,
                });
            }
        }
        pick.score = pick.stock + SHARE_WEIGHT * pick.shares.len() as f64 + pick.pairing;
        pick
    }

    /// The best allowed dish of `effort` for a meal on `date`, with
    /// `week` the dishes already planned that week: none of them again
    /// while another dish fits. `None` when no dish of the effort is allowed.
    pub fn best(&self, effort: &str, date: &str, week: &[String]) -> Option<Pick> {
        let allowed: Vec<&Candidate> = self
            .dishes
            .iter()
            .filter(|c| c.allowed && c.effort == effort)
            .collect();
        let fresh: Vec<&Candidate> = allowed
            .iter()
            .copied()
            .filter(|c| !week.contains(&c.dish))
            .collect();
        let pool = if fresh.is_empty() { allowed } else { fresh };
        pool.into_iter()
            .map(|c| (self.score(c, date, week), c))
            .min_by(|(a, x), (b, y)| {
                // Scores compare at a millionth, so float noise never decides.
                let round = |s: f64| (s * 1e6).round() as i64;
                round(b.score)
                    .cmp(&round(a.score))
                    .then(x.times.cmp(&y.times))
                    .then(x.last.cmp(&y.last))
                    .then(x.dish.cmp(&y.dish))
            })
            .map(|(p, _)| p)
    }

    /// Plan `pick` on `date`: the stock it uses is held, and it counts as
    /// planned once more, on that date.
    pub fn take(&mut self, pick: &Pick, date: &str) {
        for LotUse { lot, servings, .. } in &pick.uses {
            if let Some(f) = self.free.get_mut(lot) {
                *f -= servings;
            }
        }
        if let Some(c) = self.dishes.iter_mut().find(|c| c.dish == pick.dish) {
            c.times += 1;
            if c.last.as_str() < date {
                c.last = date.to_string();
            }
        }
    }
}

/// The dishes of the week holding `date` that are not cancelled.
pub fn week_dishes(store: &mut Store, date: &str) -> Result<Vec<String>> {
    let rows = store.rows(
        "MATCH (:Week {start: date.truncate('week', date($date))})-[:HAS]->(m:Meal)-[:OF_DISH]->(d:Dish)
         WHERE m.status <> 'cancelled' RETURN DISTINCT d.name AS dish ORDER BY dish",
        json!({"date": date}),
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|r| r["dish"].as_str().map(str::to_string))
        .collect())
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
        .scalar(
            "MATCH (w:Week {start: date($start)}) RETURN w.mode",
            json!({"start": start}),
        )?
        .as_str()
        .unwrap_or(DEFAULT_MODE)
        .to_string();
    let dates: Vec<String> = store
        .rows(
            "UNWIND range(0, 6) AS n RETURN toString(date($start) + duration({days: n})) AS d",
            json!({"start": start}),
        )?
        .into_iter()
        .filter_map(|r| r["d"].as_str().map(str::to_string))
        .collect();

    let times = times(profile.meals_per_day);
    let existing = week_meals(store, &start)?;
    let mut free = Vec::new();
    for (day, d) in dates.iter().enumerate() {
        for time in times {
            if !existing
                .iter()
                .any(|m| m["date"] == json!(d) && m["time"] == *time)
            {
                free.push(Free {
                    day,
                    date: d.clone(),
                    time,
                    busy: profile.busy_days.iter().any(|b| b == DAYS[day]),
                });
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
    let have_high = existing
        .iter()
        .filter(|m| !is_out(m) && m["effort"] == "high")
        .count();
    let rank = |t: &str| MEAL_TIMES.iter().position(|x| *x == t).unwrap_or(0);

    // Meals out: busy days first, then Friday, dinner before lunch.
    let mut order = free.clone();
    order.sort_by_key(|f| (!f.busy, DAYS[f.day] != "fri", Reverse(rank(f.time)), f.day));
    let outs: Vec<Free> = order
        .into_iter()
        .take(out_target.saturating_sub(have_out))
        .collect();
    let taken_by =
        |list: &[Free], f: &Free| list.iter().any(|o| o.date == f.date && o.time == f.time);

    // High effort: days with time to cook, the weekend first, dinner before lunch.
    let mut ranker = Ranker::load(store, &w)?;
    let mut order: Vec<Free> = free
        .iter()
        .filter(|f| !f.busy && !taken_by(&outs, f))
        .cloned()
        .collect();
    order.sort_by_key(|f| {
        (
            !matches!(DAYS[f.day], "sat" | "sun"),
            Reverse(rank(f.time)),
            f.day,
        )
    });
    let want_high = if ranker.has("high") {
        high_target.saturating_sub(have_high)
    } else {
        0
    };
    let highs: Vec<Free> = order.into_iter().take(want_high).collect();

    let lows: Vec<Free> = free
        .iter()
        .filter(|f| !taken_by(&outs, f) && !taken_by(&highs, f))
        .cloned()
        .collect();
    if !lows.is_empty() && !ranker.has("low") {
        return Err(Error::invalid(
            "no everyday dish fits the profile's diet, dislikes and minutes",
            "Raise --cook-minutes or change --diet with `pvsc profile set`, or add dishes to data/dishes.csv.",
        ));
    }

    // Each free time in date order takes the dish the graph ranks best.
    let mut new: Vec<(Free, Option<&str>)> = Vec::new();
    new.extend(outs.into_iter().map(|f| (f, None)));
    new.extend(highs.into_iter().map(|f| (f, Some("high"))));
    new.extend(lows.into_iter().map(|f| (f, Some("low"))));
    new.sort_by_key(|(f, _)| (f.day, rank(f.time)));
    let mut in_week: Vec<String> = existing
        .iter()
        .filter_map(|m| m["dish"].as_str().map(str::to_string))
        .collect();

    let (_, mut seq) = next_meal(store)?;
    let mut rows = Vec::new();
    let mut why = Vec::new();
    for (f, effort) in &new {
        let id = format!("meal-{seq}");
        let pick = effort.and_then(|e| ranker.best(e, &f.date, &in_week));
        if let Some(p) = &pick {
            ranker.take(p, &f.date);
            in_week.push(p.dish.clone());
            let mut reason = p.to_json();
            reason["meal"] = json!(id);
            why.push(reason);
        }
        rows.push(json!({"id": id, "seq": seq, "date": f.date, "time": f.time, "dish": pick.map(|p| p.dish)}));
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
        "why": why,
        "rules": {
            "pick": format!(
                "each free time, in date order, takes the dish with the best graph score: the stock it would use that day (for each lot it takes from, the share of the need that lot fills, weighted by 1 / (1 + days to its use-by)), plus {SHARE_WEIGHT} for each need it shares with the week's other dishes (an ingredient another names, or an any-slot need another's named ingredient of that slot fills), plus its strong pairing links to the lots due within {} days that it uses; then fewer times planned, an older last time, the name. No dish twice in a week while another fits",
                crate::kitchen::SOON_DAYS
            ),
        },
        "meals": meals,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use crate::meals::{self, Shortfall};
    use crate::testing::kitchen_with;

    const MONDAY: &str = "2026-12-07";

    fn of(week: &Json, f: impl Fn(&Json) -> bool) -> Vec<&Json> {
        week["meals"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| f(m))
            .collect()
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
        let ramen = add(
            &mut store,
            "ramen from scratch",
            "2026-12-12",
            Some("lunch"),
        )
        .unwrap();
        assert_eq!(ramen["effort"], "high");
        assert_eq!(
            add(&mut store, "tacos", "2026-12-08", Some("dinner"))
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            add(&mut store, "lasagne", "2026-12-09", None)
                .unwrap_err()
                .code(),
            "DISH_NOT_FOUND"
        );
        assert_eq!(
            add(&mut store, "tacos", "2026-12-09", Some("supper"))
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );

        let all = list(&mut store, None, None).unwrap();
        assert_eq!(
            all.iter().map(|m| m["dish"].clone()).collect::<Vec<_>>(),
            [json!("tacos"), json!("ramen from scratch")]
        );
        assert_eq!(list(&mut store, Some("2026-12-10"), None).unwrap().len(), 1);
        assert_eq!(list(&mut store, None, Some("2026-12-07")).unwrap().len(), 0);

        let cancelled = cancel(&mut store, meal["meal"].as_str().unwrap()).unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(list(&mut store, None, None).unwrap().len(), 1);
        assert_eq!(
            cancel(&mut store, meal["meal"].as_str().unwrap())
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            cancel(&mut store, "meal-99").unwrap_err().code(),
            "PLAN_NOT_FOUND"
        );
        // The time is free again, and the new meal gets a new id.
        let again = add(&mut store, "rice bowl", "2026-12-08", None).unwrap();
        assert_eq!(again["meal"], "meal-3");
    }

    #[test]
    fn moving_a_meal_keeps_its_dish_and_rewrites_its_holds() {
        // Chicken bought Monday keeps 2 days: it serves Tuesday, not next week.
        let mut store = kitchen_with(&[
            ("chicken thighs", MONDAY),
            ("rice", MONDAY),
            ("salsa", MONDAY),
            ("lettuce", MONDAY),
        ]);
        let id = add(&mut store, "rice bowl", "2026-12-08", None).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        crate::shop::reserve(&mut store, MONDAY).unwrap();
        let before = list(&mut store, None, None).unwrap()[0].clone();
        assert!(
            before["reserved"].to_string().contains("\"lot-1\""),
            "{before:?}"
        );
        assert_eq!(before["uncovered"], json!([]));

        let moved = move_meal(&mut store, &id, "2026-12-15", Some("lunch")).unwrap();
        assert_eq!(
            (moved["meal"].as_str(), moved["dish"].as_str()),
            (Some(id.as_str()), Some("rice bowl"))
        );
        assert_eq!(
            (moved["date"].as_str(), moved["time"].as_str()),
            (Some("2026-12-15"), Some("lunch"))
        );
        assert_eq!(moved["week"], "2026-12-14", "it joins its new week");
        assert_eq!(
            moved["moved_from"],
            json!({"date": "2026-12-08", "time": "dinner"})
        );
        assert!(
            !moved["reserved"].to_string().contains("\"lot-1\""),
            "the chicken is past its use-by then: {moved:?}"
        );
        assert!(
            moved["uncovered"].to_string().contains("any protein"),
            "{moved:?}"
        );
        let weeks = store
            .scalar(
                "MATCH (w:Week)-[:HAS]->(:Meal {id: $id}) RETURN collect(toString(w.start))",
                json!({"id": id}),
            )
            .unwrap();
        assert_eq!(weeks, json!(["2026-12-14"]));

        // Onto a taken time: refused, and nothing moves.
        add(&mut store, "tacos", "2026-12-16", None).unwrap();
        assert_eq!(
            move_meal(&mut store, &id, "2026-12-16", Some("dinner"))
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            move_meal(&mut store, &id, "2026-12-16", Some("supper"))
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
        assert_eq!(
            list(&mut store, Some("2026-12-15"), Some("2026-12-15")).unwrap()[0]["meal"],
            json!(id)
        );
        cancel(&mut store, &id).unwrap();
        assert_eq!(
            move_meal(&mut store, &id, "2026-12-17", None)
                .unwrap_err()
                .code(),
            "INVALID_INPUT",
            "only a planned meal moves"
        );
    }

    #[test]
    fn a_dish_the_diet_breaks_is_planned_with_warnings() {
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("vegan"),
                ..Default::default()
            },
        )
        .unwrap();
        let meal = add(&mut store, "ramen from scratch", "2026-12-12", None).unwrap();
        assert_eq!(meal["status"], "planned");
        let warnings: Vec<&str> = meal["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap())
            .collect();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings[0].contains("eggs") && warnings[1].contains("pork bones"),
            "{warnings:?}"
        );
        assert_eq!(
            add(&mut store, "rice bowl", "2026-12-13", None).unwrap()["warnings"],
            json!([])
        );
    }

    #[test]
    fn a_default_week_follows_the_video_split() {
        // Two meals a day: 14 meals, one out, 13 at home: 11 low effort, 2 high.
        let mut store = kitchen_with(&[]);
        let week = week(&mut store, "2026-12-10", None).unwrap();
        assert_eq!(week["week"], MONDAY);
        assert_eq!(week["mode"], "home");
        assert_eq!(
            week["target"],
            json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2, "low_share": 0.8})
        );
        assert_eq!(
            week["planned"],
            json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2})
        );
        let out = of(&week, |m| m["out"] == true);
        assert_eq!(
            (out[0]["date"].as_str(), out[0]["time"].as_str()),
            (Some("2026-12-11"), Some("dinner")),
            "Friday dinner out"
        );
        let high = of(&week, |m| m["effort"] == "high");
        let dates: Vec<&str> = high.iter().map(|m| m["date"].as_str().unwrap()).collect();
        assert_eq!(
            dates,
            ["2026-12-12", "2026-12-13"],
            "high effort on the weekend"
        );
        assert!(high.iter().all(|m| m["time"] == "dinner"));
        let low: Vec<&str> = of(&week, |m| m["effort"] == "low")
            .iter()
            .map(|m| m["dish"].as_str().unwrap())
            .collect();
        let distinct: BTreeSet<&&str> = low.iter().collect();
        assert_eq!(distinct.len(), 11, "every everyday dish differs: {low:?}");
        assert_eq!(week["added"].as_array().unwrap().len(), 14);
        let has = store
            .scalar(
                "MATCH (:Week {start: date($s)})-[:HAS]->(m:Meal) RETURN count(m)",
                json!({"s": MONDAY}),
            )
            .unwrap();
        assert_eq!(has, json!(14));

        // Rerunning adds nothing.
        let again = super::week(&mut store, MONDAY, None).unwrap();
        assert_eq!(again["added"], json!([]));
        assert_eq!(again["planned"]["meals"], json!(14));
    }

    #[test]
    fn modes_meals_a_day_busy_days_and_diet_change_the_week() {
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                meals_per_day: Some(3),
                busy_days: Some("sat"),
                ..Default::default()
            },
        )
        .unwrap();
        let w = week(&mut store, MONDAY, Some("economical")).unwrap();
        assert_eq!(w["mode"], "economical");
        assert_eq!(w["times"], json!(["breakfast", "lunch", "dinner"]));
        // 21 meals at home: 17 low, 4 high.
        assert_eq!(
            w["planned"],
            json!({"meals": 21, "out": 0, "home": 21, "low": 17, "high": 4})
        );
        let high = of(&w, |m| m["effort"] == "high");
        assert!(
            high.iter().all(|m| m["date"] != "2026-12-12"),
            "nothing high effort on a busy day"
        );
        assert_eq!(
            high.iter().filter(|m| m["date"] == "2026-12-13").count(),
            3,
            "Sunday first: {high:?}"
        );

        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("vegetarian"),
                ..Default::default()
            },
        )
        .unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        assert_eq!(
            w["planned"],
            json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2})
        );
        let meat = store
            .scalar(
                "MATCH (:Week)-[:HAS]->(:Meal)-[:OF_DISH]->(:Dish)-[:NEEDS]->(i:Ingredient) WHERE i.animal IN ['meat', 'fish'] RETURN count(i)",
                Json::Null,
            )
            .unwrap();
        assert_eq!(meat, json!(0));

        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                busy_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        let w = week(&mut store, MONDAY, Some("out")).unwrap();
        assert_eq!(
            w["planned"],
            json!({"meals": 14, "out": 14, "home": 0, "low": 0, "high": 0})
        );
        assert!(
            w["meals"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["dish"].is_null())
        );

        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                busy_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        let out = of(&w, |m| m["out"] == true);
        assert_eq!(
            out[0]["date"], "2026-12-08",
            "the meal out goes on the busy day"
        );
        assert_eq!(
            week(&mut store, MONDAY, Some("lazy")).unwrap_err().code(),
            "INVALID_INPUT"
        );
    }

    #[test]
    fn a_vegetarian_or_vegan_week_plans_its_high_effort_meals() {
        for (diet, high) in [("vegetarian", 2), ("vegan", 1)] {
            let mut store = kitchen_with(&[]);
            profile::set(
                &mut store,
                &profile::Answers {
                    diet: Some(diet),
                    ..Default::default()
                },
            )
            .unwrap();
            let w = week(&mut store, MONDAY, None).unwrap();
            assert_eq!(w["planned"]["high"], json!(2), "{diet}: {w:#}");
            let dishes: BTreeSet<&str> = of(&w, |m| m["effort"] == "high")
                .iter()
                .map(|m| m["dish"].as_str().unwrap())
                .collect();
            assert_eq!(
                dishes.len(),
                high,
                "{diet}: {dishes:?}, a dish twice only when no other fits"
            );
            let excluded = profile::weights(&mut store).unwrap().excluded;
            let off = store
                .scalar(
                    "MATCH (:Week)-[:HAS]->(:Meal)-[:OF_DISH]->(:Dish)-[:NEEDS]->(i:Ingredient) WHERE i.animal IN $excluded RETURN count(i)",
                    json!({"excluded": excluded}),
                )
                .unwrap();
            assert_eq!(off, json!(0), "{diet}");
        }
    }

    #[test]
    fn stock_due_tomorrow_picks_the_first_everyday_meal() {
        // Chicken bought Sunday keeps 2 days: due Tuesday, the day after the
        // week's first meal; the tortillas are made due then too.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-06"),
            ("flour tortillas", "2026-12-06"),
            ("rice", "2026-12-06"),
        ]);
        store
            .run(
                "MATCH (l:Lot {id: 'lot-2'}) SET l.use_by = date('2026-12-08')",
                Json::Null,
            )
            .unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        let first = &w["meals"][0];
        assert_eq!(
            (first["date"].as_str(), first["time"].as_str()),
            (Some(MONDAY), Some("lunch"))
        );
        let dish = first["dish"].as_str().unwrap();
        let needs = crate::dishes::get(&mut store, dish).unwrap()["needs"].clone();
        let needs = needs.as_array().unwrap();
        let takes_chicken = needs.iter().any(|n| {
            n["slot"] == "protein"
                && (n["ingredient"].is_null() || n["ingredient"] == "chicken thighs")
        });
        let takes_tortillas = needs.iter().any(|n| n["ingredient"] == "flour tortillas");
        assert!(takes_chicken && takes_tortillas, "{dish}: {needs:?}");
        let why = &w["why"][0];
        assert_eq!(why["dish"], dish);
        let used: Vec<&str> = why["uses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["lot"].as_str().unwrap())
            .collect();
        assert!(used.contains(&"lot-1") && used.contains(&"lot-2"), "{why}");
        // The chicken is held: no later meal counts it again.
        let later: Vec<&Json> = w["why"].as_array().unwrap()[1..]
            .iter()
            .filter(|p| {
                p["uses"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|u| u["lot"] == "lot-1")
            })
            .collect();
        let held: f64 = later
            .iter()
            .flat_map(|p| p["uses"].as_array().unwrap())
            .filter(|u| u["lot"] == "lot-1")
            .map(|u| u["servings"].as_f64().unwrap())
            .sum();
        assert!(
            held <= 2.0 + 1e-9,
            "three servings of chicken, one taken by the first meal: {later:?}"
        );
    }

    #[test]
    fn a_dish_gets_no_pairing_credit_for_a_due_lot_it_does_not_use() {
        // Pesto pairs with sourdough bread, and spaghetti with chicken thighs;
        // both lots are due tomorrow. Pesto pasta eats the chicken (any
        // protein) but not the bread.
        let mut store = kitchen_with(&[("sourdough bread", MONDAY), ("chicken thighs", MONDAY)]);
        store
            .run(
                "MATCH (l:Lot) SET l.use_by = date('2026-12-08')",
                Json::Null,
            )
            .unwrap();
        let w = profile::weights(&mut store).unwrap();
        let ranker = Ranker::load(&mut store, &w).unwrap();
        let pesto = ranker
            .dishes
            .iter()
            .find(|c| c.dish == "pesto pasta")
            .unwrap();
        assert!(
            pesto
                .links
                .iter()
                .any(|(i, o, _)| i == "pesto" && o == "sourdough bread"),
            "{:?}",
            pesto.links
        );
        let pick = ranker.score(pesto, MONDAY, &[]);
        let lots: Vec<&str> = pick.pairs.iter().map(|p| p.lot.as_str()).collect();
        assert_eq!(lots, ["lot-2"], "only the chicken it uses: {pick:?}");
        assert!(
            (pick.pairing - pick.pairs[0].score).abs() < 1e-9,
            "{pick:?}"
        );
    }

    #[test]
    fn two_runs_give_the_same_plan() {
        let plan_of = || {
            let mut store = kitchen_with(&[
                ("chicken thighs", "2026-12-06"),
                ("broccoli", "2026-12-05"),
                ("rice", "2026-12-01"),
                ("salsa", "2026-12-01"),
            ]);
            let w = week(&mut store, MONDAY, None).unwrap();
            w["meals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| (m["date"].clone(), m["time"].clone(), m["dish"].clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(plan_of(), plan_of());
    }

    #[test]
    fn a_default_week_shares_sauces() {
        // Rotating dishes by name planned 7 distinct named sauces (salsa,
        // greek yogurt, coconut milk, marinara, soy sauce, gochujang, white
        // miso) for one person's week; sharing needs plans 4.
        let mut store = kitchen_with(&[]);
        week(&mut store, MONDAY, None).unwrap();
        let sauces = store
            .scalar(
                "MATCH (:Week)-[:HAS]->(m:Meal)-[:OF_DISH]->(:Dish)-[:NEEDS]->(i:Ingredient {slot: 'sauce'}) RETURN count(DISTINCT i.name)",
                Json::Null,
            )
            .unwrap();
        assert_eq!(sauces, json!(4));
    }

    #[test]
    fn meals_already_there_count_toward_the_split() {
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-07"), ("rice", "2026-12-07")]);
        add(
            &mut store,
            "ramen from scratch",
            "2026-12-09",
            Some("dinner"),
        )
        .unwrap();
        meals::ate_out(&mut store, "2026-12-07", Some("lunch"), 12.0).unwrap();
        let w = week(&mut store, MONDAY, None).unwrap();
        assert_eq!(
            w["planned"],
            json!({"meals": 14, "out": 1, "home": 13, "low": 11, "high": 2})
        );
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
        let eaten = meals::ate_planned(
            &mut store,
            id,
            &lots,
            "2026-12-12",
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        assert_eq!(eaten["meal"], id);
        assert_eq!(eaten["status"], "eaten");
        assert_eq!(eaten["dish"], "ramen from scratch");
        assert_eq!(
            eaten["leftover"]["name"], "pork broth",
            "the dish's leftover by default"
        );
        assert_eq!(eaten["leftover"]["slot"], "sauce");
        // The broth is made only from the pork bones and the kombu, as many
        // servings as the bones still hold (2 of the dish's 4); the eggs, flour,
        // soy sauce and green onions keep what the meal left.
        assert_eq!(eaten["leftover"]["servings"], json!(2.0));
        assert_eq!(
            eaten["leftover"]["made_from"],
            json!([{"lot": "lot-6", "servings": 2.0}, {"lot": "lot-7", "servings": 2.0}])
        );
        let used: Vec<(String, f64)> = eaten["used"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| {
                (
                    u["lot"].as_str().unwrap().to_string(),
                    u["servings"].as_f64().unwrap(),
                )
            })
            .collect();
        assert!(
            used.contains(&("lot-1".into(), 2.0)),
            "ramen needs 2 servings of pork bones a person: {used:?}"
        );
        let left = |store: &mut Store, lot: &str| {
            crate::kitchen::lot_by_id(store, lot, "2026-12-12").unwrap()["servings_left"].clone()
        };
        assert_eq!(
            left(&mut store, "lot-2"),
            json!(5.0),
            "one egg eaten, none into the broth"
        );
        assert_eq!(
            left(&mut store, "lot-5"),
            json!(3.0),
            "one green onion eaten, none into the broth"
        );
        assert_eq!(list(&mut store, None, None).unwrap().len(), 0);
        assert_eq!(
            meals::ate_planned(
                &mut store,
                id,
                &lots,
                "2026-12-12",
                None,
                None,
                None,
                Shortfall::Refuse
            )
            .unwrap_err()
            .code(),
            "INVALID_INPUT"
        );
        let n = store
            .scalar("MATCH (m:Meal) RETURN count(m)", Json::Null)
            .unwrap();
        assert_eq!(n, json!(1), "the planned meal became the eaten one");

        // A planned meal out is eaten out.
        let w = week(&mut store, MONDAY, None).unwrap();
        let out = of(&w, |m| m["out"] == true)[0]["meal"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            meals::ate_planned(
                &mut store,
                &out,
                &lots,
                "2026-12-11",
                None,
                None,
                None,
                Shortfall::Refuse
            )
            .unwrap_err()
            .code(),
            "INVALID_INPUT"
        );
        let done = meals::ate_out_planned(&mut store, &out, "2026-12-11", None, 18.0).unwrap();
        assert_eq!(done["status"], "out");
        assert_eq!(done["cost"], json!(18.0));
    }
}
