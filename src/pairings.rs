//! Ingredient pairings from the Epicure MCP (https://github.com/KAIKAKU-AI/epicure-mcp).
//!
//! `refresh` asks Epicure's `pairing_score` tool about every pair of
//! catalogue ingredients in different slots and saves the answers to
//! `data/pairings.csv`, a row at a time, so a stopped run resumes. `load`
//! puts the saved pairs in the graph as `(Ingredient)-[:PAIRS_WITH]->(Ingredient)`.

use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "fetch")]
use std::fs::OpenOptions;
#[cfg(feature = "fetch")]
use std::io::Write;
use std::path::Path;
#[cfg(feature = "fetch")]
use std::thread::sleep;
#[cfg(feature = "fetch")]
use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::catalog::Ingredient;
use crate::error::{Error, Result};
use crate::store::Store;

/// The pairings file `pvsc pairings refresh` writes by default.
pub const DEFAULT_PAIRINGS: &str = "data/pairings.csv";

/// The committed pairings, built into the binary.
pub const BUILT_IN: &str = include_str!("../data/pairings.csv");
/// The Epicure MCP server `pvsc pairings refresh` asks for flavour pairings.
pub const EPICURE_URL: &str = "https://epicure-mcp.kaikaku.ai/mcp";
const HEADER: &str = "a,b,score,label,source";

/// How well two ingredients go together: one row of `data/pairings.csv`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Pairing {
    pub a: String,
    pub b: String,
    pub score: f64,
    pub label: String,
    pub source: String,
}

/// Every pair of ingredients in different slots, in catalogue order.
pub fn cross_slot_pairs(ingredients: &[Ingredient]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for (i, a) in ingredients.iter().enumerate() {
        for b in &ingredients[i + 1..] {
            if a.slot != b.slot {
                pairs.push((a.name.clone(), b.name.clone()));
            }
        }
    }
    pairs
}

/// Parse a pairings CSV (`a,b,score,label,source`).
pub fn parse_csv(text: &str) -> Result<Vec<Pairing>> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let mut out = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let record = record.map_err(|e| Error::Csv(e.to_string()))?;
        let field = |i: usize| record.get(i).unwrap_or("").to_string();
        // Epicure's scores are similarities: a few in the saved file are
        // slightly below zero, none above one.
        let score = field(2)
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && (-1.0..=1.0).contains(s))
            .ok_or_else(|| {
                Error::Csv(format!(
                    "pairings line {}, column score: must be a number from -1 to 1",
                    index + 2
                ))
            })?;
        out.push(Pairing {
            a: field(0),
            b: field(1),
            score,
            label: field(3),
            source: field(4),
        });
    }
    Ok(out)
}

fn csv_line(p: &Pairing) -> Result<String> {
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .from_writer(vec![]);
    writer
        .write_record([&p.a, &p.b, &p.score.to_string(), &p.label, &p.source])
        .map_err(|e| Error::Csv(e.to_string()))?;
    let bytes = writer.into_inner().map_err(|e| Error::Csv(e.to_string()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Write pairings as the whole file.
pub fn write_csv(path: &Path, pairings: &[Pairing]) -> Result<()> {
    let mut text = format!("{HEADER}\n");
    for p in pairings {
        text.push_str(&csv_line(p)?);
    }
    std::fs::write(path, text)?;
    Ok(())
}

/// How many partners each ingredient keeps in each other slot.
pub const STRONG_PER_SLOT: usize = 3;

/// The strong pairs: a pair is kept when it is among the
/// `STRONG_PER_SLOT` best for either of its ingredients against the other
/// ingredient's slot (best score first, ties by the partner's name). Epicure
/// scores every cross-slot pair, so without this cut every ingredient would
/// link to every other and a link would say nothing. Pairs naming an
/// ingredient missing from `slot_of` are dropped. Keeps the input order.
pub fn strong(pairings: &[Pairing], slot_of: &BTreeMap<String, String>) -> Vec<Pairing> {
    // (ingredient, partner's slot) -> (score, partner, pair index)
    type Partners<'pairs> = Vec<(f64, &'pairs str, usize)>;
    let mut groups: BTreeMap<(&str, &str), Partners> = BTreeMap::new();
    for (n, p) in pairings.iter().enumerate() {
        let (Some(sa), Some(sb)) = (slot_of.get(&p.a), slot_of.get(&p.b)) else {
            continue;
        };
        groups
            .entry((&p.a, sb))
            .or_default()
            .push((p.score, &p.b, n));
        groups
            .entry((&p.b, sa))
            .or_default()
            .push((p.score, &p.a, n));
    }
    let mut keep = BTreeSet::new();
    for group in groups.values_mut() {
        group.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(y.1)));
        keep.extend(group.iter().take(STRONG_PER_SLOT).map(|x| x.2));
    }
    keep.into_iter().map(|n| pairings[n].clone()).collect()
}

/// Put the strong saved pairings in the graph as `PAIRS_WITH`, replacing the
/// links already there. Reports how many pairs were scored, how many loaded,
/// how many named an ingredient the graph does not have, and which
/// ingredients end with no link to some other slot.
pub fn load(store: &mut Store, pairings: &[Pairing]) -> Result<Json> {
    let slot_of: BTreeMap<String, String> = store
        .rows(
            "MATCH (i:Ingredient) RETURN i.name AS name, i.slot AS slot",
            Json::Null,
        )?
        .into_iter()
        .filter_map(|r| {
            Some((
                r["name"].as_str()?.to_string(),
                r["slot"].as_str()?.to_string(),
            ))
        })
        .collect();
    let known = pairings
        .iter()
        .filter(|p| slot_of.contains_key(&p.a) && slot_of.contains_key(&p.b))
        .count();
    let rows: Vec<Json> = strong(pairings, &slot_of)
        .iter()
        .map(
            |p| json!({"a": p.a, "b": p.b, "score": p.score, "label": p.label, "source": p.source}),
        )
        .collect();
    store.run("MATCH ()-[p:PAIRS_WITH]->() DELETE p", Json::Null)?;
    let loaded = store.scalar(
        "UNWIND $rows AS r
         MATCH (a:Ingredient {name: r.a}), (b:Ingredient {name: r.b})
         CREATE (a)-[p:PAIRS_WITH {score: r.score, label: r.label, source: r.source}]->(b)
         RETURN count(p) AS loaded",
        json!({"rows": rows}),
    )?;
    let without = store.rows(
        "MATCH (i:Ingredient) WITH collect(DISTINCT i.slot) AS slots
         MATCH (i:Ingredient)
         UNWIND [s IN slots WHERE s <> i.slot] AS other
         WITH i, other
         WHERE NOT EXISTS { MATCH (i)-[:PAIRS_WITH]-(o:Ingredient) WHERE o.slot = other }
         WITH i.name AS ingredient, collect(other) AS slots
         RETURN ingredient, slots ORDER BY ingredient",
        Json::Null,
    )?;
    Ok(json!({
        "scored": pairings.len(),
        "loaded": loaded,
        "skipped": pairings.len() - known,
        "per_slot": STRONG_PER_SLOT,
        "without_links": without,
    }))
}

/// What Epicure said about one pair.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Scored {
        score: f64,
        label: String,
    },
    /// Epicure could not resolve this ingredient name.
    Unknown(String),
}

/// Read a `tools/call` reply to `pairing_score`. The body is server-sent
/// events (`data: {...}` lines) or plain JSON.
pub fn parse_reply(body: &str) -> Result<Reply> {
    let payload = if body.trim_start().starts_with('{') {
        body.trim().to_string()
    } else {
        body.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("")
    };
    let message: Json = serde_json::from_str(&payload)
        .map_err(|e| Error::Http(format!("Epicure reply is not JSON ({e}): {payload:.200}")))?;
    if let Some(error) = message.get("error") {
        return Err(Error::Http(format!("Epicure error: {error}")));
    }
    let result = &message["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    if result["isError"] == json!(true) {
        const MARK: &str = "Could not resolve ingredient '";
        if let Some(start) = text.find(MARK) {
            let rest = &text[start + MARK.len()..];
            let name = rest.split('\'').next().unwrap_or(rest);
            return Ok(Reply::Unknown(name.to_string()));
        }
        return Err(Error::Http(format!("Epicure tool error: {text}")));
    }
    let data: Json = serde_json::from_str(text)
        .map_err(|e| Error::Http(format!("pairing_score text is not JSON ({e}): {text:.200}")))?;
    let score = data["pairing_score"]
        .as_f64()
        .ok_or_else(|| Error::Http(format!("pairing_score missing: {text:.200}")))?;
    Ok(Reply::Scored {
        score,
        label: data["percentile_label"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    })
}

/// One HTTP answer from Epicure.
#[cfg(feature = "fetch")]
struct Answer {
    status: u16,
    session: Option<String>,
    /// Seconds to wait, from the `retry-after` header of a 429.
    retry_after: Option<u64>,
    body: String,
}

/// A Streamable HTTP session with the Epicure MCP server.
#[cfg(feature = "fetch")]
pub struct Epicure {
    agent: ureq::Agent,
    url: String,
    session: String,
    next_id: u64,
}

#[cfg(feature = "fetch")]
impl Epicure {
    /// Open a session with the Epicure server at `url`.
    pub fn connect(url: &str) -> Result<Epicure> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        let mut epicure = Epicure {
            agent,
            url: url.to_string(),
            session: String::new(),
            next_id: 1,
        };
        epicure.initialize()?;
        Ok(epicure)
    }

    fn initialize(&mut self) -> Result<()> {
        let init = json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "pvsc", "version": env!("CARGO_PKG_VERSION")}},
        });
        let answer = self.post(&init, None)?;
        if answer.status != 200 {
            return Err(Error::Http(format!(
                "Epicure initialize answered HTTP {}: {:.200}",
                answer.status, answer.body
            )));
        }
        self.session = answer
            .session
            .ok_or_else(|| Error::Http("Epicure gave no mcp-session-id".into()))?;
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let answer = self.post(&note, Some(&self.session))?;
        if !(200..300).contains(&answer.status) {
            return Err(Error::Http(format!(
                "Epicure initialized notification answered HTTP {}: {:.200}",
                answer.status, answer.body
            )));
        }
        Ok(())
    }

    fn post(&self, message: &Json, session: Option<&str>) -> Result<Answer> {
        let mut request = self
            .agent
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(s) = session {
            request = request.header("mcp-session-id", s);
        }
        let mut response = request
            .send(message.to_string())
            .map_err(|e| Error::Http(e.to_string()))?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let (session, retry_after) = (
            header("mcp-session-id"),
            header("retry-after").and_then(|s| s.parse().ok()),
        );
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| Error::Http(e.to_string()))?;
        Ok(Answer {
            status,
            session,
            retry_after,
            body,
        })
    }

    /// Score one pair, waiting out rate limits (HTTP 429) and opening a new
    /// session if the old one expired (HTTP 404).
    pub fn score(&mut self, a: &str, b: &str) -> Result<Reply> {
        let mut backoff = 2u64;
        for _ in 0..8 {
            self.next_id += 1;
            let call = json!({
                "jsonrpc": "2.0", "id": self.next_id, "method": "tools/call",
                "params": {"name": "pairing_score", "arguments": {"ingredient_a": a, "ingredient_b": b}},
            });
            let answer = self.post(&call, Some(&self.session))?;
            match answer.status {
                200 => return parse_reply(&answer.body),
                429 => {
                    sleep(Duration::from_secs(answer.retry_after.unwrap_or(backoff)));
                    backoff = (backoff * 2).min(120);
                }
                404 => self.initialize()?,
                status => {
                    return Err(Error::Http(format!(
                        "Epicure answered HTTP {status}: {:.200}",
                        answer.body
                    )));
                }
            }
        }
        Err(Error::Http(
            "Epicure kept rate-limiting after 8 tries".into(),
        ))
    }
}

/// How a refresh went.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RefreshReport {
    pub pairs: usize,
    pub already_saved: usize,
    pub scored: usize,
    /// Catalogue ingredients Epicure could not resolve; no rows for them.
    pub unknown: Vec<String>,
}

/// Score every cross-slot pair not yet in `path`, appending each answer as it
/// comes, then rewrite the file in catalogue order without pairs that left the
/// catalogue. `progress(done, todo)` is called after each pair.
#[cfg(feature = "fetch")]
pub fn refresh(
    ingredients: &[Ingredient],
    path: &Path,
    url: &str,
    delay: Duration,
    mut progress: impl FnMut(usize, usize),
) -> Result<RefreshReport> {
    let pairs = cross_slot_pairs(ingredients);
    let saved = if path.exists() {
        parse_csv(&std::fs::read_to_string(path)?)?
    } else {
        vec![]
    };
    let mut done: BTreeMap<(String, String), Pairing> = saved
        .into_iter()
        .map(|p| ((p.a.clone(), p.b.clone()), p))
        .collect();
    let epicure_name: BTreeMap<&str, &str> = ingredients
        .iter()
        .map(|i| (i.name.as_str(), i.epicure.as_str()))
        .collect();
    let already_saved = pairs.iter().filter(|p| done.contains_key(*p)).count();
    let todo: Vec<&(String, String)> = pairs.iter().filter(|p| !done.contains_key(*p)).collect();

    let mut unknown_epicure: BTreeSet<String> = BTreeSet::new();
    let mut scored = 0;
    if !todo.is_empty() {
        let fresh = !path.exists() || std::fs::metadata(path)?.len() == 0;
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        if fresh {
            writeln!(file, "{HEADER}")?;
        }
        let mut epicure = Epicure::connect(url)?;
        for (n, (a, b)) in todo.iter().enumerate() {
            let (ea, eb) = (epicure_name[a.as_str()], epicure_name[b.as_str()]);
            if !unknown_epicure.contains(ea) && !unknown_epicure.contains(eb) {
                match epicure.score(ea, eb)? {
                    Reply::Scored { score, label } => {
                        let p = Pairing {
                            a: a.clone(),
                            b: b.clone(),
                            score,
                            label,
                            source: "epicure".into(),
                        };
                        file.write_all(csv_line(&p)?.as_bytes())?;
                        file.flush()?;
                        done.insert((a.clone(), b.clone()), p);
                        scored += 1;
                    }
                    Reply::Unknown(name) => {
                        unknown_epicure.insert(name);
                    }
                }
                sleep(delay);
            }
            progress(n + 1, todo.len());
        }
    }
    let ordered: Vec<Pairing> = pairs.iter().filter_map(|p| done.get(p).cloned()).collect();
    write_csv(path, &ordered)?;
    let unknown = ingredients
        .iter()
        .filter(|i| unknown_epicure.contains(&i.epicure))
        .map(|i| i.name.clone())
        .collect();
    Ok(RefreshReport {
        pairs: pairs.len(),
        already_saved,
        scored,
        unknown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;

    // Recorded from Epicure 1.29.0 on 2026-12-06.
    const SCORED: &str = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\n  \\\"resolved_a\\\": \\\"chicken\\\",\\n  \\\"resolved_b\\\": \\\"garlic\\\",\\n  \\\"pairing_score\\\": 0.3444,\\n  \\\"percentile_label\\\": \\\"very high (>=p90)\\\",\\n  \\\"all_pairs_range\\\": {\\n    \\\"p10\\\": 0.0197,\\n    \\\"p25\\\": 0.0521,\\n    \\\"median\\\": 0.092,\\n    \\\"p75\\\": 0.1392,\\n    \\\"p90\\\": 0.1899\\n  }\\n}\"}],\"isError\":false}}\n\n";
    const UNKNOWN: &str = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"Error executing tool pairing_score: Could not resolve ingredient 'chicken thigh'\"}],\"isError\":true}}\n\n";

    #[test]
    fn parses_a_scored_reply() {
        assert_eq!(
            parse_reply(SCORED).unwrap(),
            Reply::Scored {
                score: 0.3444,
                label: "very high (>=p90)".into()
            }
        );
    }

    #[test]
    fn parses_an_unknown_ingredient_reply() {
        assert_eq!(
            parse_reply(UNKNOWN).unwrap(),
            Reply::Unknown("chicken thigh".into())
        );
    }

    #[test]
    fn a_json_rpc_error_is_an_http_error() {
        let err =
            parse_reply(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad"}}"#)
                .unwrap_err();
        assert_eq!(err.code(), "HTTP_ERROR");
    }

    #[test]
    fn only_cross_slot_pairs_are_asked() {
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        let pairs = cross_slot_pairs(&ingredients);
        let slot: BTreeMap<_, _> = ingredients
            .iter()
            .map(|i| (i.name.clone(), i.slot.clone()))
            .collect();
        assert!(pairs.iter().all(|(a, b)| slot[a] != slot[b]));
        let n = ingredients.len();
        let same: usize = catalog::SLOTS
            .iter()
            .map(|s| ingredients.iter().filter(|i| i.slot == *s).count())
            .map(|k| k * (k - 1) / 2)
            .sum();
        assert_eq!(pairs.len(), n * (n - 1) / 2 - same);
    }

    #[test]
    fn saved_pairings_load_as_pairs_with() {
        let mut store = Store::open(":memory:").unwrap();
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        catalog::load(&mut store, &ingredients).unwrap();
        let text = "a,b,score,label,source\nchicken thighs,rice,0.25,very high (>=p90),epicure\nchicken thighs,nope,0.1,moderate,epicure\n";
        let pairings = parse_csv(text).unwrap();
        let report = load(&mut store, &pairings).unwrap();
        assert_eq!(report["loaded"], json!(1));
        assert_eq!(report["skipped"], json!(1));
        let score = store
            .scalar("MATCH (:Ingredient {name: 'rice'})-[p:PAIRS_WITH]-(:Ingredient {name: 'chicken thighs'}) RETURN p.score", Json::Null)
            .unwrap();
        assert_eq!(score, json!(0.25));
    }

    fn pair(a: &str, b: &str, score: f64) -> Pairing {
        Pairing {
            a: a.into(),
            b: b.into(),
            score,
            label: String::new(),
            source: "test".into(),
        }
    }

    #[test]
    fn strong_keeps_the_best_three_for_either_side_ties_by_name() {
        let slots = [
            ("p", "protein"),
            ("q", "protein"),
            ("r", "protein"),
            ("t", "protein"),
            ("a", "carb"),
            ("b", "carb"),
            ("c", "carb"),
            ("d", "carb"),
            ("e", "carb"),
        ];
        let slot_of: BTreeMap<String, String> = slots
            .iter()
            .map(|(n, s)| (n.to_string(), s.to_string()))
            .collect();
        // p's best three carbs: a, c, then b over e by name (both 0.3).
        // d's best three proteins: r and t (0.3), q (0.2); p (0.1) is fourth.
        // e has only p, so p-e is e's best and stays although p ranks it fourth.
        let pairs = vec![
            pair("p", "a", 0.5),
            pair("p", "b", 0.3),
            pair("p", "c", 0.4),
            pair("p", "d", 0.1),
            pair("p", "e", 0.3),
            pair("q", "d", 0.2),
            pair("r", "d", 0.3),
            pair("t", "d", 0.3),
            pair("x", "a", 0.9),
        ];
        let kept = strong(&pairs, &slot_of);
        let kept: Vec<(&str, &str)> = kept.iter().map(|p| (p.a.as_str(), p.b.as_str())).collect();
        assert_eq!(
            kept,
            [
                ("p", "a"),
                ("p", "b"),
                ("p", "c"),
                ("p", "e"),
                ("q", "d"),
                ("r", "d"),
                ("t", "d")
            ]
        );
    }

    #[test]
    fn only_strong_links_load_from_the_saved_pairings() {
        let mut store = Store::open(":memory:").unwrap();
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        catalog::load(&mut store, &ingredients).unwrap();
        let saved = parse_csv(include_str!("../data/pairings.csv")).unwrap();
        let report = load(&mut store, &saved).unwrap();
        let loaded = report["loaded"].as_u64().unwrap() as usize;
        assert_eq!(report["scored"], json!(saved.len()));
        assert!(
            loaded < saved.len() / 2,
            "{loaded} of {} is not a cut",
            saved.len()
        );
        assert_eq!(
            store
                .scalar("MATCH ()-[p:PAIRS_WITH]->() RETURN count(p)", Json::Null)
                .unwrap(),
            json!(loaded)
        );
        // Every link is among the three best for one of its ends against the other's slot.
        let weak = store
            .scalar(
                "MATCH (a:Ingredient)-[r:PAIRS_WITH]->(b:Ingredient)
                 WITH a, b, r,
                      COUNT { MATCH (a)-[x:PAIRS_WITH]-(o:Ingredient) WHERE o.slot = b.slot AND x.score > r.score } AS above_for_a,
                      COUNT { MATCH (b)-[x:PAIRS_WITH]-(o:Ingredient) WHERE o.slot = a.slot AND x.score > r.score } AS above_for_b
                 WHERE above_for_a >= 3 AND above_for_b >= 3
                 RETURN count(*)",
                Json::Null,
            )
            .unwrap();
        assert_eq!(weak, json!(0));
        // Loading again replaces the links instead of adding to them.
        let again = load(&mut store, &saved).unwrap();
        assert_eq!(again["loaded"], report["loaded"]);
        assert_eq!(
            store
                .scalar("MATCH ()-[p:PAIRS_WITH]->() RETURN count(p)", Json::Null)
                .unwrap(),
            json!(loaded)
        );
        // Ingredients Epicure scored have links to every other slot.
        let scored: BTreeSet<&str> = saved
            .iter()
            .flat_map(|p| [p.a.as_str(), p.b.as_str()])
            .collect();
        for row in report["without_links"].as_array().unwrap() {
            assert!(
                !scored.contains(row["ingredient"].as_str().unwrap()),
                "{row}"
            );
        }
    }

    #[test]
    fn a_score_that_is_not_a_finite_similarity_is_refused() {
        let head = "a,b,score,label,source\nrice,salsa,0.2,high,epicure\n";
        for bad in ["NaN", "inf", "-inf", "1.5", "-2", "x"] {
            let err = parse_csv(&format!("{head}rice,lettuce,{bad},high,epicure\n"))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("line 3") && err.contains("score"),
                "{bad}: {err}"
            );
        }
        assert_eq!(
            parse_csv(&format!("{head}rice,lettuce,-0.03,low,epicure\n"))
                .unwrap()
                .len(),
            2,
            "a small negative score is kept"
        );
    }

    #[test]
    fn csv_round_trips_through_the_file() {
        let path = std::env::temp_dir().join(format!("pvsc-pairings-{}.csv", std::process::id()));
        let rows = vec![Pairing {
            a: "a, b".into(),
            b: "c".into(),
            score: 0.5,
            label: "high".into(),
            source: "epicure".into(),
        }];
        write_csv(&path, &rows).unwrap();
        assert_eq!(
            parse_csv(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            rows
        );
        std::fs::remove_file(path).unwrap();
    }
}
