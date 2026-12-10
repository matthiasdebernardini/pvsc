//! `suggest`: the next meal from what is in stock. Cypher finds what can be
//! eaten and what pairs; Rust ranks the combinations.
//!
//! A meal takes one lot per PCSV slot (protein, carb, sauce,
//! vegetable) that is in the kitchen and in date on the day, scores every
//! pair of the chosen lots by their best strong `PAIRS_WITH` link (0 without
//! one; a leftover pairs through every ingredient down its `MADE_FROM`
//! chain), leaves out what the person `DISLIKES` or is `BORED_OF` until its
//! date (both down a leftover's chain), and what their diet excludes, adds
//! how well the person has liked the ingredients (`learning`), skips the
//! sauces and carbs of the last few meals unless the lot is about to spoil,
//! keeps to the profile's minutes (20 by default), and ranks by how soon the
//! lots must be used, how well they pair, the minutes and the cost per
//! serving against the budget. It keeps the best lots for each set of ingredients, and the answer
//! takes one meal per protein, so the suggestions differ. When no four-slot
//! meal exists, it asks again with fewer slots, so thin stock gives a simpler
//! meal rather than nothing. A seasoning and a vegetable prep (fresh,
//! pickled, sauteed, roasted) finish the meal, and `why` gives its path: the
//! lot due first and the links that joined the slots. Leftovers take part as
//! lots of their own, in the slot they count as. `meals::ate` records a meal,
//! so the next suggestion rotates.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value as Json, json};

use crate::catalog::PREPS;
use crate::error::{Error, Result};
use crate::kitchen::LOT_INGREDIENT;
use crate::learning;
use crate::profile::{self, PERSON, Weights};
use crate::store::{Row, Store};

/// The four PCSV slots, each with its pattern variable and how much a meal
/// misses it when it has to be left out (higher is kept longer).
const SLOTS: &[(&str, &str, u32)] = &[
    ("protein", "p", 8),
    ("carb", "c", 4),
    ("vegetable", "v", 2),
    ("sauce", "s", 1),
];

/// Epicure scores fall between 0 and about 0.6; the 90th percentile of all
/// pairs is about 0.19. A mean of this much counts as a perfect pairing.
const PAIRING_FULL: f64 = 0.3;

/// A sauce or carb from the recent meals is used again when the lot is due
/// within this many days: wasting it is worse than repeating it.
pub const ROTATION_YIELD_DAYS: i64 = 2;

/// The most distinct ingredients of one slot that enter the ranking, the
/// ones due first (`soonest`). Ranking scores every combination of the
/// slots, so it grows as the fourth power of this. Measured on a release
/// build on macOS, one lot per ingredient, with no cap: 16 a slot took
/// 42 ms and 37 MB above the rest, 25 took 174 ms and 161 MB, 40 took 1.6 s
/// and 1.1 GB. With this cap, 25 and 40 take what 16 does, and three lots
/// per ingredient 145 ms. The built-in catalogue has at most 16 a slot (its
/// vegetables), so its answers do not change.
const MAX_INGREDIENTS: usize = 16;

/// The slot sets to try, fullest first; within one size, the sets that keep
/// the more important slots come first. A sauce alone is not a meal.
fn slot_sets() -> Vec<Vec<usize>> {
    let mut sets: Vec<Vec<usize>> = (1u32..16)
        .map(|mask| {
            (0..SLOTS.len())
                .filter(|i| mask & (1 << i) != 0)
                .collect::<Vec<_>>()
        })
        .filter(|set| set != &[3])
        .collect();
    let weight = |set: &Vec<usize>| set.iter().map(|&i| SLOTS[i].2).sum::<u32>();
    sets.sort_by(|a, b| b.len().cmp(&a.len()).then(weight(b).cmp(&weight(a))));
    sets
}

/// The query for the lots that can fill one slot, one row per lot.
/// Parameters: `$today`, `$servings`, `$max`, `$excluded`, `$person`,
/// `$recent_sauces`, `$recent_carbs`, `$yield_days`, `$preps_ok`,
/// `$prep_minutes`, `$avoid_preps` (the vegetable preps of the last meal) and
/// `$lift` (ingredient name to its lift over the mean rating). Each row has
/// the slot's part of a meal in the answer (`pick`) and what the ranking
/// needs: the days left, the lift, the minutes, the cost of one serving and
/// the ingredients the lot pairs as (`src`).
fn candidate_query(slot: usize) -> String {
    let (slot, x, _) = SLOTS[slot];
    // A bought lot reaches its ingredient through its product; a leftover
    // PROVIDES one, counts in its own slot, reheats in its own minutes,
    // and is left out when anything it was made from breaks the diet, is
    // disliked, or is something the person is bored of. Only a lot already
    // in the kitchen on the day counts. A lot an app put in (`host`) is `OF`
    // its ingredient, with no product, and may have no use-by date.
    let mut q = format!(
        "MATCH ({x}l:Lot)-[:IS|OF|PROVIDES*1..2]->({x}:Ingredient)
         WHERE coalesce({x}l.slot, {x}.slot) = '{slot}'
           AND {x}l.servings_left >= $servings AND ({x}l.use_by IS NULL OR {x}l.use_by >= date($today))
           AND coalesce({x}l.bought, {x}l.made) <= date($today)
           AND NOT {x}.animal IN $excluded AND coalesce({x}l.minutes, {x}.minutes) <= $max
           AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }}
           AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person {{name: $person}}) }}
           AND NOT EXISTS {{ MATCH (:Person {{name: $person}})-[b:BORED_OF]->({x}) WHERE b.until >= date($today) }}
           AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient)<-[b:BORED_OF]-(:Person {{name: $person}})
                             WHERE b.until >= date($today) }}\n"
    );
    match slot {
        // A recent sauce or carb comes back when this lot is about to spoil.
        "sauce" => q.push_str("   AND (NOT s.name IN $recent_sauces OR sl.use_by <= date($today) + duration({days: $yield_days}))\n"),
        "carb" => q.push_str("   AND (NOT c.name IN $recent_carbs OR cl.use_by <= date($today) + duration({days: $yield_days}))\n"),
        // A leftover vegetable is already prepared.
        "vegetable" => q.push_str("   AND (vl.kind = 'leftover' OR any(x IN v.preps WHERE x IN $preps_ok))\n"),
        _ => {}
    }
    // What the lot pairs as: its own ingredient, or every bought
    // ingredient down a leftover's MADE_FROM chain. A bought lot reaches it
    // through its product, an app's lot directly.
    q.push_str(&format!(
        "WITH *, reduce(acc = [], s IN [({x}l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF*1..2]->(src:Ingredient) | src] |
                   CASE WHEN s IN acc THEN acc ELSE acc + [s] END) AS {x}src\n"
    ));
    // How well the person likes the lot: its ingredient's lift, or for a
    // leftover the mean lift of what it was made from, as `learning`
    // credits it.
    q.push_str(&format!(
        "WITH *, CASE WHEN size({x}src) = 0 THEN coalesce($lift[{x}.name], 0.0)
                      ELSE reduce(t = 0.0, s IN {x}src | t + coalesce($lift[s.name], 0.0)) / size({x}src) END AS {x}lift\n"
    ));
    // The vegetable's prep: the fastest allowed one the last meal did not
    // use, else the fastest allowed ($preps_ok is fastest first). The score
    // and the answer use the same, and a bought vegetable takes its minutes.
    let (prep, field, minutes) = if x == "v" {
        (
            "CASE WHEN vl.kind = 'leftover' THEN null
                  ELSE head([y IN $preps_ok WHERE y IN v.preps AND NOT y IN $avoid_preps | y]
                            + [y IN $preps_ok WHERE y IN v.preps | y]) END",
            ", prep: vprep",
            "CASE WHEN vl.kind = 'leftover' THEN vl.minutes ELSE $prep_minutes[vprep] END"
                .to_string(),
        )
    } else {
        ("null", "", format!("coalesce({x}l.minutes, {x}.minutes)"))
    };
    q.push_str(&format!(
        "WITH *, {prep} AS vprep
         RETURN {{lot: {x}l.id, ingredient: {x}.name, leftover: {x}l.name, use_by: toString({x}l.use_by),
                  days_left: duration.inDays(date($today), {x}l.use_by).days,
                  servings_left: {x}l.servings_left, lift: {x}lift{field}}} AS pick,
                {x}l.id AS lot, {x}.name AS ingredient, duration.inDays(date($today), {x}l.use_by).days AS days,
                {x}lift AS lift, {minutes} AS minutes, {x}l.cost / {x}l.servings AS cost, [s IN {x}src | s.name] AS src
         ORDER BY lot"
    ));
    q
}

/// For each pair in `$pairs` (`a` and `b`, the ingredients two lots pair
/// as), the best strong `PAIRS_WITH` link between them: the highest score,
/// then the smallest `via`; null when none links them. Only strong pairs
/// have a link, so a pair without one scores 0.
const PAIR_LINKS: &str = "UNWIND range(0, size($pairs) - 1) AS n
     RETURN n, reduce(best = null, k IN reduce(acc = [], name IN $pairs[n].a |
                  acc + [(sa:Ingredient {name: name})-[r:PAIRS_WITH]-(sb:Ingredient) WHERE sb.name IN $pairs[n].b |
                         {via: [sa.name, sb.name], score: r.score, label: r.label}]) |
                CASE WHEN best IS NULL OR k.score > best.score
                       OR (k.score = best.score AND k.via[0] + '|' + k.via[1] < best.via[0] + '|' + best.via[1])
                     THEN k ELSE best END) AS link
     ORDER BY n";

/// A lot that can fill a slot, as `candidate_query` answers it.
struct Candidate {
    /// The slot's part of a meal in the answer.
    pick: Json,
    lot: String,
    ingredient: String,
    /// Days to the use-by date; none for a lot with no date, which never
    /// makes a meal urgent.
    days: Option<i64>,
    lift: f64,
    /// The minutes as the query answers them: a number, or null.
    minutes: Json,
    /// The cost of one serving.
    cost: f64,
    /// What the lot pairs as: an index into the source lists.
    sources: usize,
}

/// The candidates of every slot, in `SLOTS` order, and the distinct lists
/// of ingredients they pair as.
fn candidates(store: &mut Store, params: &Json) -> Result<(Vec<Vec<Candidate>>, Vec<Json>)> {
    let mut found = Vec::new();
    let mut sources: Vec<Json> = Vec::new();
    for slot in 0..SLOTS.len() {
        let mut lots = Vec::new();
        for mut row in store.rows(&candidate_query(slot), params.clone())? {
            let src = row.remove("src").unwrap_or_default();
            let at = match sources.iter().position(|s| *s == src) {
                Some(at) => at,
                None => {
                    sources.push(src);
                    sources.len() - 1
                }
            };
            lots.push(Candidate {
                pick: row.remove("pick").unwrap_or_default(),
                lot: row["lot"].as_str().unwrap_or_default().to_string(),
                ingredient: row["ingredient"].as_str().unwrap_or_default().to_string(),
                days: row["days"].as_i64(),
                lift: row["lift"].as_f64().unwrap_or_default(),
                minutes: row.remove("minutes").unwrap_or_default(),
                cost: row["cost"].as_f64().unwrap_or_default(),
                sources: at,
            });
        }
        found.push(soonest(lots));
    }
    Ok((found, sources))
}

/// The lots of one slot whose ingredient is one of the `MAX_INGREDIENTS`
/// due first (by the first use-by of its lots, an ingredient with no date
/// last, then by name), in their order. Every slot of the built-in
/// catalogue has fewer, so a kitchen of it loses none.
fn soonest(lots: Vec<Candidate>) -> Vec<Candidate> {
    let mut first: HashMap<String, i64> = HashMap::new();
    for lot in &lots {
        let days = lot.days.unwrap_or(i64::MAX);
        first
            .entry(lot.ingredient.clone())
            .and_modify(|d| *d = (*d).min(days))
            .or_insert(days);
    }
    if first.len() <= MAX_INGREDIENTS {
        return lots;
    }
    let mut due: Vec<(i64, String)> = first.into_iter().map(|(name, days)| (days, name)).collect();
    due.sort();
    let kept: HashSet<String> = due
        .into_iter()
        .take(MAX_INGREDIENTS)
        .map(|(_, name)| name)
        .collect();
    lots.into_iter()
        .filter(|lot| kept.contains(&lot.ingredient))
        .collect()
}

/// Two slots of a set, and the link of each pair of their lots.
struct Pair {
    /// The two slots' places in the set, the first before the second.
    first: usize,
    second: usize,
    /// For lot `i` of the first and lot `j` of the second, at
    /// `i * width + j`: an index into the table's links.
    links: Vec<usize>,
    width: usize,
}

/// What a combination's score weighs, from the profile.
struct Scale {
    waste: f64,
    taste: f64,
    variety: f64,
    time: f64,
    max_minutes: f64,
    cost: f64,
    meal_budget: f64,
}

/// One combination of lots, measured as the score needs it.
struct Measure {
    score: f64,
    /// Days to the first use-by of its lots; none when no lot has a date.
    days_left: Option<i64>,
    pairing: f64,
    /// The place in the set of the lot whose minutes the meal takes; none
    /// when no lot takes more than 0.
    longest: Option<usize>,
    liking: f64,
    cost: f64,
}

/// The candidates of one slot set and the best link of each pair of them:
/// everything ranking the combinations needs.
struct Table<'found> {
    /// Each slot's candidates, in the set's order.
    slots: Vec<&'found [Candidate]>,
    /// Each pair of slots, in the set's order (the first with the second,
    /// the first with the third, ..., the third with the fourth).
    pairs: Vec<Pair>,
    /// The best link of each pair of source lists; null where none.
    links: Vec<Json>,
    /// The score of each link; 0 where none.
    scores: Vec<f64>,
    /// For each slot, the number of its ingredient for each candidate, and
    /// how many ingredients it has: one meal per set of ingredients.
    names: Vec<Vec<usize>>,
    name_counts: Vec<usize>,
}

/// The table for `set`, from the candidates of every slot; it asks the store
/// for the links between the lots' sources.
fn table<'found>(
    store: &mut Store,
    set: &[usize],
    found: &'found [Vec<Candidate>],
    sources: &[Json],
) -> Result<Table<'found>> {
    let slots: Vec<&[Candidate]> = set.iter().map(|&i| found[i].as_slice()).collect();
    // Many lots pair as the same ingredients: each pair of source lists is
    // asked for once.
    let mut wanted: Vec<(usize, usize)> = Vec::new();
    let mut asked: HashMap<(usize, usize), usize> = HashMap::new();
    let mut pairs = Vec::new();
    for first in 0..slots.len() {
        for second in first + 1..slots.len() {
            let mut links = Vec::with_capacity(slots[first].len() * slots[second].len());
            for a in slots[first] {
                for b in slots[second] {
                    let key = (a.sources, b.sources);
                    let at = match asked.get(&key) {
                        Some(&at) => at,
                        None => {
                            asked.insert(key, wanted.len());
                            wanted.push(key);
                            wanted.len() - 1
                        }
                    };
                    links.push(at);
                }
            }
            pairs.push(Pair {
                first,
                second,
                links,
                width: slots[second].len(),
            });
        }
    }
    let mut links = vec![Json::Null; wanted.len()];
    if !wanted.is_empty() {
        let asks: Vec<Json> = wanted
            .iter()
            .map(|&(a, b)| json!({"a": sources[a], "b": sources[b]}))
            .collect();
        for mut row in store.rows(PAIR_LINKS, json!({"pairs": asks}))? {
            if let Some(n) = row["n"].as_u64().and_then(|n| usize::try_from(n).ok()) {
                links[n] = row.remove("link").unwrap_or_default();
            }
        }
    }
    let scores = links
        .iter()
        .map(|k| k["score"].as_f64().unwrap_or(0.0))
        .collect();
    let mut names = Vec::new();
    let mut name_counts = Vec::new();
    for lots in &slots {
        let mut seen: Vec<&str> = Vec::new();
        let mut ids = Vec::new();
        for lot in lots.iter() {
            let id = match seen.iter().position(|s| *s == lot.ingredient) {
                Some(id) => id,
                None => {
                    seen.push(&lot.ingredient);
                    seen.len() - 1
                }
            };
            ids.push(id);
        }
        names.push(ids);
        name_counts.push(seen.len());
    }
    Ok(Table {
        slots,
        pairs,
        links,
        scores,
        names,
        name_counts,
    })
}

/// Move `picks` to the next combination, the last slot fastest; false after
/// the last one.
fn advance(picks: &mut [usize], sizes: &[usize]) -> bool {
    for k in (0..picks.len()).rev() {
        picks[k] += 1;
        if picks[k] < sizes[k] {
            return true;
        }
        picks[k] = 0;
    }
    false
}

impl Table<'_> {
    /// The lots `picks` takes, one per slot, in the set's order.
    fn lots<'table>(
        &'table self,
        picks: &'table [usize],
    ) -> impl Iterator<Item = &'table Candidate> {
        self.slots.iter().zip(picks).map(|(lots, &n)| &lots[n])
    }

    /// Measure one combination. Each sum runs in slot order, and the pairs
    /// in the set's order, so every float comes out the same however often it
    /// is measured.
    fn measure(&self, picks: &[usize], scale: &Scale) -> Measure {
        let mut days_left: Option<i64> = None;
        let mut urgency = 0.0;
        let mut liking = 0.0;
        let mut cost = 0.0;
        let mut minutes = 0.0;
        let mut longest = None;
        for (k, lot) in self.lots(picks).enumerate() {
            if let Some(days) = lot.days {
                days_left = Some(days_left.map_or(days, |d| d.min(days)));
                urgency += 1.0 / (1.0 + days as f64);
            }
            liking += lot.lift;
            cost += lot.cost;
            if let Some(m) = lot.minutes.as_f64()
                && m > minutes
            {
                minutes = m;
                longest = Some(k);
            }
        }
        let mut pairing = 0.0;
        for pair in &self.pairs {
            pairing += self.scores[pair.links[picks[pair.first] * pair.width + picks[pair.second]]];
        }
        if !self.pairs.is_empty() {
            pairing /= self.pairs.len() as f64;
        }
        let liking = liking / picks.len() as f64;
        let taste = if pairing / PAIRING_FULL > 1.0 {
            1.0
        } else {
            pairing / PAIRING_FULL
        };
        let score = scale.waste * urgency + scale.taste * taste + scale.variety * liking
            - scale.time * minutes / scale.max_minutes
            - scale.cost * cost / scale.meal_budget;
        Measure {
            score,
            days_left,
            pairing,
            longest,
            liking,
            cost,
        }
    }

    /// The rank of two combinations: the higher score first, then the lot
    /// due first (a meal with no date last), then the lots' ids in slot order.
    fn order(&self, a: &[usize], am: &Measure, b: &[usize], bm: &Measure) -> Ordering {
        let due = |m: &Measure| m.days_left.unwrap_or(i64::MAX);
        bm.score
            .partial_cmp(&am.score)
            .unwrap_or(Ordering::Equal)
            .then(due(am).cmp(&due(bm)))
            .then_with(|| {
                self.lots(a)
                    .map(|l| &l.lot)
                    .cmp(self.lots(b).map(|l| &l.lot))
            })
    }

    /// One number for the ingredients `picks` takes.
    fn group(&self, picks: &[usize]) -> usize {
        let mut key = 0;
        for (k, &n) in picks.iter().enumerate() {
            key = key * self.name_counts[k] + self.names[k][n];
        }
        key
    }

    /// One combination per set of ingredients, its best lots, best first:
    /// the picks and their measure. `row` builds the answer's row of one.
    fn rank(&self, scale: &Scale) -> Vec<(Vec<usize>, Measure)> {
        let sizes: Vec<usize> = self.slots.iter().map(|lots| lots.len()).collect();
        let mut best: HashMap<usize, (Vec<usize>, Measure)> = HashMap::new();
        let mut picks = vec![0; sizes.len()];
        loop {
            let measure = self.measure(&picks, scale);
            let key = self.group(&picks);
            let ahead = best
                .get(&key)
                .is_none_or(|(held, m)| self.order(&picks, &measure, held, m) == Ordering::Less);
            if ahead {
                best.insert(key, (picks.clone(), measure));
            }
            if !advance(&mut picks, &sizes) {
                break;
            }
        }
        let mut kept: Vec<(Vec<usize>, Measure)> = best.into_values().collect();
        kept.sort_by(|(a, am), (b, bm)| self.order(a, am, b, bm));
        kept
    }

    /// Every row `rank` keeps, best first. Only the tests need them all;
    /// `suggest` builds the rows of the meals it returns.
    #[cfg(test)]
    fn rank_rows(&self, set: &[usize], scale: &Scale) -> Vec<Row> {
        self.rank(scale)
            .iter()
            .map(|(picks, measure)| self.row(set, picks, measure))
            .collect()
    }

    /// The ingredient of the `k`th slot of the set in `picks`, as the row of
    /// `picks` has it; none past the last slot.
    fn ingredient(&self, picks: &[usize], k: usize) -> Option<Json> {
        self.slots
            .get(k)
            .map(|lots| lots[picks[k]].pick["ingredient"].clone())
    }

    /// The row of one combination, as `finish` and `varied` read it.
    fn row(&self, set: &[usize], picks: &[usize], measure: &Measure) -> Row {
        let lots: Vec<&Candidate> = self.lots(picks).collect();
        let mut row = Row::new();
        for (k, &i) in set.iter().enumerate() {
            row.insert(SLOTS[i].0.to_string(), lots[k].pick.clone());
        }
        let mut links = Vec::new();
        for pair in &self.pairs {
            let at = pair.links[picks[pair.first] * pair.width + picks[pair.second]];
            if let Json::Object(link) = &self.links[at] {
                // Keys in order, as a map from the store has them.
                let mut keys: Vec<(String, Json)> = link.clone().into_iter().collect();
                keys.push(("a".into(), json!(lots[pair.first].ingredient)));
                keys.push(("b".into(), json!(lots[pair.second].ingredient)));
                keys.sort_by(|x, y| x.0.cmp(&y.0));
                links.push(Json::Object(keys.into_iter().collect()));
            }
        }
        let minutes = measure
            .longest
            .map_or(json!(0), |k| lots[k].minutes.clone());
        row.insert("days_left".into(), json!(measure.days_left));
        row.insert("pairing".into(), json!(measure.pairing));
        row.insert("meal_minutes".into(), minutes);
        row.insert("liking".into(), json!(measure.liking));
        row.insert("cost".into(), json!(measure.cost));
        row.insert("score".into(), json!(measure.score));
        row.insert("links".into(), Json::Array(links));
        row
    }
}

/// The meals to return, `limit` at most, in rank order: first the best meal
/// for each main ingredient (the protein in a full meal); when those run out,
/// more meals only with a second ingredient (the carb) not yet in any.
/// `key(n, k)` is the ingredient of the `k`th slot of the set in meal `n` of
/// `count`, none past the set's last slot.
fn varied(
    count: usize,
    key: impl Fn(usize, usize) -> Option<Json>,
    set: &[usize],
    limit: usize,
) -> Vec<usize> {
    let mut picked = Vec::new();
    let mut mains = Vec::new();
    for n in 0..count {
        let main = key(n, 0);
        if picked.len() < limit && !mains.contains(&main) {
            mains.push(main);
            picked.push(n);
        }
    }
    if set.len() > 1 {
        let mut seconds: Vec<_> = picked.iter().map(|&n| key(n, 1)).collect();
        for n in 0..count {
            let second = key(n, 1);
            if picked.len() < limit && !picked.contains(&n) && !seconds.contains(&second) {
                seconds.push(second);
                picked.push(n);
            }
        }
    }
    picked.sort();
    picked
}

/// The sauces or carbs of the last `n` meals eaten at home on or before `today`.
fn recent(store: &mut Store, slot: &str, n: i64, today: &str) -> Result<Vec<Json>> {
    let names = store.scalar(
        &format!(
            "MATCH (m:Meal {{status: 'eaten'}}) WHERE m.date <= date($today) WITH m ORDER BY m.seq DESC LIMIT $n
             OPTIONAL MATCH (m)-[:USED {{slot: $slot}}]->(l:Lot), {LOT_INGREDIENT}
             RETURN collect(DISTINCT i.name) AS names"
        ),
        json!({"n": n, "slot": slot, "today": today}),
    )?;
    Ok(names.as_array().cloned().unwrap_or_default())
}

/// The vegetable preps used in the last meal eaten at home on or before `today`.
fn last_preps(store: &mut Store, today: &str) -> Result<Vec<String>> {
    let preps = store.scalar(
        "MATCH (m:Meal {status: 'eaten'}) WHERE m.date <= date($today) WITH m ORDER BY m.seq DESC LIMIT 1
         MATCH (m)-[u:USED {slot: 'vegetable'}]->()
         RETURN collect(u.prep)",
        json!({"today": today}),
    )?;
    Ok(preps
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default())
}

/// The hands-on minutes of a vegetable prep; 0 for one not in `PREPS`.
pub fn prep_minutes(prep: &str) -> i64 {
    PREPS
        .iter()
        .find(|(p, _)| *p == prep)
        .map(|(_, m)| *m)
        .unwrap_or(0)
}

/// The budget for one serving of one meal: the week's budget over the
/// household's meals of a week.
pub fn meal_budget(profile: &profile::Profile) -> f64 {
    profile.budget / (profile.household * profile.meals_per_day * 7) as f64
}

/// The best in-stock seasoning for the meal's ingredients: highest mean
/// pairing, then the earliest use-by.
fn seasoning(store: &mut Store, w: &Weights, today: &str, names: &[String]) -> Result<Option<Row>> {
    let rows = store.rows(
        "MATCH (l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient {slot: 'seasoning'})
         WHERE l.servings_left >= $servings AND l.use_by >= date($today) AND l.bought <= date($today)
           AND NOT i.animal IN $excluded
           AND NOT EXISTS { MATCH (:Person {name: $person})-[:DISLIKES]->(i) }
           AND NOT EXISTS { MATCH (:Person {name: $person})-[b:BORED_OF]->(i) WHERE b.until >= date($today) }
         OPTIONAL MATCH (i)-[r:PAIRS_WITH]-(o:Ingredient) WHERE o.name IN $names
         WITH l, i, coalesce(avg(r.score), 0.0) AS pairing
         RETURN l.id AS lot, i.name AS ingredient, toString(l.use_by) AS use_by, pairing
         ORDER BY pairing DESC, use_by, lot LIMIT 1",
        json!({"today": today, "servings": w.servings, "excluded": w.excluded, "person": PERSON, "names": names}),
    )?;
    Ok(rows.into_iter().next())
}

/// What one call asks the store with and ranks by.
struct Asked {
    weights: Weights,
    recent_sauces: Vec<Json>,
    recent_carbs: Vec<Json>,
    /// The parameters of `candidate_query`.
    params: Json,
    scale: Scale,
}

/// The profile, the recent meals and the liking on `today`, as the queries
/// and the score take them.
fn asked(store: &mut Store, today: &str) -> Result<Asked> {
    let (profile, _) = profile::get(store)?;
    let w = profile.weights();
    let recent_sauces = recent(store, "sauce", w.sauce_window, today)?;
    let recent_carbs = recent(store, "carb", w.carb_window, today)?;
    // Fastest first: the vegetable's prep is the first that fits.
    let mut preps_ok: Vec<(&str, i64)> = PREPS
        .iter()
        .filter(|(_, m)| *m <= w.max_minutes)
        .copied()
        .collect();
    preps_ok.sort_by_key(|(_, m)| *m);
    let preps_ok: Vec<&str> = preps_ok.into_iter().map(|(p, _)| p).collect();
    let prep_map: Map<String, Json> = PREPS
        .iter()
        .map(|(p, m)| (p.to_string(), json!(m)))
        .collect();
    let lift = learning::lifts(store)?;
    let avoid_preps = last_preps(store, today)?;
    let params = json!({
        "today": today, "servings": w.servings, "max": w.max_minutes, "excluded": w.excluded,
        "person": PERSON, "recent_sauces": recent_sauces, "recent_carbs": recent_carbs,
        "yield_days": ROTATION_YIELD_DAYS, "preps_ok": preps_ok, "prep_minutes": prep_map,
        "avoid_preps": avoid_preps, "lift": lift,
    });
    let scale = Scale {
        waste: w.waste,
        taste: w.variety + w.quality,
        variety: w.variety,
        time: w.time,
        max_minutes: w.max_minutes as f64,
        cost: w.cost,
        meal_budget: meal_budget(&profile),
    };
    Ok(Asked {
        weights: w,
        recent_sauces,
        recent_carbs,
        params,
        scale,
    })
}

/// Up to `limit` meals from what is in stock on `today`, best first. Every
/// meal has the same slots: the fullest set the kitchen can fill.
pub fn suggest(store: &mut Store, today: &str, limit: i64) -> Result<Json> {
    let Asked {
        weights: w,
        recent_sauces,
        recent_carbs,
        params,
        scale,
    } = asked(store, today)?;
    let meal_budget = scale.meal_budget;
    let recent = [("sauce", &recent_sauces), ("carb", &recent_carbs)];
    let limit = usize::try_from(limit).unwrap_or(0).max(1);

    // Cypher finds what each slot can take; the first set of slots that all
    // have a lot is the one the kitchen can fill, and Rust ranks its
    // combinations.
    let (found, sources) = candidates(store, &params)?;
    let Some(set) = slot_sets()
        .into_iter()
        .find(|set| set.iter().all(|&i| !found[i].is_empty()))
    else {
        return Err(Error::not_found(
            "meal",
            format!("nothing in stock on {today} fills a PCSV slot"),
        ));
    };
    let table = table(store, &set, &found, &sources)?;
    let kept = table.rank(&scale);
    let key = |n: usize, k: usize| table.ingredient(&kept[n].0, k);
    let mut meals = Vec::new();
    let mut yielded = Vec::new();
    for n in varied(kept.len(), key, &set, limit) {
        let (picks, measure) = &kept[n];
        let row = table.row(&set, picks, measure);
        let meal = finish(store, &w, today, &set, &row, &recent)?;
        for y in meal["why"]["rotation_yielded"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if !yielded.contains(y) {
                yielded.push(y.clone());
            }
        }
        meals.push(meal);
    }
    let filled: Vec<&str> = set.iter().map(|&i| SLOTS[i].0).collect();
    let missing: Vec<&str> = SLOTS
        .iter()
        .map(|s| s.0)
        .filter(|s| !filled.contains(s))
        .collect();
    Ok(json!({
        "slots": filled,
        "missing": missing,
        "simpler": !missing.is_empty(),
        "meals": meals,
        "rules": {
            "max_minutes": w.max_minutes, "servings": w.servings,
            "not_repeating_sauces": recent_sauces, "not_repeating_carbs": recent_carbs,
            "rotation_yields": format!(
                "a recent sauce or carb comes back when one of its lots is due within {ROTATION_YIELD_DAYS} days"
            ),
            "rotation_yielded": yielded,
            "variety": "one meal per protein (the main slot); when proteins run out, only meals with a carb not yet used",
            "pairing": "only strong PAIRS_WITH links exist; a pair without one scores 0; a leftover pairs through every ingredient down its MADE_FROM chain, the best link of any",
            "cost": format!(
                "the score subtracts the cost weight ({}) times the meal's cost per serving over the budget for one ({:.2})",
                w.cost, meal_budget
            ),
            "prep": "a vegetable's prep is the fastest allowed one the last meal did not use; its minutes count in the score",
            "dish": "only bought lots name a dish: a leftover already is one",
            "liking": format!(
                "the score adds the variety weight ({}) times the mean lift of the meal's ingredients over the mean rating, shrunk by {} prior meals; a leftover's lift is the mean lift of what it was made from",
                w.variety,
                learning::PRIOR_MEALS
            ),
            "skipped": "disliked ingredients (a leftover too, when anything it was made from is disliked), and ingredients the person is bored of until the date",
            "excluded": w.excluded,
        },
    }))
}

/// Add the seasoning, the vegetable prep and the path behind the meal to one
/// ranked row.
fn finish(
    store: &mut Store,
    w: &Weights,
    today: &str,
    set: &[usize],
    row: &Row,
    recent: &[(&str, &Vec<Json>)],
) -> Result<Json> {
    let mut meal = Map::new();
    let mut names = Vec::new();
    // The ingredients and slots of the bought lots: only they name a dish.
    let mut bought_names = Vec::new();
    let mut bought_slots = Vec::new();
    let minutes = row["meal_minutes"].as_i64().unwrap_or(0);
    let mut due_first: Option<Json> = None;
    let mut yielded = Vec::new();
    for &i in set {
        let slot = SLOTS[i].0;
        let pick = row[slot].clone();
        let ingredient = pick["ingredient"].as_str().unwrap_or_default().to_string();
        if pick["leftover"].is_null() {
            bought_names.push(ingredient.clone());
            bought_slots.push(slot);
        }
        names.push(ingredient);
        if recent
            .iter()
            .any(|(s, names)| *s == slot && names.contains(&pick["ingredient"]))
        {
            yielded.push(json!({"slot": slot, "ingredient": pick["ingredient"], "lot": pick["lot"], "use_by": pick["use_by"]}));
        }
        // A lot with no date is never the one due first.
        let sooner = pick["days_left"].is_i64()
            && due_first
                .as_ref()
                .is_none_or(|d| pick["days_left"].as_i64() < d["days_left"].as_i64());
        if sooner {
            due_first = Some(json!({
                "slot": slot, "lot": pick["lot"], "ingredient": pick["ingredient"],
                "use_by": pick["use_by"], "days_left": pick["days_left"],
            }));
        }
        meal.insert(slot.to_string(), pick);
    }
    let links = row["links"].as_array().cloned().unwrap_or_default();
    let linked = |a: &str, b: &str| {
        links
            .iter()
            .any(|l| (l["a"] == a && l["b"] == b) || (l["a"] == b && l["b"] == a))
    };
    let unlinked: Vec<Json> = names
        .iter()
        .enumerate()
        .flat_map(|(n, a)| names[n + 1..].iter().map(move |b| (a, b)))
        .filter(|(a, b)| !linked(a, b))
        .map(|(a, b)| json!([a, b]))
        .collect();
    let seasoning = seasoning(store, w, today, &names)?;
    // The dish the bought ingredients make, when one fits.
    if let Some(s) = &seasoning {
        bought_slots.push("seasoning");
        bought_names.push(s["ingredient"].as_str().unwrap_or_default().to_string());
    }
    let dish = crate::dishes::fitting(store, &bought_names, &bought_slots, w.max_minutes)?;
    meal.insert("dish".into(), json!(dish.map(|d| d["dish"].clone())));
    meal.insert("seasoning".into(), json!(seasoning));
    meal.insert("minutes".into(), json!(minutes));
    meal.insert("days_left".into(), row["days_left"].clone());
    meal.insert("pairing".into(), row["pairing"].clone());
    meal.insert("liking".into(), row["liking"].clone());
    meal.insert("cost".into(), row["cost"].clone());
    meal.insert("score".into(), row["score"].clone());
    meal.insert(
        "why".into(),
        json!({"due_first": due_first, "links": links, "unlinked": unlinked, "rotation_yielded": yielded}),
    );
    Ok(Json::Object(meal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    use crate::kitchen::NewLot;
    use crate::meals::{self, Leftover, ate};
    use crate::testing::kitchen_with;

    const TODAY: &str = "2026-12-06";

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
    fn a_meal_names_the_dish_it_fits() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("flour tortillas", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
        ]);
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(name(&meal, "carb"), "flour tortillas");
        assert_eq!(
            meal["dish"], "tacos",
            "tacos name the tortillas and the salsa; a big salad names only the lettuce"
        );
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
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("vegetarian"),
                ..Default::default()
            },
        )
        .unwrap();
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
    fn liking_adds_to_the_score_with_the_variety_weight() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("eggs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
            ("eggs", "2026-12-01"),           // lot-6, for an earlier meal
            ("chicken thighs", "2026-12-04"), // lot-7, for an earlier meal
        ]);
        let eggs_meal = |result: &Json| {
            result["meals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| name(m, "protein") == "eggs")
                .unwrap()
                .clone()
        };
        let before = eggs_meal(&suggest(&mut store, TODAY, 5).unwrap());
        assert_eq!(before["liking"], json!(0.0), "nothing rated yet");
        ate(
            &mut store,
            &["lot-6".into()],
            "2026-12-04",
            None,
            None,
            None,
        )
        .unwrap();
        ate(
            &mut store,
            &["lot-7".into()],
            "2026-12-05",
            None,
            None,
            None,
        )
        .unwrap();
        learning::rate(&mut store, "meal-1", 5).unwrap();
        learning::rate(&mut store, "meal-2", 1).unwrap();
        let result = suggest(&mut store, TODAY, 5).unwrap();
        let after = eggs_meal(&result);
        assert_eq!(after["protein"]["lift"], json!(0.5));
        assert_eq!(
            after["liking"],
            json!(0.125),
            "the mean lift over four slots"
        );
        let w = profile::weights(&mut store).unwrap();
        let gain = after["score"].as_f64().unwrap() - before["score"].as_f64().unwrap();
        assert!((gain - w.variety * 0.125).abs() < 1e-9, "{gain}");
        let chicken = result["meals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| name(m, "protein") == "chicken thighs")
            .unwrap();
        assert_eq!(chicken["protein"]["lift"], json!(-0.5));
        assert!(
            result["rules"]["liking"]
                .as_str()
                .unwrap()
                .contains("variety weight")
        );
    }

    #[test]
    fn bored_of_is_skipped_until_its_date() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("spaghetti", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
            ("salt", "2026-11-01"),
        ]);
        learning::bored(&mut store, "rice", TODAY, 2).unwrap(); // through 12-07
        learning::bored(&mut store, "salt", TODAY, 2).unwrap();
        let result = suggest(&mut store, TODAY, 5).unwrap();
        for meal in result["meals"].as_array().unwrap() {
            assert_eq!(name(meal, "carb"), "spaghetti");
            assert_eq!(
                meal["seasoning"],
                Json::Null,
                "the only seasoning is skipped too"
            );
        }
        let later = suggest(&mut store, "2026-12-08", 5).unwrap();
        assert!(
            later["meals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| name(m, "carb") == "rice"),
            "{later:#}"
        );
    }

    #[test]
    fn a_leftover_made_from_a_disliked_ingredient_is_left_out() {
        // A vegetable leftover, so no rotation hides it.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("broccoli", "2026-12-05"),
            ("eggs", "2026-12-05"),
            ("rice", "2026-12-01"),
        ]);
        let stir_fry = Leftover {
            name: "chicken broccoli",
            servings: 2.0,
            slot: Some("vegetable"),
            ..Default::default()
        };
        meals::ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            Some("sauteed"),
            Some(&stir_fry),
        )
        .unwrap();
        let vegetables = |store: &mut Store| -> Vec<Json> {
            suggest(store, TODAY, 5).unwrap()["meals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["vegetable"]["leftover"].clone())
                .collect()
        };
        assert!(vegetables(&mut store).contains(&json!("chicken broccoli")));
        learning::dislike(&mut store, "chicken thighs").unwrap();
        assert!(
            !vegetables(&mut store).contains(&json!("chicken broccoli")),
            "it provides broccoli but was made from chicken"
        );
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
        let eaten = ate(
            &mut store,
            &lots,
            TODAY,
            Some("lunch"),
            meal["vegetable"]["prep"].as_str(),
            None,
        )
        .unwrap();
        assert_eq!(eaten["meal"], "meal-1");
        let next = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_ne!(name(&next, "sauce"), name(&meal, "sauce"));
        assert_ne!(name(&next, "carb"), name(&meal, "carb"));
        assert_ne!(
            next["vegetable"]["prep"], meal["vegetable"]["prep"],
            "the prep rotates too"
        );
    }

    #[test]
    fn rotation_ignores_meals_after_the_date() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("broccoli", "2026-12-04"),
        ]);
        ate(
            &mut store,
            &["lot-2".into(), "lot-3".into(), "lot-4".into()],
            "2026-12-08",
            None,
            Some("fresh"),
            None,
        )
        .unwrap();
        let earlier = suggest(&mut store, TODAY, 1).unwrap();
        assert_eq!(
            earlier["rules"]["not_repeating_sauces"],
            json!([]),
            "{earlier:#}"
        );
        assert_eq!(earlier["rules"]["not_repeating_carbs"], json!([]));
        assert_eq!(
            first(&earlier)["vegetable"]["prep"],
            "fresh",
            "the later meal's prep does not rotate it"
        );
        let later = suggest(&mut store, "2026-12-08", 1).unwrap();
        assert_eq!(later["rules"]["not_repeating_sauces"], json!(["salsa"]));
    }

    #[test]
    fn a_leftover_is_liked_as_what_it_was_made_from() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"), // lot-1, into the leftover
            ("broccoli", "2026-12-05"),       // lot-2, into the leftover
            ("eggs", "2026-12-05"),           // lot-3
            ("rice", "2026-12-01"),           // lot-4
            ("chicken thighs", "2026-12-04"), // lot-5, for a liked meal
            ("eggs", "2026-12-01"),           // lot-6, for a disliked meal
        ]);
        let stir_fry = Leftover {
            name: "chicken broccoli",
            servings: 2.0,
            slot: Some("vegetable"),
            ..Default::default()
        };
        meals::ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            Some("sauteed"),
            Some(&stir_fry),
        )
        .unwrap();
        ate(
            &mut store,
            &["lot-5".into()],
            "2026-12-04",
            None,
            None,
            None,
        )
        .unwrap();
        ate(
            &mut store,
            &["lot-6".into()],
            "2026-12-04",
            None,
            None,
            None,
        )
        .unwrap();
        let leftover_meal = |result: &Json| {
            result["meals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["vegetable"]["leftover"] == "chicken broccoli")
                .cloned()
                .unwrap()
        };
        let before = leftover_meal(&suggest(&mut store, TODAY, 5).unwrap());
        assert_eq!(before["vegetable"]["lift"], json!(0.0), "nothing rated yet");
        learning::rate(&mut store, "meal-2", 5).unwrap(); // chicken +0.5
        learning::rate(&mut store, "meal-3", 1).unwrap(); // eggs -0.5
        let after = leftover_meal(&suggest(&mut store, TODAY, 5).unwrap());
        assert_eq!(
            after["protein"]["lot"], before["protein"]["lot"],
            "{after:#}"
        );
        // Made from chicken (+0.5) and broccoli (unrated, 0): it provides only broccoli.
        assert_eq!(after["vegetable"]["lift"], json!(0.25), "{after:#}");
        // The leftover's lift counts in the liking, and the liking in the score.
        let slots: Vec<_> = ["protein", "carb", "sauce", "vegetable"]
            .into_iter()
            .filter(|s| after[*s].is_object())
            .collect();
        let mean = slots
            .iter()
            .map(|s| after[*s]["lift"].as_f64().unwrap())
            .sum::<f64>()
            / slots.len() as f64;
        assert!(
            (after["liking"].as_f64().unwrap() - mean).abs() < 1e-9,
            "{after:#}"
        );
        let w = profile::weights(&mut store).unwrap();
        let gain = after["score"].as_f64().unwrap() - before["score"].as_f64().unwrap();
        let liking_gain = after["liking"].as_f64().unwrap() - before["liking"].as_f64().unwrap();
        assert!((gain - w.variety * liking_gain).abs() < 1e-9, "{gain}");
    }

    #[test]
    fn rotation_yields_to_a_sauce_about_to_spoil() {
        for (salsa_bought, due_soon) in [("2026-11-23", true), ("2026-12-01", false)] {
            let mut store = kitchen_with(&[
                ("chicken thighs", "2026-12-05"),
                ("rice", "2026-12-01"),
                ("spaghetti", "2026-12-01"),
                ("salsa", salsa_bought), // lot-4: use by 12-07 (1 day) or 12-15
                ("soy sauce", "2026-12-01"),
                ("broccoli", "2026-12-04"),
            ]);
            ate(
                &mut store,
                &[
                    "lot-1".into(),
                    "lot-2".into(),
                    "lot-4".into(),
                    "lot-6".into(),
                ],
                TODAY,
                None,
                Some("fresh"),
                None,
            )
            .unwrap();
            let result = suggest(&mut store, TODAY, 3).unwrap();
            assert_eq!(result["rules"]["not_repeating_sauces"], json!(["salsa"]));
            assert!(
                result["rules"]["rotation_yields"]
                    .as_str()
                    .unwrap()
                    .contains("2 days")
            );
            let meal = first(&result);
            if due_soon {
                assert_eq!(
                    name(meal, "sauce"),
                    "salsa",
                    "salsa is due tomorrow, so it beats the rotation"
                );
                assert_eq!(
                    result["rules"]["rotation_yielded"],
                    json!([{"slot": "sauce", "ingredient": "salsa", "lot": "lot-4", "use_by": "2026-12-07"}])
                );
                assert_eq!(meal["why"]["rotation_yielded"][0]["lot"], "lot-4");
            } else {
                assert!(
                    result["meals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|m| name(m, "sauce") == "soy sauce")
                );
                assert_eq!(result["rules"]["rotation_yielded"], json!([]));
            }
            // The carb still rotates: rice is not due.
            assert!(
                result["meals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|m| name(m, "carb") == "spaghetti")
            );
        }
    }

    #[test]
    fn suggestions_differ_one_per_protein_then_per_carb() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"), // lot-1, use by 12-07
            ("chicken thighs", "2026-12-06"), // lot-2, use by 12-08
            ("ground beef", "2026-12-05"),
            ("eggs", "2026-12-01"),
            ("rice", "2026-12-01"),
            ("spaghetti", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("soy sauce", "2026-12-01"),
            ("broccoli", "2026-12-04"),
            ("lettuce", "2026-12-04"),
        ]);
        let result = suggest(&mut store, TODAY, 3).unwrap();
        let meals = result["meals"].as_array().unwrap();
        let proteins: BTreeSet<&str> = meals.iter().map(|m| name(m, "protein")).collect();
        assert_eq!(meals.len(), 3);
        assert_eq!(proteins.len(), 3, "one meal per protein");
        let chicken = meals
            .iter()
            .find(|m| name(m, "protein") == "chicken thighs")
            .unwrap();
        assert_eq!(chicken["protein"]["lot"], "lot-1", "the chicken due first");

        // One protein: more meals only with a carb not yet used, never the
        // same ingredients from another lot.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("chicken thighs", "2026-12-06"),
            ("rice", "2026-12-01"),
            ("spaghetti", "2026-12-01"),
            ("couscous", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("soy sauce", "2026-12-01"),
            ("broccoli", "2026-12-04"),
            ("lettuce", "2026-12-04"),
        ]);
        let result = suggest(&mut store, TODAY, 10).unwrap();
        let meals = result["meals"].as_array().unwrap();
        let carbs: BTreeSet<&str> = meals.iter().map(|m| name(m, "carb")).collect();
        assert_eq!(meals.len(), 3, "{meals:#?}");
        assert_eq!(
            carbs.len(),
            3,
            "one meal per carb once the protein is taken"
        );
        assert!(meals.iter().all(|m| m["protein"]["lot"] == "lot-1"));
    }

    #[test]
    fn varied_takes_mains_first_then_new_seconds() {
        let row = |p: &str, c: &str| -> Row {
            json!({"protein": {"ingredient": p}, "carb": {"ingredient": c}})
                .as_object()
                .unwrap()
                .clone()
        };
        let rows = [
            row("a", "x"),
            row("a", "y"),
            row("b", "x"),
            row("a", "x2"),
            row("b", "z"),
            row("c", "x"),
        ];
        let of = |set: &'static [usize], limit: usize| {
            let key = |n: usize, k: usize| {
                set.get(k)
                    .map(|&i| rows[n][SLOTS[i].0]["ingredient"].clone())
            };
            varied(rows.len(), key, set, limit)
        };
        assert_eq!(of(&[0, 1], 3), [0, 2, 5]);
        assert_eq!(of(&[0, 1], 5), [0, 1, 2, 3, 5]);
        assert_eq!(of(&[0, 1], 10), [0, 1, 2, 3, 4, 5]);
        assert_eq!(of(&[0], 10), [0, 2, 5]);
    }

    #[test]
    fn each_meal_carries_its_path() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"), // use by 12-07
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
        ]);
        let result = suggest(&mut store, TODAY, 1).unwrap();
        let meal = first(&result);
        let why = &meal["why"];
        assert_eq!(
            why["due_first"],
            json!({"slot": "protein", "lot": "lot-1", "ingredient": "chicken thighs", "use_by": "2026-12-07", "days_left": 1})
        );
        let links = why["links"].as_array().unwrap();
        assert_eq!(
            links.len() + why["unlinked"].as_array().unwrap().len(),
            6,
            "every pair of four slots is a link or not"
        );
        let mut total = 0.0;
        for link in links {
            let score = store
                .scalar(
                    "MATCH (:Ingredient {name: $a})-[r:PAIRS_WITH]-(:Ingredient {name: $b}) RETURN r.score",
                    json!({"a": link["a"], "b": link["b"]}),
                )
                .unwrap();
            assert_eq!(score, link["score"], "{link}");
            assert!(link["label"].is_string());
            total += score.as_f64().unwrap();
        }
        assert!(
            (meal["pairing"].as_f64().unwrap() - total / 6.0).abs() < 1e-9,
            "unlinked pairs score 0"
        );
        for pair in why["unlinked"].as_array().unwrap() {
            let n = store
                .scalar(
                    "MATCH (:Ingredient {name: $a})-[r:PAIRS_WITH]-(:Ingredient {name: $b}) RETURN count(r)",
                    json!({"a": pair[0], "b": pair[1]}),
                )
                .unwrap();
            assert_eq!(n, json!(0));
        }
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
        ate(
            &mut store,
            &["lot-3".into(), "lot-5".into()],
            TODAY,
            None,
            None,
            None,
        )
        .unwrap();
        let result = suggest(&mut store, TODAY, 1).unwrap();
        assert_eq!(result["missing"], json!(["sauce"]));
        assert!(result["simpler"].as_bool().unwrap());
        let meal = first(&result);
        assert_eq!(
            name(meal, "protein"),
            "canned chickpeas",
            "pork bones take longer than 20 minutes"
        );

        assert_eq!(
            meal["dish"],
            Json::Null,
            "no dish fits chickpeas, rice and carrots without a sauce"
        );

        let mut bare = kitchen_with(&[("carrots", "2026-12-04")]);
        let result = suggest(&mut bare, TODAY, 1).unwrap();
        assert_eq!(result["slots"], json!(["vegetable"]));
    }

    #[test]
    fn a_lot_counts_only_from_the_day_it_came_in() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-08"), // lot-1, bought after TODAY
            ("eggs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
            ("salt", "2026-12-08"), // lot-6, bought after TODAY
        ]);
        let result = suggest(&mut store, TODAY, 5).unwrap();
        for meal in result["meals"].as_array().unwrap() {
            assert_eq!(name(meal, "protein"), "eggs", "{meal:#}");
            assert_eq!(meal["seasoning"], Json::Null, "the salt comes on 12-08");
        }
        let later = suggest(&mut store, "2026-12-08", 5).unwrap();
        assert!(
            later["meals"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| name(m, "protein") == "chicken thighs"),
            "{later:#}"
        );
        assert_eq!(first(&later)["seasoning"]["lot"], "lot-6");
    }

    #[test]
    fn a_leftover_pairs_through_what_it_was_made_from() {
        // Pork bones have no protein links (Epicure scored only cross-slot
        // pairs); kombu, the broth's other source, links to tofu.
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-05"), // lot-1
            ("kombu", "2026-12-05"),      // lot-2
            ("firm tofu", "2026-12-05"),  // lot-3
            ("rice", "2026-12-01"),
            ("broccoli", "2026-12-04"),
        ]);
        let tofu_kombu = store
            .scalar("MATCH (:Ingredient {name: 'firm tofu'})-[r:PAIRS_WITH]-(:Ingredient {name: 'kombu'}) RETURN r.score", Json::Null)
            .unwrap();
        assert!(tofu_kombu.as_f64().unwrap() > 0.0);
        let broth = Leftover {
            name: "pork broth",
            servings: 2.0,
            slot: Some("sauce"),
            ..Default::default()
        };
        ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            None,
            Some(&broth),
        )
        .unwrap();
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(meal["sauce"]["leftover"], "pork broth");
        assert_eq!(name(&meal, "sauce"), "pork bones");
        assert_eq!(name(&meal, "protein"), "firm tofu");
        let link = meal["why"]["links"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["a"] == "firm tofu" && l["b"] == "pork bones")
            .cloned()
            .unwrap_or_else(|| panic!("no tofu-broth link: {meal:#}"));
        assert_eq!(link["via"], json!(["firm tofu", "kombu"]));
        assert_eq!(link["score"], tofu_kombu);
    }

    #[test]
    fn a_leftover_names_no_dish() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"), // lot-1
            ("flour tortillas", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
        ]);
        let roast = Leftover {
            name: "roast chicken",
            servings: 2.0,
            slot: Some("protein"),
            ..Default::default()
        };
        ate(
            &mut store,
            &["lot-1".into()],
            "2026-12-05",
            None,
            None,
            Some(&roast),
        )
        .unwrap();
        let meal = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(meal["protein"]["leftover"], "roast chicken");
        assert_eq!(
            meal["dish"],
            Json::Null,
            "tacos would fit the ingredients, but the leftover already is a dish"
        );
    }

    #[test]
    fn the_score_charges_the_prep_the_meal_is_served_with() {
        // Broccoli lists roasted, sauteed, fresh; within 20 minutes sauteed (8)
        // and fresh (0). Eggs take 5, tortillas 2.
        let mut store = kitchen_with(&[
            ("eggs", "2026-12-05"),
            ("flour tortillas", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("broccoli", "2026-12-04"), // lot-4
        ]);
        let before = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(
            before["vegetable"]["prep"], "fresh",
            "the fastest allowed prep"
        );
        assert_eq!(before["minutes"], json!(5));
        // The last meal had fresh broccoli: the prep rotates to sauteed.
        ate(
            &mut store,
            &["lot-4".into()],
            TODAY,
            Some("lunch"),
            Some("fresh"),
            None,
        )
        .unwrap();
        let after = first(&suggest(&mut store, TODAY, 1).unwrap()).clone();
        assert_eq!(after["vegetable"]["prep"], "sauteed");
        assert_eq!(after["minutes"], json!(prep_minutes("sauteed")));
        let w = profile::weights(&mut store).unwrap();
        let drop = before["score"].as_f64().unwrap() - after["score"].as_f64().unwrap();
        assert!(
            (drop - w.time * 3.0 / 20.0).abs() < 1e-9,
            "the score pays for the 3 extra minutes: {drop}"
        );
    }

    #[test]
    fn a_seasoning_holds_the_household_servings() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
            ("salt", "2026-11-01"), // lot-5
        ]);
        profile::set(
            &mut store,
            &profile::Answers {
                household: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        store
            .run(
                "MATCH (l:Lot {id: 'lot-5'}) SET l.servings_left = 1.0",
                Json::Null,
            )
            .unwrap();
        assert_eq!(
            first(&suggest(&mut store, TODAY, 1).unwrap())["seasoning"],
            Json::Null,
            "one serving of salt for two"
        );
        store
            .run(
                "MATCH (l:Lot {id: 'lot-5'}) SET l.servings_left = 2.0",
                Json::Null,
            )
            .unwrap();
        assert_eq!(
            first(&suggest(&mut store, TODAY, 1).unwrap())["seasoning"]["lot"],
            "lot-5"
        );
    }

    #[test]
    fn a_leftover_made_from_something_the_person_is_bored_of_is_skipped() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("broccoli", "2026-12-05"),
            ("eggs", "2026-12-05"),
            ("rice", "2026-12-01"),
        ]);
        let stir_fry = Leftover {
            name: "chicken broccoli",
            servings: 2.0,
            slot: Some("vegetable"),
            ..Default::default()
        };
        meals::ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            Some("sauteed"),
            Some(&stir_fry),
        )
        .unwrap();
        let vegetables = |store: &mut Store| -> Vec<Json> {
            suggest(store, TODAY, 5).unwrap()["meals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["vegetable"]["leftover"].clone())
                .collect()
        };
        assert!(vegetables(&mut store).contains(&json!("chicken broccoli")));
        learning::bored(&mut store, "chicken thighs", TODAY, 2).unwrap();
        assert!(
            !vegetables(&mut store).contains(&json!("chicken broccoli")),
            "it provides broccoli but was made from chicken"
        );
    }

    #[test]
    fn of_two_otherwise_equal_meals_the_cheaper_wins() {
        let mut store = kitchen_with(&[]);
        for shop in ["Whole Foods", "Kroger"] {
            // lot-1 at $4.99, lot-2 at $2.49, three servings each, same day.
            crate::kitchen::add(
                &mut store,
                NewLot {
                    ingredient: "chicken thighs",
                    store: Some(shop),
                    date: Some("2026-12-05"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        for (ingredient, date) in [
            ("rice", "2026-12-01"),
            ("salsa", "2026-12-01"),
            ("lettuce", "2026-12-04"),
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
        let result = suggest(&mut store, TODAY, 1).unwrap();
        let meal = first(&result);
        assert_eq!(
            meal["protein"]["lot"], "lot-2",
            "the cheaper chicken: {meal:#}"
        );
        assert!(
            result["rules"]["cost"]
                .as_str()
                .unwrap()
                .contains("cost weight")
        );
    }

    #[test]
    fn a_full_kitchen_still_gives_a_full_meal() {
        // Three packs of every PCSV ingredient, about 140 lots: one query
        // scoring every combination inside the store ran out of budget here.
        let mut store = kitchen_with(&[]);
        let foods = store
            .rows("MATCH (i:Ingredient) WHERE i.slot IN ['protein', 'carb', 'vegetable', 'sauce'] RETURN i.name AS name ORDER BY name", Json::Null)
            .unwrap();
        for food in &foods {
            let ingredient = food["name"].as_str().unwrap();
            crate::kitchen::add(
                &mut store,
                NewLot {
                    ingredient,
                    qty: Some(3.0),
                    date: Some("2026-12-05"),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let lots = store
            .scalar("MATCH (l:Lot) RETURN count(l)", Json::Null)
            .unwrap();
        assert!(lots.as_i64().unwrap() >= 130, "{lots}");
        let result = suggest(&mut store, TODAY, 3).unwrap();
        assert_eq!(result["missing"], json!([]), "{result:#}");
        let meal = first(&result);
        for slot in ["protein", "carb", "vegetable", "sauce"] {
            assert!(meal[slot]["lot"].is_string(), "{slot}: {meal:#}");
        }
    }

    /// The ranking as one Cypher statement, for one set of slots: a `MATCH`
    /// per slot, every combination of lots scored and ranked inside the
    /// store, one row per set of ingredients, best first. `suggest` ran this
    /// until a full kitchen took it past the store's limit of 1,000,000
    /// nested evaluation passes per statement. It stays here as the
    /// definition `Table::rank` is checked against. Parameters: those of
    /// `candidate_query`, and `$meal_budget`, `$w_waste`, `$w_taste`,
    /// `$w_variety`, `$w_time`, `$w_cost`.
    fn pattern_query(set: &[usize]) -> String {
        let mut q = String::new();
        let vars: Vec<&str> = set.iter().map(|&i| SLOTS[i].1).collect();
        for &i in set {
            let (slot, x, _) = SLOTS[i];
            q.push_str(&format!(
                "MATCH ({x}l:Lot)-[:IS|OF|PROVIDES*1..2]->({x}:Ingredient)
                 WHERE coalesce({x}l.slot, {x}.slot) = '{slot}'
                   AND {x}l.servings_left >= $servings AND {x}l.use_by >= date($today)
                   AND coalesce({x}l.bought, {x}l.made) <= date($today)
                   AND NOT {x}.animal IN $excluded AND coalesce({x}l.minutes, {x}.minutes) <= $max
                   AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }}
                   AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person {{name: $person}}) }}
                   AND NOT EXISTS {{ MATCH (:Person {{name: $person}})-[b:BORED_OF]->({x}) WHERE b.until >= date($today) }}
                   AND NOT EXISTS {{ MATCH ({x}l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient)<-[b:BORED_OF]-(:Person {{name: $person}})
                                     WHERE b.until >= date($today) }}\n"
            ));
            match slot {
                "sauce" => q.push_str("   AND (NOT s.name IN $recent_sauces OR sl.use_by <= date($today) + duration({days: $yield_days}))\n"),
                "carb" => q.push_str("   AND (NOT c.name IN $recent_carbs OR cl.use_by <= date($today) + duration({days: $yield_days}))\n"),
                "vegetable" => q.push_str("   AND (vl.kind = 'leftover' OR any(x IN v.preps WHERE x IN $preps_ok))\n"),
                _ => {}
            }
            q.push_str(&format!(
                "WITH *, reduce(acc = [], s IN [({x}l)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(src:Ingredient) | src] |
                           CASE WHEN s IN acc THEN acc ELSE acc + [s] END) AS {x}src\n"
            ));
            q.push_str(&format!(
                "WITH *, CASE WHEN size({x}src) = 0 THEN coalesce($lift[{x}.name], 0.0)
                              ELSE reduce(t = 0.0, s IN {x}src | t + coalesce($lift[s.name], 0.0)) / size({x}src) END AS {x}lift\n"
            ));
        }
        let pair_vars: Vec<(&str, &str)> = (0..vars.len())
            .flat_map(|a| ((a + 1)..vars.len()).map(move |b| (a, b)))
            .map(|(a, b)| (vars[a], vars[b]))
            .collect();
        let best_links: Vec<String> = pair_vars
            .iter()
            .map(|(a, b)| {
                format!(
                    "reduce(best = null, k IN reduce(acc = [], sa IN {a}src |
                         acc + [(sa)-[r:PAIRS_WITH]-(sb:Ingredient) WHERE sb IN {b}src |
                                {{a: {a}.name, b: {b}.name, via: [sa.name, sb.name], score: r.score, label: r.label}}]) |
                       CASE WHEN best IS NULL OR k.score > best.score
                              OR (k.score = best.score AND k.via[0] + '|' + k.via[1] < best.via[0] + '|' + best.via[1])
                            THEN k ELSE best END)"
                )
            })
            .collect();
        let lots: Vec<String> = vars.iter().map(|x| format!("{x}l")).collect();
        let prep = "CASE WHEN vl.kind = 'leftover' THEN null
                         ELSE head([y IN $preps_ok WHERE y IN v.preps AND NOT y IN $avoid_preps | y]
                                   + [y IN $preps_ok WHERE y IN v.preps | y]) END";
        let minutes: Vec<String> = vars
            .iter()
            .map(|x| {
                if *x == "v" {
                    "CASE WHEN vl.kind = 'leftover' THEN vl.minutes ELSE $prep_minutes[vprep] END"
                        .to_string()
                } else {
                    format!("coalesce({x}l.minutes, {x}.minutes)")
                }
            })
            .collect();
        let all = vars
            .iter()
            .flat_map(|x| [format!("{x}l"), x.to_string(), format!("{x}lift")])
            .collect::<Vec<_>>()
            .join(", ");
        let vprep = if vars.contains(&"v") {
            format!(", {prep} AS vprep")
        } else {
            ", null AS vprep".to_string()
        };
        q.push_str(&format!(
            "WITH {all}, [{best_links}] AS best_links{vprep}
             WITH {all}, vprep,
                  [k IN best_links | coalesce(k.score, 0.0)] AS pair_scores,
                  [k IN best_links WHERE k IS NOT NULL] AS links,
                  [l IN [{lots}] | duration.inDays(date($today), l.use_by).days] AS days,
                  [{minutes}] AS minutes,
                  [{lifts}] AS lifts,
                  reduce(t = 0.0, l IN [{lots}] | t + l.cost / l.servings) AS meal_cost
             WITH {all}, vprep, pair_scores, minutes, links, meal_cost,
                  reduce(m = 100000, d IN days | CASE WHEN d < m THEN d ELSE m END) AS days_left,
                  reduce(t = 0.0, d IN days | t + 1.0 / (1.0 + d)) AS urgency,
                  CASE WHEN size(pair_scores) = 0 THEN 0.0
                       ELSE reduce(t = 0.0, x IN pair_scores | t + x) / size(pair_scores) END AS pairing,
                  reduce(m = 0, x IN minutes | CASE WHEN x > m THEN x ELSE m END) AS meal_minutes,
                  reduce(t = 0.0, x IN lifts | t + x) / size(lifts) AS liking
             WITH {all}, vprep, days_left, pairing, meal_minutes, liking, links, meal_cost,
                  $w_waste * urgency
                  + $w_taste * CASE WHEN pairing / {full} > 1.0 THEN 1.0 ELSE pairing / {full} END
                  + $w_variety * liking
                  - $w_time * toFloat(meal_minutes) / $max
                  - $w_cost * meal_cost / $meal_budget AS score
             ORDER BY score DESC, days_left ASC, {order}
             WITH {names}, collect({{{returns}, days_left: days_left, pairing: pairing, meal_minutes: meal_minutes,
                                     liking: liking, cost: meal_cost, score: score, links: links}})[0] AS best
             RETURN {columns}, best.days_left AS days_left, best.pairing AS pairing,
                    best.meal_minutes AS meal_minutes, best.liking AS liking, best.cost AS cost, best.score AS score, best.links AS links
             ORDER BY score DESC, days_left ASC, {best_order}",
            best_links = best_links.join(", "),
            lots = lots.join(", "),
            minutes = minutes.join(", "),
            lifts = vars.iter().map(|x| format!("{x}lift")).collect::<Vec<_>>().join(", "),
            full = PAIRING_FULL,
            names = vars.iter().map(|x| format!("{x}.name AS {x}_name")).collect::<Vec<_>>().join(", "),
            returns = set
                .iter()
                .map(|&i| {
                    let (slot, x, _) = SLOTS[i];
                    let prep = if x == "v" { ", prep: vprep" } else { "" };
                    format!(
                        "{slot}: {{lot: {x}l.id, ingredient: {x}.name, leftover: {x}l.name, use_by: toString({x}l.use_by),
                           days_left: duration.inDays(date($today), {x}l.use_by).days,
                           servings_left: {x}l.servings_left, lift: {x}lift{prep}}}"
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
            columns = set.iter().map(|&i| format!("best.{0} AS {0}", SLOTS[i].0)).collect::<Vec<_>>().join(", "),
            order = lots.iter().map(|l| format!("{l}.id")).collect::<Vec<_>>().join(", "),
            best_order = set.iter().map(|&i| format!("{}.lot", SLOTS[i].0)).collect::<Vec<_>>().join(", "),
        ));
        q
    }

    /// For every set of slots on `today`, check that `Table::rank` gives the
    /// rows of `pattern_query`, to the byte. Returns how many rows the full
    /// set and all the sets had.
    fn ranked_as_the_one_query(store: &mut Store, today: &str) -> (usize, usize) {
        let asked = asked(store, today).unwrap();
        let scale = &asked.scale;
        let mut params = asked.params.clone();
        let weights = [
            ("meal_budget", scale.meal_budget),
            ("w_waste", scale.waste),
            ("w_taste", scale.taste),
            ("w_variety", scale.variety),
            ("w_time", scale.time),
            ("w_cost", scale.cost),
        ];
        for (key, value) in weights {
            params[key] = json!(value);
        }
        let (found, sources) = candidates(store, &asked.params).unwrap();
        let (mut full, mut all) = (0, 0);
        for set in slot_sets() {
            let wanted = store.rows(&pattern_query(&set), params.clone()).unwrap();
            let ranked = if set.iter().all(|&i| !found[i].is_empty()) {
                table(store, &set, &found, &sources)
                    .unwrap()
                    .rank_rows(&set, scale)
            } else {
                Vec::new()
            };
            assert_eq!(
                serde_json::to_string(&ranked).unwrap(),
                serde_json::to_string(&wanted).unwrap(),
                "{today}, slots {set:?}"
            );
            if set.len() == SLOTS.len() {
                full = wanted.len();
            }
            all += wanted.len();
        }
        (full, all)
    }

    #[test]
    fn the_ranking_is_the_one_query_it_replaced() {
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),  // lot-1
            ("chicken thighs", "2026-12-05"),  // lot-2: ties with lot-1 until lot-1 is used
            ("eggs", "2026-12-03"),            // lot-3
            ("firm tofu", "2026-12-04"),       // lot-4
            ("ground beef", "2026-12-05"),     // lot-5
            ("rice", "2026-12-01"),            // lot-6
            ("rice", "2026-12-01"),            // lot-7
            ("flour tortillas", "2026-12-02"), // lot-8
            ("spaghetti", "2026-12-02"),       // lot-9
            ("salsa", "2026-12-01"),           // lot-10
            ("soy sauce", "2026-12-01"),       // lot-11
            ("pesto", "2026-12-03"),           // lot-12
            ("lettuce", "2026-12-04"),         // lot-13
            ("broccoli", "2026-12-04"),        // lot-14
            ("carrots", "2026-12-03"),         // lot-15
            ("salt", "2026-11-01"),            // lot-16
        ]);
        // lot-17, a second shop's chicken: the same ingredient at another
        // price. Lots 18 to 20: three packs of bones, enough for a broth.
        crate::kitchen::add(
            &mut store,
            NewLot {
                ingredient: "chicken thighs",
                store: Some("Whole Foods"),
                date: Some("2026-12-05"),
                ..Default::default()
            },
        )
        .unwrap();
        crate::kitchen::add(
            &mut store,
            NewLot {
                ingredient: "pork bones",
                qty: Some(3.0),
                date: Some("2026-12-04"),
                ..Default::default()
            },
        )
        .unwrap();
        let (full, mut rows) = ranked_as_the_one_query(&mut store, TODAY);
        assert!(
            full >= 100,
            "a full kitchen with ties: {full} meals of four slots"
        );

        // Meals, ratings and leftovers: a vegetable made from two lots, a
        // sauce, and a protein made from that sauce (a leftover of a leftover).
        ate(
            &mut store,
            &["lot-3".into()],
            "2026-12-04",
            None,
            None,
            None,
        )
        .unwrap();
        learning::rate(&mut store, "meal-1", 1).unwrap();
        let stir_fry = Leftover {
            name: "chicken broccoli",
            servings: 2.0,
            slot: Some("vegetable"),
            ..Default::default()
        };
        ate(
            &mut store,
            &["lot-1".into(), "lot-14".into()],
            "2026-12-05",
            None,
            Some("sauteed"),
            Some(&stir_fry),
        )
        .unwrap();
        learning::rate(&mut store, "meal-2", 5).unwrap();
        let broth = Leftover {
            name: "pork broth",
            servings: 3.0,
            slot: Some("sauce"),
            ..Default::default()
        };
        let eaten = ate(
            &mut store,
            &["lot-18".into(), "lot-19".into(), "lot-20".into()],
            "2026-12-05",
            None,
            None,
            Some(&broth),
        )
        .unwrap();
        let broth_lot = eaten["leftover"]["lot"].as_str().unwrap().to_string();
        let soup = Leftover {
            name: "tofu soup",
            servings: 1.0,
            slot: Some("protein"),
            ..Default::default()
        };
        ate(
            &mut store,
            &[broth_lot, "lot-4".into()],
            TODAY,
            None,
            None,
            Some(&soup),
        )
        .unwrap();
        // The last meal: its sauce and carb rotate out, its prep is avoided.
        ate(
            &mut store,
            &["lot-6".into(), "lot-10".into(), "lot-13".into()],
            TODAY,
            None,
            Some("fresh"),
            None,
        )
        .unwrap();
        // The second rice is about to spoil, so the rotation yields to it.
        store
            .run(
                "MATCH (l:Lot {id: 'lot-7'}) SET l.use_by = date('2026-12-07')",
                Json::Null,
            )
            .unwrap();
        learning::dislike(&mut store, "ground beef").unwrap();
        learning::bored(&mut store, "spaghetti", TODAY, 2).unwrap();
        // What can fill a slot on a day: leftovers by their own name.
        let filling = |store: &mut Store, today: &str| -> Vec<String> {
            let params = asked(store, today).unwrap().params;
            let (found, _) = candidates(store, &params).unwrap();
            found
                .iter()
                .flatten()
                .map(|lot| {
                    lot.pick["leftover"]
                        .as_str()
                        .unwrap_or(&lot.ingredient)
                        .to_string()
                })
                .collect()
        };
        let has = |names: &[String], what: &str| names.iter().any(|name| name == what);
        let now = filling(&mut store, TODAY);
        assert!(
            has(&now, "tofu soup") && has(&now, "chicken broccoli"),
            "the leftovers take part: {now:?}"
        );
        assert!(
            has(&now, "rice") && !has(&now, "salsa") && !has(&now, "pork broth"),
            "the rotation yields only to the rice about to spoil: {now:?}"
        );
        assert!(
            !has(&now, "ground beef") && !has(&now, "spaghetti"),
            "what is disliked or bored of stays out: {now:?}"
        );
        assert!(
            has(&filling(&mut store, "2026-12-07"), "pork broth"),
            "a day later the broth is about to spoil too"
        );

        // The days after, as the lots run out and the sets get simpler.
        let mut leftovers = false;
        for today in [
            TODAY,
            "2026-12-07",
            "2026-12-08",
            "2026-12-10",
            "2026-12-13",
            "2026-12-20",
            "2027-03-01",
        ] {
            let (full, all) = ranked_as_the_one_query(&mut store, today);
            leftovers |= today == TODAY && full > 0;
            rows += all;
        }
        assert!(
            leftovers,
            "the kitchen with leftovers still fills four slots on {TODAY}"
        );
        assert!(rows >= 900, "{rows} rows compared");
    }

    #[test]
    fn an_empty_kitchen_has_no_meal() {
        let mut store = kitchen_with(&[]);
        assert_eq!(
            suggest(&mut store, TODAY, 1).unwrap_err().code(),
            "MEAL_NOT_FOUND"
        );
    }

    #[test]
    fn a_leftover_counts_in_its_own_slot() {
        // Pork bones take 8 hours, so they never fill a quick meal; the broth
        // made from them is a sauce that reheats in minutes.
        let mut store = kitchen_with(&[
            ("pork bones", "2026-12-05"), // lot-1
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-01"),
            ("broccoli", "2026-12-04"),
        ]);
        let broth = Leftover {
            name: "pork broth",
            servings: 4.0,
            slot: Some("sauce"),
            ..Default::default()
        };
        let eaten = ate(
            &mut store,
            &["lot-1".into()],
            "2026-12-05",
            None,
            None,
            Some(&broth),
        )
        .unwrap();
        let lot = eaten["leftover"]["lot"].as_str().unwrap().to_string();
        let result = suggest(&mut store, TODAY, 1).unwrap();
        assert_eq!(result["missing"], json!([]), "{result:#}");
        let meal = first(&result);
        assert_eq!(meal["sauce"]["lot"], lot.as_str());
        assert_eq!(meal["sauce"]["leftover"], "pork broth");
        assert_eq!(
            name(meal, "sauce"),
            "pork bones",
            "a leftover pairs as what it provides"
        );
        assert_eq!(
            meal["protein"]["leftover"],
            Json::Null,
            "a bought lot has no leftover name"
        );
        assert!(meal["minutes"].as_i64().unwrap() <= 20);

        // A vegetarian never gets a leftover made from meat, whatever it provides.
        let mut store = kitchen_with(&[
            ("chicken thighs", "2026-12-05"),
            ("rice", "2026-12-05"),
            ("eggs", "2026-12-05"),
        ]);
        let bowl = Leftover {
            name: "chicken rice",
            servings: 2.0,
            slot: Some("carb"),
            ..Default::default()
        };
        meals::ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            None,
            Some(&bowl),
        )
        .unwrap();
        profile::set(
            &mut store,
            &profile::Answers {
                diet: Some("vegetarian"),
                ..Default::default()
            },
        )
        .unwrap();
        let result = suggest(&mut store, TODAY, 5).unwrap();
        for meal in result["meals"].as_array().unwrap() {
            assert_ne!(meal["carb"]["leftover"], "chicken rice", "{meal:#}");
        }
    }
}
