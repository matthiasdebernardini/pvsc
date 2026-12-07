//! The simulator: drop a person into an empty kitchen ("airdropped") and run
//! the clock forward day by day, with real dates, so the graph fills the way
//! it would in a real kitchen.
//!
//! Each day, in order:
//!
//! 1. Bin what expired: every lot with servings left whose use-by date is
//!    before the day.
//! 2. Plan: each week is planned (`plan week`) in its mode before anything
//!    shops for it: on its Monday, or earlier when a trip's list reaches
//!    into it. Modes cycle economical, home, out, premium unless given.
//! 3. Shop: on the first day (the kitchen is empty) and on each shop day,
//!    buy the list: `shop weekend` on a Saturday or Sunday, `shop pcsv` on
//!    any other day. With one trip a week the profile keeps only its first
//!    shop day, so that trip's list covers the whole week.
//!    After the day's binning, planning and shopping, and after each meal,
//!    the reservations are rewritten (`shop::reserve`).
//! 4. Eat each planned meal of the day, in time order. A meal out costs a
//!    plausible price for its time of day. A planned dish is cooked from the
//!    lots reserved for it (`PLANS_TO_USE`); when they leave a need short, the
//!    planned meal is cancelled and the person eats what `suggest` offers,
//!    or eats out when nothing is in stock. A high-effort dish keeps a
//!    leftover (its own, like ramen's pork broth, else one serving per
//!    person of what is left), and in an economical week every cooked meal
//!    does. In any week, a meal that eats from a leftover keeps its rest in
//!    its own leftover when the rest would spoil within the days a new
//!    Fridge leftover keeps: a leftover made from a leftover. Two rules
//!    drawn from the seed change what happens: each planned home dish is
//!    skipped with chance `SKIP_CHANCE` (cancelled; the person eats out,
//!    unplanned), and each day is busy with chance `BUSY_CHANCE` (a planned
//!    dish longer than the profile's minutes is cancelled and the first
//!    suggestion eaten). Each week says why a planned dish was not eaten as
//!    planned (`fallbacks`, with its `reason`: uncovered, skipped or busy).
//! 5. Rate each meal: the person has a hidden taste for every ingredient,
//!    drawn from the seed, and rates a meal around the mean taste of what it
//!    used, with a little noise. Those ratings feed `suggest` and the lists.
//!
//! One seed gives one run: the same skips and busy days, the same lists, the
//! same ratings.
//! The simulator eats what the planner offers and makes up its ratings, so
//! what it finds follows from these rules.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::kitchen::{self, LOT_INGREDIENT, cents};
use crate::learning::{self, MEAL_INGREDIENTS};
use crate::meals::{self, Leftover};
use crate::plan::{self, WEEK_MODES};
use crate::profile::{self, DAYS};
use crate::store::{Row, Store};
use crate::{shop, spending, suggest};

/// The week modes a run cycles through when none are given.
pub const MODE_CYCLE: &[&str] = &["economical", "home", "out", "premium"];

/// The longest run, in weeks.
pub const MAX_WEEKS: i64 = 12;

/// What a meal out costs before the noise, by time of day.
pub const OUT_PRICES: &[(&str, f64)] = &[("breakfast", 9.0), ("lunch", 15.0), ("dinner", 24.0)];

/// A meal out costs its price give or take this share.
pub const OUT_SPREAD: f64 = 0.3;

/// The chance that the person skips a planned home dish and eats out
/// instead, unplanned: drawn for each planned dish from the seed, its day
/// and its time.
pub const SKIP_CHANCE: f64 = 0.1;

/// The chance that a day is busy, drawn from the seed and the day: a planned
/// dish that takes longer than the profile's minutes is not cooked that day,
/// and the person eats the first suggestion, which fits the minutes.
pub const BUSY_CHANCE: f64 = 0.25;

const EPS: f64 = 1e-9;

/// The days a new leftover keeps in the Fridge.
const FRIDGE_DAYS: i64 = meals::LEFTOVER_DAYS[0].1;

/// What to simulate.
#[derive(Debug, Clone)]
pub struct Options<'a> {
    /// The first day, a Monday, `YYYY-MM-DD`.
    pub start: &'a str,
    pub weeks: i64,
    pub seed: u64,
    /// Shopping trips a week: 1 (the first shop day) or 2 (the first two).
    pub trips: usize,
    /// Week modes, comma-separated, cycled; `MODE_CYCLE` when absent.
    pub modes: Option<&'a str>,
}

/// A small seeded generator (splitmix64): the same seed, the same run.
struct Rng(u64);

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Rng {
    /// A number from 0 (included) to 1 (excluded).
    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (mix(self.0) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A number from 0 (included) to 1 (excluded), fixed by the seed and the key:
/// the same draw however many others came before it.
fn draw(seed: u64, key: &str) -> f64 {
    let hash = key.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01B3));
    let z = mix(hash ^ seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// The person's hidden taste for an ingredient, from -1 to 1: fixed by the
/// seed and the name, never stored.
fn taste(seed: u64, name: &str) -> f64 {
    draw(seed, name) * 2.0 - 1.0
}

/// Whether the person skips the planned home dish on `day` at `time`.
fn skips(seed: u64, day: &str, time: &str) -> bool {
    draw(seed, &format!("skip {day} {time}")) < SKIP_CHANCE
}

/// Whether `day` is busy.
fn busy(seed: u64, day: &str) -> bool {
    draw(seed, &format!("busy {day}")) < BUSY_CHANCE
}

fn text(row: &Row, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

fn check(o: &Options) -> Result<Vec<String>> {
    if !(1..=MAX_WEEKS).contains(&o.weeks) {
        return Err(Error::invalid(format!("weeks {} is outside 1 to {MAX_WEEKS}", o.weeks), format!("Pass --weeks from 1 to {MAX_WEEKS}.")));
    }
    if !(1..=2).contains(&o.trips) {
        return Err(Error::invalid(format!("trips {} is not 1 or 2", o.trips), "Pass --trips=1 (one shop day a week) or --trips=2."));
    }
    let known: Vec<&str> = WEEK_MODES.iter().map(|(m, _)| *m).collect();
    let modes: Vec<String> = match o.modes {
        Some(list) => list.split(',').map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty()).collect(),
        None => MODE_CYCLE.iter().map(|m| m.to_string()).collect(),
    };
    if modes.is_empty() {
        return Err(Error::invalid("--modes names no mode", format!("Pass --modes as a comma-separated list of {}.", known.join(", "))));
    }
    if let Some(bad) = modes.iter().find(|m| !known.contains(&m.as_str())) {
        return Err(Error::invalid(format!("unknown week mode {bad:?}"), format!("Use modes from {}.", known.join(", "))));
    }
    Ok(modes)
}

/// Run the simulation into `store`, which must hold the catalogue, the
/// pairings and the dishes, and no kitchen yet.
pub fn simulate(store: &mut Store, o: &Options) -> Result<Json> {
    let modes = check(o)?;
    let start = kitchen::date_or_today(store, Some(o.start))?;
    if store.scalar("RETURN date($d).dayOfWeek", json!({"d": start}))? != json!(1) {
        let monday = store.scalar("RETURN toString(date.truncate('week', date($d)))", json!({"d": start}))?;
        return Err(Error::invalid(
            format!("{start} is not a Monday"),
            format!("Start the simulation on a Monday, like --start={}.", monday.as_str().unwrap_or_default()),
        ));
    }
    if store.scalar("MATCH (d:Dish) RETURN count(d)", Json::Null)? == json!(0) {
        return Err(Error::invalid("the store has no dishes", "Load the catalogue, pairings and dishes with `pvsc catalog load` first."));
    }
    let used = store.scalar("MATCH (n) WHERE n:Lot OR n:Meal OR n:Trip RETURN count(n)", Json::Null)?;
    if used != json!(0) {
        return Err(Error::invalid(
            "the store already has a kitchen: lots, meals or trips",
            "Simulate into a fresh store: pass --db=<new path>.",
        ));
    }

    // The profile: the saved one or the defaults, keeping its first shop days.
    let (profile, _) = profile::get(store)?;
    let mut shop_days: Vec<&str> = DAYS.iter().copied().filter(|d| profile.shop_days.iter().any(|s| s == d)).collect();
    if shop_days.len() < o.trips {
        return Err(Error::invalid(
            format!("{} trips a week need {} shop days; the profile has {}", o.trips, o.trips, shop_days.len()),
            "Set the shop days with `pvsc profile set --shop-days=tue,sat`.",
        ));
    }
    shop_days.truncate(o.trips);
    let joined = shop_days.join(",");
    let profile = profile::set(store, &profile::Answers { shop_days: Some(&joined), ..Default::default() })?;
    let w = profile.weights();
    let times = plan::times(profile.meals_per_day);

    let days = (o.weeks * 7) as usize;
    let dates: Vec<String> = store
        .rows("UNWIND range(0, $n) AS k RETURN toString(date($start) + duration({days: k})) AS d", json!({"start": start, "n": days}))?
        .iter()
        .map(|r| text(r, "d"))
        .collect();
    let end = dates[days].clone();
    let mondays: Vec<String> = (0..o.weeks as usize).map(|k| dates[k * 7].clone()).collect();
    let mode_of = |week: usize| modes[week % modes.len()].clone();

    let mut rng = Rng(o.seed);
    let mut planned = vec![false; mondays.len()];
    let mut trips: Vec<Vec<Json>> = vec![Vec::new(); mondays.len()];
    let mut cooking: Vec<BTreeMap<&str, i64>> = vec![BTreeMap::new(); mondays.len()];
    let mut fallbacks: Vec<Vec<Json>> = vec![Vec::new(); mondays.len()];

    for (k, day) in dates[..days].iter().enumerate() {
        let week = k / 7;
        let weekday = DAYS[k % 7];
        bin_expired(store, day)?;
        if !planned[week] {
            plan::week(store, &mondays[week], Some(&mode_of(week)))?;
            planned[week] = true;
        }
        if k == 0 || shop_days.contains(&weekday) {
            let weekend = matches!(weekday, "sat" | "sun");
            let reach = if weekend {
                shop::next_trip(store, &dates[week * 7 + 6], &profile.shop_days)?
            } else {
                shop::next_trip(store, day, &profile.shop_days)?
            };
            for (n, monday) in mondays.iter().enumerate() {
                if !planned[n] && *monday < reach && *monday < end {
                    plan::week(store, monday, Some(&mode_of(n)))?;
                    planned[n] = true;
                }
            }
            let list = if weekend { shop::weekend(store, day, None, None, None, true)? } else { shop::pcsv(store, day, None, true)? };
            if !list["bought"].is_null() {
                trips[week].push(trip_summary(&list));
            }
        }
        // The day's binning, planning and shopping move the reservations.
        shop::reserve(store, day)?;
        for time in times {
            if let Some((how, why)) = eat(store, &w, o.seed, &mut rng, day, time, &mode_of(week))? {
                *cooking[week].entry(how).or_default() += 1;
                fallbacks[week].extend(why);
                shop::reserve(store, day)?;
            }
        }
    }

    let mut weeks = Vec::new();
    for (n, monday) in mondays.iter().enumerate() {
        let sunday = &dates[n * 7 + 6];
        weeks.push(week_summary(store, monday, sunday, &mode_of(n), &trips[n], &cooking[n], &fallbacks[n])?);
    }
    let sum = |key: &str| cents(weeks.iter().map(|w| w[key].as_f64().unwrap_or(0.0)).sum());
    let trip_count: usize = trips.iter().map(Vec::len).sum();
    let totals = json!({
        "trips": trip_count,
        "groceries": sum("groceries"), "premium_groceries": sum("premium_groceries"),
        "eat_out": sum("eat_out"), "cooked": sum("cooked"), "binned": sum("binned"),
        "spent": cents(sum("groceries") + sum("eat_out")),
        "binned_per_week": cents(sum("binned") / weeks.len() as f64),
    });
    Ok(json!({
        "start": start,
        "end": dates[days - 1],
        "weeks_simulated": o.weeks,
        "seed": o.seed,
        "trips_per_week": o.trips,
        "shop_days": shop_days,
        "modes": modes,
        "profile": profile.to_json(),
        "weeks": weeks,
        "totals": totals,
        "rules": {
            "day": "bin what expired, plan the week (before any trip shops for it), shop on the first day and each shop day, eat each planned meal in time order, rate it",
            "shop": "a Saturday or Sunday shop day buys the weekend list, any other the PCSV list; the first day shops too, since the kitchen starts empty",
            "trips": "one trip a week keeps only the profile's first shop day, so its list covers the whole week; two keep the first two",
            "cook": "a planned dish is cooked from the lots reserved for it (PLANS_TO_USE: one allocation of stock over every planned meal, the meals of an earlier trip first, then named needs, due first, rewritten after each day's shopping and each meal), each need's servings per person times the household; when the reservations leave a need short the meal is cancelled and the person eats the first suggestion, or eats out when nothing is in stock",
            "leftovers": "a dish with its own leftover (ramen: pork broth) keeps it, made only from the ingredients the dish names for it; another high-effort dish keeps one serving per person of what its protein and carb lots have left; in an economical week every cooked meal keeps one from lots due within 2 days; in any week, a meal that eats from a leftover whose rest would spoil within the 4 days a new Fridge leftover keeps puts that rest in its own leftover (a leftover made from a leftover)",
            "fallbacks": "each week lists the planned dishes not eaten as planned (from_suggest, busy, skipped, out_instead): the meal, its dish, the reason (uncovered, skipped or busy), the needs its reservations left short, and the meal eaten instead",
            "out": OUT_PRICES.iter().map(|(t, p)| json!({"time": t, "price": p})).collect::<Vec<_>>(),
            "out_spread": OUT_SPREAD,
            "rating": "3 + 2 x the mean hidden taste (-1 to 1, fixed by the seed) of the ingredients the meal used, plus noise of up to half a point, rounded to 1 to 5; a meal out rates 3 or 4",
            "skip": format!("each planned home dish is skipped with chance {SKIP_CHANCE}, drawn from the seed, its day and its time: the planned meal is cancelled and the person eats out, unplanned, while the stock it held stays at home"),
            "busy": format!("each day is busy with chance {BUSY_CHANCE}, drawn from the seed and the day: a planned dish longer than the profile's minutes is cancelled and the person eats the first suggestion, which fits them"),
            "seed": "one seed gives one run: the same skips, busy days, lists, meals and ratings",
            "honesty": "the simulator eats what the planner offers and makes up its ratings, so what it finds follows from these rules",
        },
    }))
}

/// Bin every lot with servings left whose use-by date is before `day`.
fn bin_expired(store: &mut Store, day: &str) -> Result<()> {
    let ids = store.rows(
        "MATCH (l:Lot) WHERE l.servings_left > 0 AND l.use_by < date($d) RETURN l.id AS lot ORDER BY l.use_by, l.id",
        json!({"d": day}),
    )?;
    for r in ids {
        kitchen::bin(store, &text(&r, "lot"), None, day)?;
    }
    Ok(())
}

/// A planned meal's lots with the servings each gives it, or the needs left
/// short.
type Reserved = std::result::Result<Vec<(String, f64)>, Vec<Json>>;

/// The lots reserved for a planned meal's dish (`shop::reserve`), with the
/// servings each holds for it, in the order the meal takes them: the lots of
/// its any-ingredient needs first, then of its named needs, each due first.
/// `Err` with the needs the reservations leave short for the household
/// (`{slot, need, servings}`), or empty when nothing is reserved at all.
fn reserved_lots(store: &mut Store, meal: &str, day: &str) -> Result<Reserved> {
    let held = shop::held(store, Some(day), Some(day))?;
    let Some((reserved, uncovered)) = held.get(meal) else { return Ok(Err(Vec::new())) };
    if !uncovered.is_empty() {
        return Ok(Err(uncovered.clone()));
    }
    let mut takes: Vec<(String, f64)> = Vec::new();
    for r in reserved {
        let (lot, servings) = (text(r.as_object().unwrap_or(&Row::new()), "lot"), r["servings"].as_f64().unwrap_or(0.0));
        match takes.iter_mut().find(|(l, _)| *l == lot) {
            Some((_, s)) => *s += servings,
            None => takes.push((lot, servings)),
        }
    }
    Ok(if takes.is_empty() { Err(Vec::new()) } else { Ok(takes) })
}

/// What a leftover of this meal is made from: the lots that still have
/// something left after the meal takes what it takes from each (`takes`). A
/// high-effort batch takes from its protein and carb lots; an economical
/// week's leftover takes only lots due within `EXPIRING_DAYS`, food that
/// would otherwise spoil. Neither takes the vegetables and sauces the next
/// planned meals were bought for. In any week, a leftover the meal ate from
/// whose rest would spoil within the days a new Fridge leftover keeps goes
/// into the meal's own leftover: a leftover made from a leftover. (Within
/// `EXPIRING_DAYS` alone, seed 42 made none: every leftover a meal ate from
/// still had three days.) A frozen leftover stays as it is. Empty when there
/// is nothing to keep.
fn leftover_sources(store: &mut Store, takes: &[(String, f64)], day: &str, effort: &str, mode: &str) -> Result<Vec<String>> {
    let (batch, saving) = (effort == "high", mode == "economical");
    let takes_json: Vec<Json> = takes.iter().map(|(lot, servings)| json!({"lot": lot, "servings": servings})).collect();
    let rows = store.rows(
        &format!(
            "UNWIND $takes AS t
             MATCH (l:Lot {{id: t.lot}}), {LOT_INGREDIENT}
             WHERE l.servings_left - t.servings > $eps
               AND (($batch AND coalesce(l.slot, i.slot) IN ['protein', 'carb'])
                    OR ($saving AND l.use_by <= date($day) + duration({{days: $days}}))
                    OR (l.kind = 'leftover' AND l.use_by <= date($day) + duration({{days: $fridge}})))
             RETURN l.id AS lot"
        ),
        json!({"takes": takes_json, "eps": EPS, "batch": batch, "saving": saving, "day": day, "days": kitchen::EXPIRING_DAYS, "fridge": FRIDGE_DAYS}),
    )?;
    Ok(takes.iter().map(|(id, _)| id).filter(|id| rows.iter().any(|r| r["lot"] == json!(id))).cloned().collect())
}

/// What a meal out costs: its time's price, give or take `OUT_SPREAD`.
fn out_cost(rng: &mut Rng, time: &str) -> f64 {
    let base = OUT_PRICES.iter().find(|(t, _)| *t == time).map_or(15.0, |(_, p)| *p);
    cents(base * (1.0 + OUT_SPREAD * (2.0 * rng.unit() - 1.0)))
}

/// Eat the meal planned on `day` at `time`, if one is, and rate it. Returns
/// how it was eaten: `as_planned`, `from_suggest`, `busy` (the first
/// suggestion on a busy day), `skipped` (out, unplanned), `out` or
/// `out_instead`, and for a planned dish not eaten as planned why: the meal,
/// its dish, the reason (uncovered, skipped or busy), the needs its
/// reservations left short, and the meal eaten instead.
fn eat(store: &mut Store, w: &profile::Weights, seed: u64, rng: &mut Rng, day: &str, time: &str, mode: &str) -> Result<Option<(&'static str, Option<Json>)>> {
    let rows = store.rows(
        "MATCH (m:Meal {status: 'planned'}) WHERE m.date = date($d) AND m.time = $t
         OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
         RETURN m.id AS meal, coalesce(m.out, false) AS out, d.name AS dish, d.effort AS effort, d.leftover AS own,
                d.minutes AS minutes",
        json!({"d": day, "t": time}),
    )?;
    let Some(planned) = rows.into_iter().next() else {
        return Ok(None);
    };
    let id = text(&planned, "meal");
    let out = planned["out"] == true;
    // The seed's rules: a skipped home dish, or a long one on a busy day.
    let skipped = !out && skips(seed, day, time);
    let rushed = !out && !skipped && planned["minutes"].as_i64().unwrap_or(0) > w.max_minutes && busy(seed, day);
    let reserved = if out || skipped || rushed { Err(Vec::new()) } else { reserved_lots(store, &id, day)? };
    let (eaten, how) = if out {
        (meals::ate_out_planned(store, &id, day, None, out_cost(rng, time))?, "out")
    } else if skipped {
        plan::cancel(store, &id)?;
        (meals::ate_out(store, day, Some(time), out_cost(rng, time))?, "skipped")
    } else if let Ok(takes) = &reserved {
        let dish = text(&planned, "dish");
        let lots: Vec<String> = takes.iter().map(|(lot, _)| lot.clone()).collect();
        // A dish with its own leftover (ramen: pork broth) keeps that one.
        let sources = if planned["own"].is_null() {
            leftover_sources(store, takes, day, &text(&planned, "effort"), mode)?
        } else {
            Vec::new()
        };
        let name = format!("{dish} leftovers");
        let leftover = (!sources.is_empty())
            .then(|| Leftover { name: &name, servings: w.servings, made_from: Some(sources), ..Default::default() });
        (meals::ate_planned(store, &id, &lots, day, None, None, leftover.as_ref(), false)?, "as_planned")
    } else {
        match suggest::suggest(store, day, 1) {
            Ok(offer) => {
                let meal = &offer["meals"][0];
                let lots: Vec<String> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
                    .iter()
                    .filter_map(|slot| meal[*slot]["lot"].as_str().map(str::to_string))
                    .collect();
                plan::cancel(store, &id)?;
                // A meal with no dish takes the household's servings of each lot, or what it has.
                let takes: Vec<(String, f64)> = lots.iter().map(|lot| (lot.clone(), w.servings)).collect();
                let sources = leftover_sources(store, &takes, day, "low", mode)?;
                let name = format!("{} leftovers", meal["dish"].as_str().unwrap_or("pcsv meal"));
                let leftover = (!sources.is_empty())
                    .then(|| Leftover { name: &name, servings: w.servings, made_from: Some(sources), ..Default::default() });
                let prep = meal["vegetable"]["prep"].as_str();
                (meals::ate(store, &lots, day, Some(time), prep, leftover.as_ref())?, if rushed { "busy" } else { "from_suggest" })
            }
            Err(Error::NotFound { kind: "meal", .. }) => (meals::ate_out_planned(store, &id, day, None, out_cost(rng, time))?, "out_instead"),
            Err(e) => return Err(e),
        }
    };
    let meal = text(&eaten, "meal");
    let score = if eaten["status"] == "out" {
        3 + (rng.unit() < 0.5) as i64
    } else {
        let names = store.scalar(
            &format!("MATCH (m:Meal {{id: $id}}) OPTIONAL MATCH {MEAL_INGREDIENTS} RETURN collect(DISTINCT i.name)"),
            json!({"id": meal}),
        )?;
        let names: Vec<&str> = names.as_array().into_iter().flatten().filter_map(Json::as_str).collect();
        let mean = if names.is_empty() { 0.0 } else { names.iter().map(|n| taste(seed, n)).sum::<f64>() / names.len() as f64 };
        ((3.0 + 2.0 * mean + rng.unit() - 0.5).round() as i64).clamp(1, 5)
    };
    learning::rate(store, &meal, score)?;
    let reason = if skipped {
        "skipped"
    } else if rushed {
        "busy"
    } else {
        "uncovered"
    };
    let why = match reserved {
        Err(uncovered) if how != "out" => Some(json!({
            "meal": id, "date": day, "time": time, "dish": planned["dish"], "how": how, "reason": reason,
            "uncovered": uncovered, "eaten_instead": meal,
        })),
        _ => None,
    };
    Ok(Some((how, why)))
}

/// One bought list in short: the trip, its lines (with where each is kept),
/// totals, the needs it left unmet and, for a weekend trip, its overlap and
/// fun-only lines.
fn trip_summary(list: &Json) -> Json {
    let lines: Vec<Json> = list["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| json!({"ingredient": l["ingredient"], "packs": l["packs"], "cost": l["cost"], "keep_in": l["keep_in"]}))
        .collect();
    let unmet: Vec<Json> = list["unmet"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| json!({"meal": u["need"]["meal"], "dish": u["need"]["dish"], "slot": u["need"]["slot"], "servings": u["need"]["servings"], "why": u["why"]}))
        .collect();
    let mut summary = json!({
        "trip": list["trip"]["id"], "date": list["trip"]["date"], "kind": list["trip"]["kind"], "store": list["trip"]["store"],
        "lines": lines, "total": list["total"], "premium_total": list["premium"]["total"], "unmet": unmet,
    });
    if list["trip"]["kind"] == "weekend" {
        let names = |key: &str| -> Vec<Json> { list[key].as_array().into_iter().flatten().map(|l| l["ingredient"].clone()).collect() };
        summary["overlap"] = json!(names("overlap"));
        summary["fun_only"] = json!(names("fun_only"));
    }
    summary
}

/// One simulated week: its trips, money, meals, how they were eaten, why a
/// planned dish was not (`fallbacks`), and what was binned, item by item.
fn week_summary(
    store: &mut Store,
    monday: &str,
    sunday: &str,
    mode: &str,
    trips: &[Json],
    cooking: &BTreeMap<&str, i64>,
    fallbacks: &[Json],
) -> Result<Json> {
    let log = spending::log(store, Some(monday), Some(sunday))?;
    let money = log["weeks"].as_array().and_then(|w| w.first()).cloned().unwrap_or(Json::Null);
    let dollars = |k: &str| money[k].as_f64().unwrap_or(0.0);
    let statuses = store.rows(
        "MATCH (:Week {start: date($s)})-[:HAS]->(m:Meal) RETURN m.status AS status, count(m) AS meals ORDER BY status",
        json!({"s": monday}),
    )?;
    let meals: serde_json::Map<String, Json> = statuses.iter().map(|r| (text(r, "status"), r["meals"].clone())).collect();
    let binned_items = store.rows(
        &format!(
            "MATCH (b:Binning)-[:BINNED]->(l:Lot), {LOT_INGREDIENT}
             WHERE b.date >= date($from) AND b.date <= date($to)
             RETURN l.id AS lot, coalesce(l.name, i.name) AS name, l.kind AS kind, toString(b.date) AS date,
                    b.servings AS servings, round(b.dollars, 2) AS dollars
             ORDER BY date, dollars DESC, lot"
        ),
        json!({"from": monday, "to": sunday}),
    )?;
    let binned_lots = binned_items.iter().map(|r| text(r, "lot")).collect::<std::collections::BTreeSet<_>>().len();
    let premium: f64 = trips.iter().filter_map(|t| t["premium_total"].as_f64()).sum();
    Ok(json!({
        "week": monday,
        "mode": mode,
        "trips": trips,
        "groceries": cents(dollars("groceries")),
        "premium_groceries": cents(premium),
        "eat_out": cents(dollars("eat_out")),
        "cooked": cents(dollars("cooked")),
        "binned": cents(dollars("binned")),
        "binned_lots": binned_lots,
        "binned_items": binned_items,
        "meals": meals,
        "eaten": cooking,
        "fallbacks": fallbacks,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kitchen_with;

    const MONDAY: &str = "2026-12-07";

    fn run(trips: usize, modes: Option<&str>, weeks: i64) -> (Store, Json) {
        let mut store = kitchen_with(&[]);
        let answer = simulate(&mut store, &Options { start: MONDAY, weeks, seed: 7, trips, modes }).unwrap();
        (store, answer)
    }

    fn count(store: &mut Store, cypher: &str) -> i64 {
        store.scalar(cypher, Json::Null).unwrap().as_i64().unwrap()
    }

    #[test]
    fn two_weeks_are_the_same_every_run_and_no_meal_eats_spoiled_food() {
        let (mut store, a) = run(2, None, 2);
        let (_, b) = run(2, None, 2);
        assert_eq!(a, b, "one seed, one run");
        assert_eq!(a["modes"], json!(MODE_CYCLE));
        let weeks = a["weeks"].as_array().unwrap();
        assert_eq!(weeks.len(), 2);
        assert_eq!((weeks[0]["mode"].as_str(), weeks[1]["mode"].as_str()), (Some("economical"), Some("home")));
        // Week 1: the first day (empty kitchen), Tuesday, Saturday.
        let kinds: Vec<&str> = weeks[0]["trips"].as_array().unwrap().iter().map(|t| t["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["pcsv", "pcsv", "weekend"]);
        assert!(weeks.iter().all(|w| w["premium_groceries"].as_f64() > w["groceries"].as_f64()));
        assert_eq!(weeks[0]["meals"]["out"], Json::Null, "an economical week plans no meal out: {}", weeks[0]["meals"]);
        assert!(weeks[1]["meals"]["out"].as_i64().unwrap() >= 1, "a home week eats out once");
        let eaten: i64 = weeks.iter().map(|w| w["meals"]["eaten"].as_i64().unwrap_or(0) + w["meals"]["out"].as_i64().unwrap_or(0)).sum();
        assert_eq!(eaten, 28, "two meals a day for two weeks");
        assert!(count(&mut store, "MATCH (m:Meal {status: 'planned'}) WHERE m.date < date('2026-12-21') RETURN count(m)") == 0);
        assert_eq!(count(&mut store, "MATCH (:Person)-[:RATED]->(m:Meal) RETURN count(m)"), 28, "every meal is rated");
        assert!(count(&mut store, "MATCH (:Meal)-[:LEFT]->(l:Lot) RETURN count(l)") > 0, "leftovers are kept");
        // No leftover has more servings than any of its source ingredients gave it.
        let over = count(
            &mut store,
            "MATCH (l:Lot {kind: 'leftover'})-[f:MADE_FROM]->(s:Lot)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
             WITH l, i, sum(f.servings) AS gave
             WITH l, min(gave) AS least WHERE l.servings > least + 1e-9
             RETURN count(l)",
        );
        assert_eq!(over, 0);
        // Each bought trip keeps where its lines go and what it left unmet; a weekend trip its overlap.
        let trips: Vec<&Json> = weeks.iter().flat_map(|w| w["trips"].as_array().unwrap()).collect();
        assert!(trips.iter().all(|t| t["unmet"].is_array() && t["lines"].as_array().unwrap().iter().all(|l| l["keep_in"].is_string())));
        assert!(trips.iter().filter(|t| t["kind"] == "weekend").all(|t| t["overlap"].is_array() && t["fun_only"].is_array()));
        // Only planned meals hold reservations.
        assert_eq!(count(&mut store, "MATCH (m:Meal)-[:PLANS_TO_USE]->() WHERE m.status <> 'planned' RETURN count(m)"), 0);

        // No meal used a lot after its use-by, or before it existed.
        let spoiled = count(&mut store, "MATCH (m:Meal)-[:USED]->(l:Lot) WHERE m.date > l.use_by RETURN count(*)");
        assert_eq!(spoiled, 0);
        let early = count(&mut store, "MATCH (m:Meal)-[:USED]->(l:Lot) WHERE m.date < coalesce(l.bought, l.made) RETURN count(*)");
        assert_eq!(early, 0);
        // What was binned had expired; nothing expired is left unbinned before the last day.
        assert!(count(&mut store, "MATCH (b:Binning) RETURN count(b)") > 0);
        assert_eq!(count(&mut store, "MATCH (b:Binning)-[:BINNED]->(l:Lot) WHERE b.date <= l.use_by RETURN count(b)"), 0);
        assert_eq!(count(&mut store, "MATCH (l:Lot) WHERE l.servings_left > 0 AND l.use_by < date('2026-12-20') RETURN count(l)"), 0);

        // Follow the dollar: what the trips paid is what was eaten, binned or is still in stock.
        let paid = store.scalar("MATCH (:Trip)-[b:BOUGHT]->() RETURN sum(b.price)", Json::Null).unwrap().as_f64().unwrap();
        let home = store.scalar("MATCH (m:Meal {status: 'eaten'}) RETURN sum(m.cost)", Json::Null).unwrap().as_f64().unwrap();
        let binned = store.scalar("MATCH (l:Lot) WHERE l.binned > 0 RETURN sum(l.binned * l.cost / l.servings)", Json::Null).unwrap().as_f64().unwrap();
        // Stock counts leftovers too: their dollars left their sources' stock when they were made.
        let stock = store.scalar("MATCH (l:Lot) RETURN sum(l.servings_left * l.cost / l.servings)", Json::Null).unwrap().as_f64().unwrap();
        assert!((paid - (home + binned + stock)).abs() < 1e-6, "{paid} vs {home} + {binned} + {stock}");
    }

    #[test]
    fn the_seed_skips_meals_and_makes_busy_days() {
        // The draws are fixed by the seed and the key, and come near their chances.
        let days: Vec<String> = (0..2000).map(|k| format!("day {k}")).collect();
        let rate = |f: &dyn Fn(&str) -> bool| days.iter().filter(|d| f(d)).count() as f64 / days.len() as f64;
        assert!((rate(&|d| skips(42, d, "dinner")) - SKIP_CHANCE).abs() < 0.03);
        assert!((rate(&|d| busy(42, d)) - BUSY_CHANCE).abs() < 0.03);
        assert_eq!(rate(&|d| busy(42, d)), rate(&|d| busy(42, d)));
        assert_ne!(days.iter().map(|d| busy(42, d)).collect::<Vec<_>>(), days.iter().map(|d| busy(1, d)).collect::<Vec<_>>());

        // Two weeks with seed 7: each skipped or rushed dish is listed with its reason.
        let (mut store, a) = run(2, Some("home"), 2);
        let fallbacks: Vec<&Json> = a["weeks"].as_array().unwrap().iter().flat_map(|w| w["fallbacks"].as_array().unwrap()).collect();
        let eaten = |how: &str| a["weeks"].as_array().unwrap().iter().map(|w| w["eaten"][how].as_i64().unwrap_or(0)).sum::<i64>();
        let reasons = |r: &str| fallbacks.iter().filter(|f| f["reason"] == r).count() as i64;
        assert!(eaten("skipped") > 0, "{a}");
        assert_eq!(reasons("skipped"), eaten("skipped"));
        assert_eq!(reasons("busy"), eaten("busy") + fallbacks.iter().filter(|f| f["reason"] == "busy" && f["how"] == "out_instead").count() as i64);
        // A skipped dish is cancelled and an unplanned meal out takes its time.
        let skipped = fallbacks.iter().find(|f| f["reason"] == "skipped").unwrap();
        let rows = store
            .rows(
                "MATCH (p:Meal {id: $p}), (o:Meal {id: $o}) RETURN p.status AS planned, o.status AS instead, o.date = p.date AND o.time = p.time AS same_time",
                json!({"p": skipped["meal"], "o": skipped["eaten_instead"]}),
            )
            .unwrap();
        assert_eq!(rows[0]["planned"], "cancelled");
        assert_eq!(rows[0]["instead"], "out");
        assert_eq!(rows[0]["same_time"], true);
    }

    #[test]
    fn a_planned_dish_is_cooked_from_the_lots_reserved_for_it() {
        // A chickpea wrap for three: three servings of each need. A pack of
        // chickpeas or of cucumbers holds two.
        let mut store = kitchen_with(&[
            ("canned chickpeas", MONDAY), // lot-1
            ("flour tortillas", MONDAY),  // lot-2, 5
            ("greek yogurt", MONDAY),     // lot-3, 8
            ("cucumbers", MONDAY),        // lot-4
            ("canned chickpeas", MONDAY), // lot-5
        ]);
        let meal = plan::add(&mut store, "chickpea wrap", MONDAY, None).unwrap();
        let id = meal["meal"].as_str().unwrap();
        let ids = |takes: Vec<(String, f64)>| takes.into_iter().map(|(lot, _)| lot).collect::<Vec<_>>();
        shop::reserve(&mut store, MONDAY).unwrap();
        assert_eq!(ids(reserved_lots(&mut store, id, MONDAY).unwrap().unwrap()), ["lot-2", "lot-1", "lot-3", "lot-4"], "one of each for one");
        profile::set(&mut store, &profile::Answers { household: Some(3), ..Default::default() }).unwrap();
        shop::reserve(&mut store, MONDAY).unwrap();
        let short = reserved_lots(&mut store, id, MONDAY).unwrap().unwrap_err();
        assert_eq!(short, [json!({"slot": "vegetable", "need": "cucumbers", "servings": 1.0})], "one pack of cucumbers holds 2 of the 3");
        kitchen::add(&mut store, kitchen::NewLot { ingredient: "cucumbers", date: Some(MONDAY), ..Default::default() }).unwrap(); // lot-6
        shop::reserve(&mut store, MONDAY).unwrap();
        let takes = reserved_lots(&mut store, id, MONDAY).unwrap().unwrap();
        assert!(takes.iter().all(|(_, s)| *s > 0.0));
        let lots = ids(takes);
        assert_eq!(lots, ["lot-2", "lot-1", "lot-5", "lot-3", "lot-4", "lot-6"]);
        let eaten = meals::ate_planned(&mut store, id, &lots, MONDAY, None, None, None, false).unwrap();
        let mut by_slot: BTreeMap<String, f64> = BTreeMap::new();
        for u in eaten["used"].as_array().unwrap() {
            *by_slot.entry(text(u.as_object().unwrap(), "slot")).or_default() += u["servings"].as_f64().unwrap();
        }
        assert!(by_slot.values().all(|s| (*s - 3.0).abs() < EPS), "three servings of each need: {by_slot:?}");
    }

    #[test]
    fn one_trip_shops_once_a_week_and_an_out_week_buys_nothing() {
        let (mut store, one) = run(1, Some("home,out"), 2);
        assert_eq!(one["shop_days"], json!(["tue"]));
        let weeks = one["weeks"].as_array().unwrap();
        let dates: Vec<&str> = weeks[0]["trips"].as_array().unwrap().iter().map(|t| t["date"].as_str().unwrap()).collect();
        assert_eq!(dates, ["2026-12-07", "2026-12-08"], "the first day, then Tuesday for the week");
        assert_eq!(weeks[1]["mode"], "out");
        assert_eq!(weeks[1]["trips"], json!([]), "every meal out: nothing to buy");
        assert_eq!(weeks[1]["meals"]["out"], json!(14));
        let (profile, saved) = profile::get(&mut store).unwrap();
        assert!(saved);
        assert_eq!(profile.shop_days, ["tue"]);

        // A run needs a fresh store, a Monday, 1 or 2 trips and known modes.
        let again = simulate(&mut store, &Options { start: MONDAY, weeks: 1, seed: 7, trips: 1, modes: None });
        assert_eq!(again.unwrap_err().code(), "INVALID_INPUT");
        let mut fresh = kitchen_with(&[]);
        for (o, fix) in [
            (Options { start: "2026-12-08", weeks: 1, seed: 1, trips: 2, modes: None }, "2026-12-07"),
            (Options { start: MONDAY, weeks: 1, seed: 1, trips: 3, modes: None }, "--trips"),
            (Options { start: MONDAY, weeks: 0, seed: 1, trips: 2, modes: None }, "--weeks"),
            (Options { start: MONDAY, weeks: 1, seed: 1, trips: 2, modes: Some("lazy") }, "economical"),
        ] {
            let err = simulate(&mut fresh, &o).unwrap_err();
            assert!(err.fix().contains(fix), "{o:?}: {}", err.fix());
        }
        assert_eq!(count(&mut fresh, "MATCH (n) WHERE n:Lot OR n:Meal OR n:Trip RETURN count(n)"), 0, "a refused run writes nothing");
    }
}
