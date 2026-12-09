//! The simulator: drop a person into an empty kitchen ("airdropped") and run
//! the clock forward day by day, with real dates, so the graph fills the way
//! it would in a real kitchen.
//!
//! Each day, in order:
//!
//! 1. Bin what expired: every lot with servings left whose use-by date is
//!    before the day.
//! 2. Plan: on each Monday, the week is planned (`plan week`) in its mode if
//!    it is not yet, and so is the next week. Every run plans at the same
//!    moments, whatever its shop days. Modes cycle economical, home, out,
//!    premium unless given.
//! 3. Shop: on the first day (the kitchen is empty) and on each shop day,
//!    buy the list: `shop weekend` on a Saturday or Sunday, `shop pcsv` on
//!    any other day. Every Saturday runs `shop weekend`, buying only on a
//!    shop day, so a busy weekend day loses its high-effort dish the same
//!    way whatever the shop days. A planned meal a bought list marks
//!    `unstocked` is cancelled that day (`plan cancel`) and is a miss: at
//!    its time the person eats the first suggestion, or eats out.
//! 4. Thaw: every bought Freezer lot that a planned meal of today or
//!    tomorrow holds (`PLANS_TO_USE`) moves to the Fridge.
//!    After the day's binning, planning, shopping and thawing, and after
//!    each meal, the reservations are rewritten (`shop::reserve`).
//! 5. Eat each planned meal of the day, in time order. A meal out costs a
//!    plausible price for its time of day. A planned dish is cooked from the
//!    lots reserved for it (`PLANS_TO_USE`). When they leave a need short,
//!    the person first swaps each short need for the best lot `pvsc swap`
//!    offers (`SWAP`) and cooks it as planned; when a need is still short,
//!    the planned meal is cancelled and is a miss: the person eats what
//!    `suggest` offers, or eats out when nothing is in stock. A high-effort
//!    dish keeps a leftover (its own, like ramen's pork broth, else one
//!    serving per person of what its protein and carb lots have left). In
//!    an economical week a cooked meal keeps a leftover only of what is left
//!    in its lots due within 2 days. In any week, a meal that eats from a
//!    leftover keeps its rest in its own leftover when the rest would spoil
//!    within the days a new Fridge leftover keeps: a leftover made from a
//!    leftover. Seasonings never make a leftover. Two rules drawn from the
//!    seed change what happens: each planned home dish is skipped with
//!    chance `SKIP_CHANCE` (cancelled; the person eats out, unplanned), and
//!    each day is busy with chance `BUSY_CHANCE` (a planned dish longer than
//!    the profile's minutes is cancelled and the first suggestion eaten).
//!    Each week says why a planned dish was not eaten as planned
//!    (`fallbacks`, with its `reason`: uncovered, unstocked, skipped or busy).
//! 6. Rate each meal: the person has a hidden taste for every ingredient,
//!    drawn from the seed, and rates a meal around the mean taste of what it
//!    used, with a little noise. Those ratings feed `suggest` and the lists.
//!    Two more rules learn from the meals: an ingredient the person
//!    secretly dislikes (taste at or below `DISLIKE_TASTE`) that was in
//!    `DISLIKE_MEALS` home meals rated 2 or less is disliked (`DISLIKES`),
//!    and a sauce ingredient used in `BORED_REPEATS` of the last
//!    `BORED_RECENT` home meals is skipped for `BORED_DAYS` days
//!    (`BORED_OF`).
//!
//! One seed gives one run: the same skips and busy days, the same lists, the
//! same ratings.
//! The simulator eats what the planner offers and makes up its ratings, so
//! what it finds follows from these rules.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::kitchen::{self, LOT_INGREDIENT, cents};
use crate::learning::{self, MEAL_INGREDIENTS};
use crate::meals::{self, LEFTOVER_SLOTS, Leftover, Shortfall};
use crate::plan::{self, WEEK_MODES};
use crate::profile::{self, DAYS};
use crate::shop::ListMode;
use crate::store::{Row, Store};
use crate::{shop, spending, suggest, swap};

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

/// An ingredient whose hidden taste (-1 to 1) is at or below this, the
/// bottom quarter of the range, is one the person secretly dislikes.
pub const DISLIKE_TASTE: f64 = -0.5;

/// A secretly disliked ingredient is disliked (`DISLIKES`) once this many
/// home meals that used it were rated 2 or less.
pub const DISLIKE_MEALS: i64 = 2;

/// A sauce ingredient used in `BORED_REPEATS` of the last `BORED_RECENT`
/// home meals (the one just eaten included) is skipped for `BORED_DAYS`
/// days from that day (`BORED_OF`).
pub const BORED_RECENT: usize = 4;
/// See `BORED_RECENT`: the repeats that make a sauce ingredient boring.
pub const BORED_REPEATS: usize = 3;
/// See `BORED_RECENT`: the days a boring sauce ingredient is skipped.
pub const BORED_DAYS: i64 = 7;

/// The days `end_stock` counts as due soon after the last day.
pub const END_SOON_DAYS: i64 = 7;

const EPS: f64 = 1e-9;

/// The days a new leftover keeps in the Fridge.
const FRIDGE_DAYS: i64 = meals::LEFTOVER_DAYS[0].1;

/// What to simulate.
#[derive(Debug, Clone)]
// An options struct the CLI (main.rs, its own crate) builds with a struct
// literal, which #[non_exhaustive] forbids from another crate.
// ast-grep-ignore: non-exhaustive-pub-struct
pub struct Options<'input> {
    /// The first day, a Monday, `YYYY-MM-DD`.
    pub start: &'input str,
    pub weeks: i64,
    pub seed: u64,
    /// The shop days, comma-separated (`tue,sat`); the profile's when absent.
    pub shop_days: Option<&'input str>,
    /// Week modes, comma-separated, cycled; `MODE_CYCLE` when absent.
    pub modes: Option<&'input str>,
}

/// A small seeded generator (splitmix64): the same seed, the same run.
struct Rng(u64);

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl Rng {
    /// A number from 0 (included) to 1 (excluded).
    fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        (mix(self.0) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A number from 0 (included) to 1 (excluded), fixed by the seed and the key:
/// the same draw however many others came before it.
fn draw(seed: u64, key: &str) -> f64 {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    });
    let z = mix(hash ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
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
        return Err(Error::invalid(
            format!("weeks {} is outside 1 to {MAX_WEEKS}", o.weeks),
            format!("Pass --weeks from 1 to {MAX_WEEKS}."),
        ));
    }
    if o.shop_days
        .is_some_and(|d| d.split(',').all(|s| s.trim().is_empty()))
    {
        return Err(Error::invalid(
            "--shop-days names no day",
            "Pass at least one shop day, like --shop-days=tue,sat or --shop-days=sat.",
        ));
    }
    let known: Vec<&str> = WEEK_MODES.iter().map(|(m, _)| *m).collect();
    let modes: Vec<String> = match o.modes {
        Some(list) => list
            .split(',')
            .map(|m| m.trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .collect(),
        None => MODE_CYCLE.iter().map(|m| m.to_string()).collect(),
    };
    if modes.is_empty() {
        return Err(Error::invalid(
            "--modes names no mode",
            format!(
                "Pass --modes as a comma-separated list of {}.",
                known.join(", ")
            ),
        ));
    }
    if let Some(bad) = modes.iter().find(|m| !known.contains(&m.as_str())) {
        return Err(Error::invalid(
            format!("unknown week mode {bad:?}"),
            format!("Use modes from {}.", known.join(", ")),
        ));
    }
    Ok(modes)
}

/// What one simulated week gathers as it runs.
#[derive(Default)]
struct Week {
    /// The day `plan week` planned it.
    planned_on: Option<String>,
    trips: Vec<Json>,
    eaten: BTreeMap<&'static str, i64>,
    fallbacks: Vec<Json>,
    missed: i64,
    missed_cost: f64,
    unmet_needs: i64,
    /// The weekend list's changes to the plan (busy weekend days).
    plan_changes: Vec<Json>,
    thawed: Vec<String>,
    swaps: Vec<Json>,
    learned: Vec<Json>,
}

impl Week {
    /// A planned meal the person could not eat as planned for want of
    /// stock, and what the meal eaten instead cost.
    fn miss(&mut self, cost: f64) {
        self.missed += 1;
        self.missed_cost += cost;
    }
}

/// The simulated person, and what they remember from day to day.
struct Sim {
    seed: u64,
    rng: Rng,
    w: profile::Weights,
    shop_days: Vec<String>,
    /// The meals a bought list could not stock, cancelled on the trip day,
    /// by `(date, time)`: the list's entry for each.
    unstocked: BTreeMap<(String, String), Json>,
    disliked: BTreeSet<String>,
    /// Sauce ingredient -> the last day the person is bored of it.
    bored_until: BTreeMap<String, String>,
    /// The sauce ingredients of the latest home meals, oldest first.
    recent_sauces: VecDeque<BTreeSet<String>>,
}

impl Sim {
    fn try_new(store: &mut Store, seed: u64) -> Result<Sim> {
        let (profile, _) = profile::get(store)?;
        Ok(Sim {
            seed,
            rng: Rng(seed),
            w: profile.weights(),
            shop_days: profile.shop_days,
            unstocked: BTreeMap::new(),
            disliked: BTreeSet::new(),
            bored_until: BTreeMap::new(),
            recent_sauces: VecDeque::new(),
        })
    }

    /// The day's list: on the first day and on a shop day, bought (`shop
    /// weekend` on a Saturday or Sunday, `shop pcsv` otherwise); on a
    /// Saturday that is not a shop day, `shop weekend` only for its plan
    /// changes. Each meal a bought list cannot stock is cancelled.
    fn shop(
        &mut self,
        store: &mut Store,
        day: &str,
        weekday: &str,
        first: bool,
        wk: &mut Week,
    ) -> Result<()> {
        let buy = first || self.shop_days.iter().any(|d| d == weekday);
        let list = match (weekday, buy) {
            ("sat", _) | ("sun", true) => shop::weekend(
                store,
                day,
                None,
                None,
                None,
                if buy {
                    ListMode::Buy
                } else {
                    ListMode::Preview
                },
            )?,
            (_, true) => shop::pcsv(store, day, None, ListMode::Buy)?,
            _ => return Ok(()),
        };
        wk.plan_changes
            .extend(list["changes"].as_array().cloned().unwrap_or_default());
        if !buy {
            return Ok(());
        }
        if !list["bought"].is_null() {
            wk.trips.push(trip_summary(&list));
        }
        wk.unmet_needs += list["unmet"].as_array().map_or(0, Vec::len) as i64;
        for u in list["unstocked"].as_array().into_iter().flatten() {
            plan::cancel(store, u["meal"].as_str().unwrap_or_default())?;
            let key = (
                u["date"].as_str().unwrap_or_default().to_string(),
                u["time"].as_str().unwrap_or_default().to_string(),
            );
            self.unstocked.insert(key, u.clone());
        }
        Ok(())
    }

    /// Eat what `day` has at `time`, if anything, and rate it; true when a
    /// meal was eaten. See the module's rules.
    fn eat(
        &mut self,
        store: &mut Store,
        day: &str,
        time: &str,
        mode: &str,
        wk: &mut Week,
    ) -> Result<bool> {
        let rows = store.rows(
            "MATCH (m:Meal {status: 'planned'}) WHERE m.date = date($d) AND m.time = $t
             OPTIONAL MATCH (m)-[:OF_DISH]->(d:Dish)
             RETURN m.id AS meal, coalesce(m.out, false) AS out, d.name AS dish, d.effort AS effort, d.leftover AS own,
                    d.minutes AS minutes",
            json!({"d": day, "t": time}),
        )?;
        let Some(planned) = rows.into_iter().next() else {
            // A meal a bought list could not stock: cancelled on the trip day.
            let Some(u) = self.unstocked.remove(&(day.to_string(), time.to_string())) else {
                return Ok(false);
            };
            let (eaten, how) = self.instead(store, day, time, None, false, mode)?;
            let cost = self.rate(store, &eaten, day, wk)?;
            *wk.eaten.entry(how).or_default() += 1;
            wk.miss(cost);
            let short: Vec<Json> = u["unmet"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|n| json!({"slot": n["slot"], "need": n["need"], "servings": n["servings"]}))
                .collect();
            wk.fallbacks.push(json!({
                "meal": u["meal"], "date": day, "time": time, "dish": u["dish"], "how": how, "reason": "unstocked",
                "uncovered": short, "eaten_instead": eaten["meal"],
            }));
            return Ok(true);
        };
        let id = text(&planned, "meal");
        let out = planned["out"] == true;
        // The seed's rules: a skipped home dish, or a long one on a busy day.
        let skipped = !out && skips(self.seed, day, time);
        let rushed = !out
            && !skipped
            && planned["minutes"].as_i64().unwrap_or(0) > self.w.max_minutes
            && busy(self.seed, day);
        let mut uncovered = Vec::new();
        let (eaten, how, reason) = if out {
            let cost = out_cost(&mut self.rng, time);
            (
                meals::ate_out_planned(store, &id, day, None, cost)?,
                "out",
                None,
            )
        } else if skipped {
            plan::cancel(store, &id)?;
            let cost = out_cost(&mut self.rng, time);
            (
                meals::ate_out(store, day, Some(time), cost)?,
                "skipped",
                Some("skipped"),
            )
        } else if rushed {
            let (eaten, how) = self.instead(store, day, time, Some(&id), true, mode)?;
            (eaten, how, Some("busy"))
        } else {
            let mut reserved = reserved_lots(store, &id, day)?;
            let mut swapped = Vec::new();
            if let Err(short) = &reserved {
                for need in short {
                    swapped.extend(try_swap(
                        store,
                        &id,
                        need["need"].as_str().unwrap_or_default(),
                        day,
                    )?);
                }
                if !swapped.is_empty() {
                    reserved = reserved_lots(store, &id, day)?;
                }
            }
            match reserved {
                Ok(takes) => {
                    let dish = text(&planned, "dish");
                    let lots: Vec<String> = takes.iter().map(|(lot, _)| lot.clone()).collect();
                    // A dish with its own leftover (ramen: pork broth) keeps that one.
                    let sources = if planned["own"].is_null() {
                        leftover_sources(store, &takes, day, &text(&planned, "effort"), mode)?
                    } else {
                        Vec::new()
                    };
                    let name = format!("{dish} leftovers");
                    let leftover = (!sources.is_empty()).then(|| Leftover {
                        name: &name,
                        servings: self.w.servings,
                        made_from: Some(sources),
                        ..Default::default()
                    });
                    let eaten = meals::ate_planned(
                        store,
                        &id,
                        &lots,
                        day,
                        None,
                        None,
                        leftover.as_ref(),
                        Shortfall::Refuse,
                    )?;
                    let how = if swapped.is_empty() {
                        "as_planned"
                    } else {
                        "swapped"
                    };
                    wk.swaps.extend(swapped);
                    (eaten, how, None)
                }
                Err(short) => {
                    uncovered = short;
                    let (eaten, how) = self.instead(store, day, time, Some(&id), false, mode)?;
                    (eaten, how, Some("uncovered"))
                }
            }
        };
        let cost = self.rate(store, &eaten, day, wk)?;
        *wk.eaten.entry(how).or_default() += 1;
        if let Some(reason) = reason {
            if reason == "uncovered" {
                wk.miss(cost);
            }
            wk.fallbacks.push(json!({
                "meal": id, "date": day, "time": time, "dish": planned["dish"], "how": how, "reason": reason,
                "uncovered": uncovered, "eaten_instead": eaten["meal"],
            }));
        }
        Ok(true)
    }

    /// Eat the first suggestion at `time`, or out when nothing is in stock,
    /// cancelling the `planned` meal first. How: `busy` (the suggestion on a
    /// busy day), `from_suggest` or `out_instead`.
    fn instead(
        &mut self,
        store: &mut Store,
        day: &str,
        time: &str,
        planned: Option<&str>,
        rushed: bool,
        mode: &str,
    ) -> Result<(Row, &'static str)> {
        match suggest::suggest(store, day, 1) {
            Ok(offer) => {
                let meal = &offer["meals"][0];
                let lots: Vec<String> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
                    .iter()
                    .filter_map(|slot| meal[*slot]["lot"].as_str().map(str::to_string))
                    .collect();
                if let Some(id) = planned {
                    plan::cancel(store, id)?;
                }
                // A meal with no dish takes the household's servings of each lot, or what it has.
                let takes: Vec<(String, f64)> = lots
                    .iter()
                    .map(|lot| (lot.clone(), self.w.servings))
                    .collect();
                let sources = leftover_sources(store, &takes, day, "low", mode)?;
                let name = format!("{} leftovers", meal["dish"].as_str().unwrap_or("pcsv meal"));
                let leftover = (!sources.is_empty()).then(|| Leftover {
                    name: &name,
                    servings: self.w.servings,
                    made_from: Some(sources),
                    ..Default::default()
                });
                let prep = meal["vegetable"]["prep"].as_str();
                let eaten = meals::ate(store, &lots, day, Some(time), prep, leftover.as_ref())?;
                Ok((eaten, if rushed { "busy" } else { "from_suggest" }))
            }
            Err(Error::NotFound { kind: "meal", .. }) => {
                let cost = out_cost(&mut self.rng, time);
                let eaten = match planned {
                    Some(id) => meals::ate_out_planned(store, id, day, None, cost)?,
                    None => meals::ate_out(store, day, Some(time), cost)?,
                };
                Ok((eaten, "out_instead"))
            }
            Err(e) => Err(e),
        }
    }

    /// Rate the meal just eaten and, for a home meal, apply the dislike and
    /// bored-of rules. Answers what the meal cost.
    fn rate(&mut self, store: &mut Store, eaten: &Row, day: &str, wk: &mut Week) -> Result<f64> {
        let meal = text(eaten, "meal");
        let cost = store
            .scalar(
                "MATCH (m:Meal {id: $id}) RETURN m.cost",
                json!({"id": meal}),
            )?
            .as_f64()
            .unwrap_or(0.0);
        if eaten["status"] == "out" {
            let score = 3 + (self.rng.unit() < 0.5) as i64;
            learning::rate(store, &meal, score)?;
            return Ok(cost);
        }
        let used = store.rows(
            &format!("MATCH (m:Meal {{id: $id}}) MATCH {MEAL_INGREDIENTS} RETURN DISTINCT i.name AS name, i.slot AS slot ORDER BY name"),
            json!({"id": meal}),
        )?;
        let names: Vec<String> = used.iter().map(|r| text(r, "name")).collect();
        let mean = if names.is_empty() {
            0.0
        } else {
            names.iter().map(|n| taste(self.seed, n)).sum::<f64>() / names.len() as f64
        };
        let score = ((3.0 + 2.0 * mean + self.rng.unit() - 0.5).round() as i64).clamp(1, 5);
        learning::rate(store, &meal, score)?;

        // DISLIKES: a secretly disliked ingredient in enough poorly rated home meals.
        let suspects: Vec<&String> = names
            .iter()
            .filter(|n| taste(self.seed, n) <= DISLIKE_TASTE && !self.disliked.contains(*n))
            .collect();
        for name in suspects {
            let poor = store.scalar(
                &format!(
                    "MATCH (:Person)-[r:RATED]->(m:Meal {{status: 'eaten'}}) WHERE r.score <= 2
                     MATCH {MEAL_INGREDIENTS} WHERE i.name = $name
                     RETURN count(DISTINCT m)"
                ),
                json!({"name": name}),
            )?;
            let poor = poor.as_i64().unwrap_or(0);
            if poor >= DISLIKE_MEALS {
                learning::dislike(store, name)?;
                self.disliked.insert(name.clone());
                wk.learned.push(json!({"rule": "dislike", "date": day, "ingredient": name, "taste": (taste(self.seed, name) * 100.0).round() / 100.0, "poor_meals": poor}));
            }
        }

        // BORED_OF: a sauce ingredient in most of the latest home meals.
        let sauces: BTreeSet<String> = used
            .iter()
            .filter(|r| r["slot"] == "sauce")
            .map(|r| text(r, "name"))
            .collect();
        self.recent_sauces.push_back(sauces.clone());
        while self.recent_sauces.len() > BORED_RECENT {
            self.recent_sauces.pop_front();
        }
        for name in &sauces {
            let repeats = self
                .recent_sauces
                .iter()
                .filter(|s| s.contains(name))
                .count();
            let bored = self
                .bored_until
                .get(name)
                .is_some_and(|until| until.as_str() >= day);
            if repeats >= BORED_REPEATS && !bored {
                let row = learning::bored(store, name, day, BORED_DAYS)?;
                self.bored_until.insert(name.clone(), text(&row, "until"));
                wk.learned.push(json!({"rule": "bored", "date": day, "ingredient": name, "until": row["until"], "of_last_meals": repeats}));
            }
        }
        Ok(cost)
    }
}

/// Swap the short `need` of the planned `meal` for the best lot `pvsc swap`
/// offers, if one fits: the swap, else nothing.
fn try_swap(store: &mut Store, meal: &str, need: &str, day: &str) -> Result<Option<Json>> {
    let found = match swap::candidates(store, meal, need) {
        Ok(found) => found,
        Err(Error::Invalid { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(best) = found["candidates"]
        .as_array()
        .and_then(|c| c.first())
        .cloned()
    else {
        return Ok(None);
    };
    let lot = best["lot"].as_str().unwrap_or_default();
    match swap::swap(store, meal, need, lot, day) {
        Ok(_) => Ok(Some(
            json!({"meal": meal, "date": day, "need": found["need"], "lot": lot, "name": best["name"]}),
        )),
        // The allocation could not give it the lot: undo the swap.
        Err(Error::Invalid { .. }) => {
            store.run(
                "MATCH (:Meal {id: $id})-[s:SWAP {need: $need}]->(:Lot) DELETE s",
                json!({"id": meal, "need": found["need"]}),
            )?;
            shop::reserve(store, day)?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Run the simulation into `store`, which must hold the catalogue, the
/// pairings and the dishes, and no kitchen yet.
pub fn simulate(store: &mut Store, o: &Options) -> Result<Json> {
    let modes = check(o)?;
    let start = kitchen::date_or_today(store, Some(o.start))?;
    if store.scalar("RETURN date($d).dayOfWeek", json!({"d": start}))? != json!(1) {
        let monday = store.scalar(
            "RETURN toString(date.truncate('week', date($d)))",
            json!({"d": start}),
        )?;
        return Err(Error::invalid(
            format!("{start} is not a Monday"),
            format!(
                "Start the simulation on a Monday, like --start={}.",
                monday.as_str().unwrap_or_default()
            ),
        ));
    }
    if store.scalar("MATCH (d:Dish) RETURN count(d)", Json::Null)? == json!(0) {
        return Err(Error::invalid(
            "the store has no dishes",
            "Load the catalogue, pairings and dishes with `pvsc catalog load` first.",
        ));
    }
    let used = store.scalar(
        "MATCH (n) WHERE n:Lot OR n:Meal OR n:Trip RETURN count(n)",
        Json::Null,
    )?;
    if used != json!(0) {
        return Err(Error::invalid(
            "the store already has a kitchen: lots, meals or trips",
            "Simulate into a fresh store: pass --db=<new path>.",
        ));
    }

    // The profile: the saved one or the defaults, with the shop days given.
    let (mut profile, _) = profile::get(store)?;
    if let Some(days) = o.shop_days {
        profile = profile::set(
            store,
            &profile::Answers {
                shop_days: Some(days),
                ..Default::default()
            },
        )?;
    }
    if profile.shop_days.is_empty() {
        return Err(Error::invalid(
            "the profile has no shop days",
            "Pass --shop-days, like --shop-days=tue,sat.",
        ));
    }
    let times = plan::times(profile.meals_per_day);

    let days = (o.weeks * 7) as usize;
    let dates: Vec<String> = store
        .rows(
            "UNWIND range(0, $n) AS k RETURN toString(date($start) + duration({days: k})) AS d",
            json!({"start": start, "n": days}),
        )?
        .iter()
        .map(|r| text(r, "d"))
        .collect();
    let last = dates[days - 1].clone();
    let mondays: Vec<String> = (0..o.weeks as usize)
        .map(|k| dates[k * 7].clone())
        .collect();
    let mode_of = |week: usize| modes[week % modes.len()].clone();

    let mut sim = Sim::try_new(store, o.seed)?;
    let mut weeks: Vec<Week> = (0..mondays.len()).map(|_| Week::default()).collect();

    for (k, day) in dates[..days].iter().enumerate() {
        let (n, weekday) = (k / 7, DAYS[k % 7]);
        bin_expired(store, day)?;
        if weekday == "mon" {
            for m in [n, n + 1] {
                if m < weeks.len() && weeks[m].planned_on.is_none() {
                    plan::week(store, &mondays[m], Some(&mode_of(m)))?;
                    weeks[m].planned_on = Some(day.clone());
                }
            }
        }
        sim.shop(store, day, weekday, k == 0, &mut weeks[n])?;
        // The day's binning, planning and shopping move the reservations.
        shop::reserve(store, day)?;
        let thawed = thaw(store, day)?;
        if !thawed.is_empty() {
            shop::reserve(store, day)?;
            weeks[n].thawed.extend(thawed);
        }
        for time in times {
            if sim.eat(store, day, time, &mode_of(n), &mut weeks[n])? {
                shop::reserve(store, day)?;
            }
        }
    }

    let mut summaries = Vec::new();
    for (n, monday) in mondays.iter().enumerate() {
        let sunday = &dates[n * 7 + 6];
        summaries.push(week_summary(store, monday, sunday, &mode_of(n), &weeks[n])?);
    }
    let money = spending::log(store, Some(&start), Some(&last))?["totals"].clone();
    let dollars = |k: &str| money[k].as_f64().unwrap_or(0.0);
    let count = |f: fn(&Week) -> usize| weeks.iter().map(f).sum::<usize>();
    let mut reasons: BTreeMap<String, i64> = BTreeMap::new();
    let fallbacks = weeks.iter().flat_map(|w| &w.fallbacks);
    for f in fallbacks {
        *reasons
            .entry(f["reason"].as_str().unwrap_or_default().to_string())
            .or_default() += 1;
    }
    let rule_count = |rule: &str| {
        weeks
            .iter()
            .flat_map(|w| &w.learned)
            .filter(|l| l["rule"] == rule)
            .count()
    };
    let (stock, past_due) = end_stock(store, &last)?;
    let totals = json!({
        "trips": count(|w| w.trips.len()),
        "groceries": dollars("groceries"),
        "premium_groceries": cents(summaries.iter().map(|w| w["premium_groceries"].as_f64().unwrap_or(0.0)).sum()),
        "eat_out": dollars("eat_out"), "cooked": dollars("cooked"), "binned": dollars("binned"),
        "spent": dollars("spent"),
        "binned_per_week": cents(dollars("binned") / weeks.len() as f64),
        "missed": weeks.iter().map(|w| w.missed).sum::<i64>(),
        "missed_cost": cents(weeks.iter().map(|w| w.missed_cost).sum()),
        "unmet_needs": weeks.iter().map(|w| w.unmet_needs).sum::<i64>(),
        "end_stock": stock,
        "past_due_not_binned": past_due,
        "fallbacks": reasons,
        "swaps": count(|w| w.swaps.len()),
        "dislikes": rule_count("dislike"),
        "bored": rule_count("bored"),
        "thawed": count(|w| w.thawed.len()),
        "plan_changes": count(|w| w.plan_changes.len()),
    });
    Ok(json!({
        "start": start,
        "end": last,
        "weeks_simulated": o.weeks,
        "seed": o.seed,
        "shop_days": sim.shop_days,
        "modes": modes,
        "profile": profile.to_json(),
        "weeks": summaries,
        "totals": totals,
        "rules": {
            "day": "bin what expired; on a Monday plan the week if it is not yet planned, and the next week; shop (the first day and each shop day); thaw; eat each planned meal in time order; rate it",
            "plan": "every run plans at the same moments whatever its shop days: each Monday plans its own week (when not yet planned) and the next one, within the run",
            "shop": "the first day (the kitchen starts empty) and each shop day buy a list: the weekend list on a Saturday or Sunday, the PCSV list on any other day; every Saturday runs the weekend list, buying only on a shop day, so a busy weekend day loses its high-effort dish the same way in every run",
            "unstocked": "a planned meal a bought list marks unstocked (a need the trip cannot buy) is cancelled on the trip day; at its time the person eats the first suggestion, or eats out; it is a miss",
            "thaw": "each day, after binning and shopping, every bought Freezer lot that a planned meal of that day or the next holds (PLANS_TO_USE) moves to the Fridge, where it keeps its fridge days; a lot already eaten from thawed when it was opened",
            "cook": "a planned dish is cooked from the lots reserved for it (PLANS_TO_USE: one allocation of stock over every planned meal, the meals of an earlier trip first, then named needs, due first, rewritten after each day's binning, planning, shopping and thawing and after each meal), each need's servings per person times the household",
            "swap": "when the reservations leave a need short, the person asks `pvsc swap` for each short need and swaps in its best candidate (SWAP), then cooks the dish as planned (how: swapped); when a need is still short, the meal is cancelled and is a miss (reason uncovered): the person eats the first suggestion, or eats out when nothing is in stock",
            "missed": "a miss is a planned dish not eaten for want of stock (reason uncovered or unstocked); missed_cost is what the meals eaten instead cost (the suggested meal's servings, or the meal out); skipped and busy dishes are the person's choice, not misses",
            "leftovers": "a dish with its own leftover (ramen: pork broth) keeps it, made only from the ingredients the dish names for it; another high-effort dish keeps one serving per person of what its protein and carb lots have left; in an economical week a cooked meal keeps one only of what is left in its lots due within 2 days; in any week, a meal that eats from a leftover whose rest would spoil within the 4 days a new Fridge leftover keeps puts that rest in its own leftover (a leftover made from a leftover); seasoning lots never go into a leftover, and with nothing else left there is none",
            "fallbacks": "each week lists the planned dishes not eaten as planned (from_suggest, busy, skipped, out_instead): the meal, its dish, the reason (uncovered, unstocked, skipped or busy), the needs left short, and the meal eaten instead",
            "out": OUT_PRICES.iter().map(|(t, p)| json!({"time": t, "price": p})).collect::<Vec<_>>(),
            "out_spread": OUT_SPREAD,
            "rating": "3 + 2 x the mean hidden taste (-1 to 1, fixed by the seed) of the ingredients the meal used, plus noise of up to half a point, rounded to 1 to 5; a meal out rates 3 or 4",
            "dislike": format!("after rating a home meal, each of its ingredients whose hidden taste is at or below {DISLIKE_TASTE} (the bottom quarter) and that was in at least {DISLIKE_MEALS} home meals rated 2 or less is disliked (DISLIKES): the lists never buy it again"),
            "bored": format!("when a home meal uses a sauce ingredient that {BORED_REPEATS} of the last {BORED_RECENT} home meals used (this one included), the person is bored of it (BORED_OF) for {BORED_DAYS} days from that day"),
            "skip": format!("each planned home dish is skipped with chance {SKIP_CHANCE}, drawn from the seed, its day and its time: the planned meal is cancelled and the person eats out, unplanned, while the stock it held stays at home"),
            "busy": format!("each day is busy with chance {BUSY_CHANCE}, drawn from the seed and the day: a planned dish longer than the profile's minutes is cancelled and the person eats the first suggestion, which fits them"),
            "end_stock": format!("the dollars of the servings still in stock after the last day (cost / servings x servings left, leftovers included), in date then: due within {END_SOON_DAYS} days of the last day, and later; groceries = cooked + binned + end_stock + past_due_not_binned"),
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

/// Move to the Fridge every bought Freezer lot that a planned meal of `day`
/// or the next day holds. Answers the lots moved.
fn thaw(store: &mut Store, day: &str) -> Result<Vec<String>> {
    let rows = store.rows(
        "MATCH (m:Meal {status: 'planned'})-[:PLANS_TO_USE]->(l:Lot {kind: 'bought'})-[:IN]->(:Location {name: 'Freezer'}),
               (l)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
         WHERE m.date >= date($d) AND m.date <= date($d) + duration({days: 1})
           AND l.servings_left > 0 AND i.fridge_days IS NOT NULL
         RETURN DISTINCT l.id AS lot ORDER BY lot",
        json!({"d": day}),
    )?;
    let mut moved = Vec::new();
    for r in rows {
        let lot = text(&r, "lot");
        kitchen::move_lot(store, &lot, "Fridge", day)?;
        moved.push(lot);
    }
    Ok(moved)
}

/// The dollars still in stock after `last` (cost / servings x servings
/// left): `{due_within_7_days, later, total}` for the lots in date on
/// `last`, and apart the lots already past their use-by and not binned.
fn end_stock(store: &mut Store, last: &str) -> Result<(Json, f64)> {
    let rows = store.rows(
        "MATCH (l:Lot) WHERE l.servings_left > 0
         WITH l, l.servings_left * l.cost / l.servings AS dollars
         RETURN sum(CASE WHEN l.use_by < date($last) THEN dollars ELSE 0.0 END) AS past,
                sum(CASE WHEN l.use_by >= date($last) AND l.use_by <= date($last) + duration({days: $soon}) THEN dollars ELSE 0.0 END) AS soon,
                sum(CASE WHEN l.use_by > date($last) + duration({days: $soon}) THEN dollars ELSE 0.0 END) AS later",
        json!({"last": last, "soon": END_SOON_DAYS}),
    )?;
    let get = |k: &str| rows.first().and_then(|r| r[k].as_f64()).unwrap_or(0.0);
    Ok((
        json!({"due_within_7_days": cents(get("soon")), "later": cents(get("later")), "total": cents(get("soon") + get("later"))}),
        cents(get("past")),
    ))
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
    let Some((reserved, uncovered)) = held.get(meal) else {
        return Ok(Err(Vec::new()));
    };
    if !uncovered.is_empty() {
        return Ok(Err(uncovered.clone()));
    }
    let mut takes: Vec<(String, f64)> = Vec::new();
    for r in reserved {
        let (lot, servings) = (
            text(r.as_object().unwrap_or(&Row::new()), "lot"),
            r["servings"].as_f64().unwrap_or(0.0),
        );
        match takes.iter_mut().find(|(l, _)| *l == lot) {
            Some((_, s)) => *s += servings,
            None => takes.push((lot, servings)),
        }
    }
    Ok(if takes.is_empty() {
        Err(Vec::new())
    } else {
        Ok(takes)
    })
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
/// still had three days.) Only lots of a PCSV slot (`LEFTOVER_SLOTS`) go
/// in: seasonings alone make no leftover. A frozen leftover stays as it is.
/// Empty when there is nothing to keep.
fn leftover_sources(
    store: &mut Store,
    takes: &[(String, f64)],
    day: &str,
    effort: &str,
    mode: &str,
) -> Result<Vec<String>> {
    let (batch, saving) = (effort == "high", mode == "economical");
    let takes_json: Vec<Json> = takes
        .iter()
        .map(|(lot, servings)| json!({"lot": lot, "servings": servings}))
        .collect();
    let rows = store.rows(
        &format!(
            "UNWIND $takes AS t
             MATCH (l:Lot {{id: t.lot}}), {LOT_INGREDIENT}
             WHERE l.servings_left - t.servings > $eps AND coalesce(l.slot, i.slot) IN $slots
               AND (($batch AND coalesce(l.slot, i.slot) IN ['protein', 'carb'])
                    OR ($saving AND l.use_by <= date($day) + duration({{days: $days}}))
                    OR (l.kind = 'leftover' AND l.use_by <= date($day) + duration({{days: $fridge}})))
             RETURN l.id AS lot"
        ),
        json!({"takes": takes_json, "eps": EPS, "slots": LEFTOVER_SLOTS, "batch": batch, "saving": saving, "day": day, "days": kitchen::EXPIRING_DAYS, "fridge": FRIDGE_DAYS}),
    )?;
    Ok(takes
        .iter()
        .map(|(id, _)| id)
        .filter(|id| rows.iter().any(|r| r["lot"] == json!(id)))
        .cloned()
        .collect())
}

/// What a meal out costs: its time's price, give or take `OUT_SPREAD`.
fn out_cost(rng: &mut Rng, time: &str) -> f64 {
    let base = OUT_PRICES
        .iter()
        .find(|(t, _)| *t == time)
        .map_or(15.0, |(_, p)| *p);
    cents(base * (1.0 + OUT_SPREAD * (2.0 * rng.unit() - 1.0)))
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
        let names = |key: &str| -> Vec<Json> {
            list[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|l| l["ingredient"].clone())
                .collect()
        };
        summary["overlap"] = json!(names("overlap"));
        summary["fun_only"] = json!(names("fun_only"));
    }
    summary
}

/// One simulated week: when it was planned, its trips, money, meals, how
/// they were eaten, why a planned dish was not (`fallbacks`), the misses,
/// what was binned item by item, and what the person thawed, swapped and
/// learned.
fn week_summary(
    store: &mut Store,
    monday: &str,
    sunday: &str,
    mode: &str,
    wk: &Week,
) -> Result<Json> {
    let log = spending::log(store, Some(monday), Some(sunday))?;
    let money = log["weeks"]
        .as_array()
        .and_then(|w| w.first())
        .cloned()
        .unwrap_or(Json::Null);
    let dollars = |k: &str| money[k].as_f64().unwrap_or(0.0);
    let statuses = store.rows(
        "MATCH (:Week {start: date($s)})-[:HAS]->(m:Meal) RETURN m.status AS status, count(m) AS meals ORDER BY status",
        json!({"s": monday}),
    )?;
    let meals: serde_json::Map<String, Json> = statuses
        .iter()
        .map(|r| (text(r, "status"), r["meals"].clone()))
        .collect();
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
    let binned_lots = binned_items
        .iter()
        .map(|r| text(r, "lot"))
        .collect::<BTreeSet<_>>()
        .len();
    let premium: f64 = wk
        .trips
        .iter()
        .filter_map(|t| t["premium_total"].as_f64())
        .sum();
    Ok(json!({
        "week": monday,
        "mode": mode,
        "planned_on": wk.planned_on,
        "trips": wk.trips,
        "groceries": cents(dollars("groceries")),
        "premium_groceries": cents(premium),
        "eat_out": cents(dollars("eat_out")),
        "cooked": cents(dollars("cooked")),
        "binned": cents(dollars("binned")),
        "binned_lots": binned_lots,
        "binned_items": binned_items,
        "meals": meals,
        "eaten": wk.eaten,
        "missed": wk.missed,
        "missed_cost": cents(wk.missed_cost),
        "unmet_needs": wk.unmet_needs,
        "fallbacks": wk.fallbacks,
        "plan_changes": wk.plan_changes,
        "thawed": wk.thawed,
        "swaps": wk.swaps,
        "learned": wk.learned,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kitchen_with;

    const MONDAY: &str = "2026-12-07";

    fn run(shop_days: &str, modes: Option<&str>, weeks: i64) -> (Store, Json) {
        let mut store = kitchen_with(&[]);
        let answer = simulate(
            &mut store,
            &Options {
                start: MONDAY,
                weeks,
                seed: 7,
                shop_days: Some(shop_days),
                modes,
            },
        )
        .unwrap();
        (store, answer)
    }

    fn count(store: &mut Store, cypher: &str) -> i64 {
        store.scalar(cypher, Json::Null).unwrap().as_i64().unwrap()
    }

    #[test]
    fn two_weeks_are_the_same_every_run_and_no_meal_eats_spoiled_food() {
        let (mut store, a) = run("tue,sat", None, 2);
        let (_, b) = run("tue,sat", None, 2);
        assert_eq!(a, b, "one seed, one run");
        assert_eq!(a["modes"], json!(MODE_CYCLE));
        let weeks = a["weeks"].as_array().unwrap();
        assert_eq!(weeks.len(), 2);
        assert_eq!(
            (weeks[0]["mode"].as_str(), weeks[1]["mode"].as_str()),
            (Some("economical"), Some("home"))
        );
        // Week 1: the first day (empty kitchen), Tuesday, Saturday.
        let kinds: Vec<&str> = weeks[0]["trips"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["pcsv", "pcsv", "weekend"]);
        assert!(
            weeks
                .iter()
                .all(|w| w["premium_groceries"].as_f64() > w["groceries"].as_f64())
        );
        assert_eq!(
            weeks[0]["meals"]["out"],
            Json::Null,
            "an economical week plans no meal out: {}",
            weeks[0]["meals"]
        );
        assert!(
            weeks[1]["meals"]["out"].as_i64().unwrap() >= 1,
            "a home week eats out once"
        );
        let eaten: i64 = weeks
            .iter()
            .map(|w| {
                w["meals"]["eaten"].as_i64().unwrap_or(0) + w["meals"]["out"].as_i64().unwrap_or(0)
            })
            .sum();
        assert_eq!(eaten, 28, "two meals a day for two weeks");
        assert!(
            count(
                &mut store,
                "MATCH (m:Meal {status: 'planned'}) WHERE m.date < date('2026-12-21') RETURN count(m)"
            ) == 0
        );
        assert_eq!(
            count(
                &mut store,
                "MATCH (:Person)-[:RATED]->(m:Meal) RETURN count(m)"
            ),
            28,
            "every meal is rated"
        );
        assert!(
            count(&mut store, "MATCH (:Meal)-[:LEFT]->(l:Lot) RETURN count(l)") > 0,
            "leftovers are kept"
        );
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
        let trips: Vec<&Json> = weeks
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
        assert!(
            trips
                .iter()
                .filter(|t| t["kind"] == "weekend")
                .all(|t| t["overlap"].is_array() && t["fun_only"].is_array())
        );
        // Only planned meals hold reservations.
        assert_eq!(
            count(
                &mut store,
                "MATCH (m:Meal)-[:PLANS_TO_USE]->() WHERE m.status <> 'planned' RETURN count(m)"
            ),
            0
        );

        // No meal used a lot after its use-by, or before it existed.
        let spoiled = count(
            &mut store,
            "MATCH (m:Meal)-[:USED]->(l:Lot) WHERE m.date > l.use_by RETURN count(*)",
        );
        assert_eq!(spoiled, 0);
        let early = count(
            &mut store,
            "MATCH (m:Meal)-[:USED]->(l:Lot) WHERE m.date < coalesce(l.bought, l.made) RETURN count(*)",
        );
        assert_eq!(early, 0);
        // What was binned had expired; nothing expired is left unbinned before the last day.
        assert!(count(&mut store, "MATCH (b:Binning) RETURN count(b)") > 0);
        assert_eq!(
            count(
                &mut store,
                "MATCH (b:Binning)-[:BINNED]->(l:Lot) WHERE b.date <= l.use_by RETURN count(b)"
            ),
            0
        );
        assert_eq!(
            count(
                &mut store,
                "MATCH (l:Lot) WHERE l.servings_left > 0 AND l.use_by < date('2026-12-20') RETURN count(l)"
            ),
            0
        );

        // Follow the dollar: what the trips paid is what was eaten, binned or is still in stock.
        let paid = store
            .scalar(
                "MATCH (:Trip)-[b:BOUGHT]->() RETURN sum(b.price)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        let home = store
            .scalar(
                "MATCH (m:Meal {status: 'eaten'}) RETURN sum(m.cost)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        let binned = store
            .scalar(
                "MATCH (l:Lot) WHERE l.binned > 0 RETURN sum(l.binned * l.cost / l.servings)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        // Stock counts leftovers too: their dollars left their sources' stock when they were made.
        let stock = store
            .scalar(
                "MATCH (l:Lot) RETURN sum(l.servings_left * l.cost / l.servings)",
                Json::Null,
            )
            .unwrap()
            .as_f64()
            .unwrap();
        assert!(
            (paid - (home + binned + stock)).abs() < 1e-6,
            "{paid} vs {home} + {binned} + {stock}"
        );
    }

    #[test]
    fn the_seed_skips_meals_and_makes_busy_days() {
        // The draws are fixed by the seed and the key, and come near their chances.
        let days: Vec<String> = (0..2000).map(|k| format!("day {k}")).collect();
        let rate = |f: &dyn Fn(&str) -> bool| {
            days.iter().filter(|d| f(d)).count() as f64 / days.len() as f64
        };
        assert!((rate(&|d| skips(42, d, "dinner")) - SKIP_CHANCE).abs() < 0.03);
        assert!((rate(&|d| busy(42, d)) - BUSY_CHANCE).abs() < 0.03);
        assert_eq!(rate(&|d| busy(42, d)), rate(&|d| busy(42, d)));
        assert_ne!(
            days.iter().map(|d| busy(42, d)).collect::<Vec<_>>(),
            days.iter().map(|d| busy(1, d)).collect::<Vec<_>>()
        );

        // Two weeks with seed 7: each skipped or rushed dish is listed with its reason.
        let (mut store, a) = run("tue,sat", Some("home"), 2);
        let fallbacks: Vec<&Json> = a["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|w| w["fallbacks"].as_array().unwrap())
            .collect();
        let eaten = |how: &str| {
            a["weeks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w["eaten"][how].as_i64().unwrap_or(0))
                .sum::<i64>()
        };
        let reasons = |r: &str| fallbacks.iter().filter(|f| f["reason"] == r).count() as i64;
        assert!(eaten("skipped") > 0, "{a}");
        assert_eq!(reasons("skipped"), eaten("skipped"));
        assert_eq!(
            reasons("busy"),
            eaten("busy")
                + fallbacks
                    .iter()
                    .filter(|f| f["reason"] == "busy" && f["how"] == "out_instead")
                    .count() as i64
        );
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
        let ids =
            |takes: Vec<(String, f64)>| takes.into_iter().map(|(lot, _)| lot).collect::<Vec<_>>();
        shop::reserve(&mut store, MONDAY).unwrap();
        assert_eq!(
            ids(reserved_lots(&mut store, id, MONDAY).unwrap().unwrap()),
            ["lot-2", "lot-1", "lot-3", "lot-4"],
            "one of each for one"
        );
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        shop::reserve(&mut store, MONDAY).unwrap();
        let short = reserved_lots(&mut store, id, MONDAY).unwrap().unwrap_err();
        assert_eq!(
            short,
            [json!({"slot": "vegetable", "need": "cucumbers", "servings": 1.0})],
            "one pack of cucumbers holds 2 of the 3"
        );
        kitchen::add(
            &mut store,
            kitchen::NewLot {
                ingredient: "cucumbers",
                date: Some(MONDAY),
                ..Default::default()
            },
        )
        .unwrap(); // lot-6
        shop::reserve(&mut store, MONDAY).unwrap();
        let takes = reserved_lots(&mut store, id, MONDAY).unwrap().unwrap();
        assert!(takes.iter().all(|(_, s)| *s > 0.0));
        let lots = ids(takes);
        assert_eq!(lots, ["lot-2", "lot-1", "lot-5", "lot-3", "lot-4", "lot-6"]);
        let eaten = meals::ate_planned(
            &mut store,
            id,
            &lots,
            MONDAY,
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        let mut by_slot: BTreeMap<String, f64> = BTreeMap::new();
        for u in eaten["used"].as_array().unwrap() {
            *by_slot
                .entry(text(u.as_object().unwrap(), "slot"))
                .or_default() += u["servings"].as_f64().unwrap();
        }
        assert!(
            by_slot.values().all(|s| (*s - 3.0).abs() < EPS),
            "three servings of each need: {by_slot:?}"
        );
    }

    /// A seed whose `day` is neither busy nor skips `time`.
    fn calm_seed(day: &str, time: &str) -> u64 {
        (0..)
            .find(|s| !busy(*s, day) && !skips(*s, day, time))
            .unwrap()
    }

    #[test]
    fn a_frozen_pack_thaws_the_day_before_its_dinner() {
        // Roast chicken on Wednesday 12-09; its chicken thighs (2 fridge
        // days) were bought on Monday into the Freezer.
        let (tue, wed) = ("2026-12-08", "2026-12-09");
        let mut store = kitchen_with(&[
            ("potatoes", MONDAY),
            ("greek yogurt", MONDAY),
            ("carrots", MONDAY),
            ("garlic", MONDAY),
        ]);
        let chicken = kitchen::add(
            &mut store,
            kitchen::NewLot {
                ingredient: "chicken thighs",
                date: Some(MONDAY),
                location: Some("Freezer"),
                ..Default::default()
            },
        )
        .unwrap()[0]["lot"]
            .as_str()
            .unwrap()
            .to_string();
        let meal = plan::add(
            &mut store,
            "roast chicken and potatoes",
            wed,
            Some("dinner"),
        )
        .unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        let place = |store: &mut Store| {
            store
                .scalar(
                    "MATCH (:Lot {id: $id})-[:IN]->(l:Location) RETURN l.name",
                    json!({"id": chicken}),
                )
                .unwrap()
        };
        shop::reserve(&mut store, MONDAY).unwrap();
        assert_eq!(
            thaw(&mut store, MONDAY).unwrap(),
            Vec::<String>::new(),
            "two days ahead: still frozen"
        );
        assert_eq!(place(&mut store), "Freezer");
        shop::reserve(&mut store, tue).unwrap();
        assert_eq!(
            thaw(&mut store, tue).unwrap(),
            vec![chicken.clone()],
            "the day before the dinner"
        );
        assert_eq!(place(&mut store), "Fridge");
        shop::reserve(&mut store, tue).unwrap();

        let mut sim = Sim::try_new(&mut store, calm_seed(wed, "dinner")).unwrap();
        let mut wk = Week::default();
        assert!(sim.eat(&mut store, wed, "dinner", "home", &mut wk).unwrap());
        assert_eq!(wk.eaten.get("as_planned"), Some(&1), "{:?}", wk.fallbacks);
        let used = store
            .scalar(
                "MATCH (:Meal {id: $id})-[:USED]->(l:Lot {id: $lot}) RETURN count(l)",
                json!({"id": meal, "lot": chicken}),
            )
            .unwrap();
        assert_eq!(used, 1, "the dinner used the thawed chicken");
    }

    #[test]
    fn a_meal_the_list_cannot_stock_is_cancelled_eaten_instead_and_missed() {
        // One shop day, Tuesday: braised pork belly on Sunday 12-13 needs bok
        // choy, which keeps 4 days and does not freeze.
        let (tue, sun) = ("2026-12-08", "2026-12-13");
        let mut store = kitchen_with(&[]);
        profile::set(
            &mut store,
            &profile::Answers {
                shop_days: Some("tue"),
                ..Default::default()
            },
        )
        .unwrap();
        let belly =
            plan::add(&mut store, "braised pork belly", sun, Some("lunch")).unwrap()["meal"]
                .as_str()
                .unwrap()
                .to_string();
        let mut sim = Sim::try_new(&mut store, 7).unwrap();
        let mut wk = Week::default();
        sim.shop(&mut store, tue, "tue", false, &mut wk).unwrap();
        let status = store
            .scalar(
                "MATCH (m:Meal {id: $id}) RETURN m.status",
                json!({"id": belly}),
            )
            .unwrap();
        assert_eq!(status, "cancelled", "cancelled on the trip day");
        assert!(wk.unmet_needs >= 1);
        assert!(
            sim.eat(&mut store, sun, "lunch", "home", &mut wk).unwrap(),
            "something is eaten at its time"
        );
        assert_eq!((wk.missed, wk.fallbacks.len()), (1, 1));
        assert!(wk.missed_cost > 0.0);
        let f = &wk.fallbacks[0];
        assert_eq!(
            (f["meal"].as_str(), f["reason"].as_str(), f["dish"].as_str()),
            (
                Some(belly.as_str()),
                Some("unstocked"),
                Some("braised pork belly")
            )
        );
        assert_eq!(f["uncovered"][0]["need"], "bok choy");
        let instead = store
            .rows(
                "MATCH (m:Meal {id: $id}) RETURN m.status AS status, m.cost AS cost",
                json!({"id": f["eaten_instead"]}),
            )
            .unwrap();
        assert_eq!(
            instead[0]["cost"].as_f64().unwrap(),
            wk.missed_cost,
            "missed_cost is what the meal eaten instead cost"
        );
    }

    #[test]
    fn seasonings_alone_make_no_leftover() {
        // An economical meal leaving only ginger due soon keeps no leftover.
        let mut store = kitchen_with(&[("ginger", MONDAY), ("rice", MONDAY)]);
        let takes = [("lot-1".to_string(), 1.0), ("lot-2".to_string(), 1.0)];
        let late = "2027-01-04"; // the ginger is due within 2 days, the rice is not
        store
            .run(
                "MATCH (l:Lot {id: 'lot-1'}) SET l.use_by = date($d)",
                json!({"d": late}),
            )
            .unwrap();
        assert_eq!(
            leftover_sources(&mut store, &takes, "2027-01-03", "low", "economical").unwrap(),
            Vec::<String>::new()
        );
        store
            .run(
                "MATCH (l:Lot {id: 'lot-2'}) SET l.use_by = date($d)",
                json!({"d": late}),
            )
            .unwrap();
        assert_eq!(
            leftover_sources(&mut store, &takes, "2027-01-03", "low", "economical").unwrap(),
            ["lot-2"],
            "the rice still does"
        );
    }

    #[test]
    fn every_run_plans_on_mondays_and_the_shop_days_change_only_the_trips() {
        let (_, two) = run("tue,sat", Some("home,out"), 2);
        let (mut store, tue) = run("tue", Some("home,out"), 2);
        let (_, sat) = run("sat", Some("home,out"), 2);
        for r in [&two, &tue, &sat] {
            let planned: Vec<&str> = r["weeks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w["planned_on"].as_str().unwrap())
                .collect();
            assert_eq!(
                planned,
                [MONDAY, MONDAY],
                "week 2 is planned on the first Monday too"
            );
        }
        assert_eq!(tue["shop_days"], json!(["tue"]));
        let dates = |r: &Json, k: usize| -> Vec<String> {
            r["weeks"][k]["trips"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["date"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            dates(&tue, 0),
            ["2026-12-07", "2026-12-08"],
            "the first day, then Tuesday for the week"
        );
        // One trip on Saturday buys on weekend trips only, after the first day.
        let trips: Vec<&Json> = sat["weeks"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|w| w["trips"].as_array().unwrap())
            .collect();
        assert_eq!(trips[0]["date"], MONDAY);
        assert!(
            trips[1..]
                .iter()
                .all(|t| t["kind"] == "weekend" && t["date"] == "2026-12-12"),
            "{trips:?}"
        );
        assert_eq!(tue["weeks"][1]["mode"], "out");
        assert_eq!(
            tue["weeks"][1]["trips"],
            json!([]),
            "every meal out: nothing to buy"
        );
        assert_eq!(tue["weeks"][1]["meals"]["out"], json!(14));
        let (profile, saved) = profile::get(&mut store).unwrap();
        assert!(saved);
        assert_eq!(profile.shop_days, ["tue"]);

        // A run needs a fresh store, a Monday, a shop day and known modes.
        let again = simulate(
            &mut store,
            &Options {
                start: MONDAY,
                weeks: 1,
                seed: 7,
                shop_days: None,
                modes: None,
            },
        );
        assert_eq!(again.unwrap_err().code(), "INVALID_INPUT");
        let mut fresh = kitchen_with(&[]);
        for (o, fix) in [
            (
                Options {
                    start: "2026-12-08",
                    weeks: 1,
                    seed: 1,
                    shop_days: None,
                    modes: None,
                },
                "2026-12-07",
            ),
            (
                Options {
                    start: MONDAY,
                    weeks: 1,
                    seed: 1,
                    shop_days: Some(""),
                    modes: None,
                },
                "--shop-days",
            ),
            (
                Options {
                    start: MONDAY,
                    weeks: 0,
                    seed: 1,
                    shop_days: None,
                    modes: None,
                },
                "--weeks",
            ),
            (
                Options {
                    start: MONDAY,
                    weeks: 1,
                    seed: 1,
                    shop_days: None,
                    modes: Some("lazy"),
                },
                "economical",
            ),
        ] {
            let err = simulate(&mut fresh, &o).unwrap_err();
            assert!(err.fix().contains(fix), "{o:?}: {}", err.fix());
        }
        assert_eq!(
            count(
                &mut fresh,
                "MATCH (n) WHERE n:Lot OR n:Meal OR n:Trip RETURN count(n)"
            ),
            0,
            "a refused run writes nothing"
        );
    }
}
