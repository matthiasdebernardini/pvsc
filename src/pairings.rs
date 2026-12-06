//! Ingredient pairings from the Epicure MCP (https://github.com/KAIKAKU-AI/epicure-mcp).
//!
//! `refresh` asks Epicure's `pairing_score` tool about every pair of
//! catalogue ingredients in different slots and saves the answers to
//! `data/pairings.csv`, a row at a time, so a stopped run resumes. `load`
//! puts the saved pairs in the graph as `(Ingredient)-[:PAIRS_WITH]->(Ingredient)`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value as Json, json};

use crate::catalog::Ingredient;
use crate::error::{Error, Result};
use crate::store::Store;

pub const DEFAULT_PAIRINGS: &str = "data/pairings.csv";
pub const EPICURE_URL: &str = "https://epicure-mcp.kaikaku.ai/mcp";
const HEADER: &str = "a,b,score,label,source";

#[derive(Debug, Clone, PartialEq)]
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

pub fn parse_csv(text: &str) -> Result<Vec<Pairing>> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let mut out = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let record = record.map_err(|e| Error::Csv(e.to_string()))?;
        let field = |i: usize| record.get(i).unwrap_or("").to_string();
        let score = field(2)
            .parse()
            .map_err(|_| Error::Csv(format!("line {}, column score: not a number", index + 2)))?;
        out.push(Pairing { a: field(0), b: field(1), score, label: field(3), source: field(4) });
    }
    Ok(out)
}

fn csv_line(p: &Pairing) -> Result<String> {
    let mut writer = csv::WriterBuilder::new().has_headers(false).from_writer(vec![]);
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

/// Put saved pairings in the graph. Pairs naming an ingredient the graph does
/// not have are skipped and counted.
pub fn load(store: &mut Store, pairings: &[Pairing]) -> Result<Json> {
    let rows: Vec<Json> = pairings
        .iter()
        .map(|p| json!({"a": p.a, "b": p.b, "score": p.score, "label": p.label, "source": p.source}))
        .collect();
    let loaded = store.scalar(
        "UNWIND $rows AS r
         MATCH (a:Ingredient {name: r.a}), (b:Ingredient {name: r.b})
         MERGE (a)-[p:PAIRS_WITH]->(b)
         SET p.score = r.score, p.label = r.label, p.source = r.source
         RETURN count(p) AS loaded",
        json!({"rows": rows}),
    )?;
    let loaded = loaded.as_i64().unwrap_or(0);
    Ok(json!({"pairings": loaded, "skipped": rows.len() as i64 - loaded}))
}

/// What Epicure said about one pair.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Scored { score: f64, label: String },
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
    let message: Json =
        serde_json::from_str(&payload).map_err(|e| Error::Http(format!("Epicure reply is not JSON ({e}): {payload:.200}")))?;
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
    let data: Json =
        serde_json::from_str(text).map_err(|e| Error::Http(format!("pairing_score text is not JSON ({e}): {text:.200}")))?;
    let score = data["pairing_score"]
        .as_f64()
        .ok_or_else(|| Error::Http(format!("pairing_score missing: {text:.200}")))?;
    Ok(Reply::Scored { score, label: data["percentile_label"].as_str().unwrap_or_default().to_string() })
}

/// One HTTP answer from Epicure.
struct Answer {
    status: u16,
    session: Option<String>,
    /// Seconds to wait, from the `retry-after` header of a 429.
    retry_after: Option<u64>,
    body: String,
}

/// A Streamable HTTP session with the Epicure MCP server.
pub struct Epicure {
    agent: ureq::Agent,
    url: String,
    session: String,
    next_id: u64,
}

impl Epicure {
    pub fn connect(url: &str) -> Result<Epicure> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        let mut epicure = Epicure { agent, url: url.to_string(), session: String::new(), next_id: 1 };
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
            return Err(Error::Http(format!("Epicure initialize answered HTTP {}: {:.200}", answer.status, answer.body)));
        }
        self.session = answer.session.ok_or_else(|| Error::Http("Epicure gave no mcp-session-id".into()))?;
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
        let mut response = request.send(message.to_string()).map_err(|e| Error::Http(e.to_string()))?;
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        let (session, retry_after) = (header("mcp-session-id"), header("retry-after").and_then(|s| s.parse().ok()));
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().map_err(|e| Error::Http(e.to_string()))?;
        Ok(Answer { status, session, retry_after, body })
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
                status => return Err(Error::Http(format!("Epicure answered HTTP {status}: {:.200}", answer.body))),
            }
        }
        Err(Error::Http("Epicure kept rate-limiting after 8 tries".into()))
    }
}

/// How a refresh went.
#[derive(Debug, Clone, PartialEq)]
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
pub fn refresh(
    ingredients: &[Ingredient],
    path: &Path,
    url: &str,
    delay: Duration,
    mut progress: impl FnMut(usize, usize),
) -> Result<RefreshReport> {
    let pairs = cross_slot_pairs(ingredients);
    let saved = if path.exists() { parse_csv(&std::fs::read_to_string(path)?)? } else { vec![] };
    let mut done: BTreeMap<(String, String), Pairing> =
        saved.into_iter().map(|p| ((p.a.clone(), p.b.clone()), p)).collect();
    let epicure_name: BTreeMap<&str, &str> = ingredients.iter().map(|i| (i.name.as_str(), i.epicure.as_str())).collect();
    let already_saved = pairs.iter().filter(|p| done.contains_key(*p)).count();
    let todo: Vec<&(String, String)> = pairs.iter().filter(|p| !done.contains_key(*p)).collect();

    let mut unknown_epicure: BTreeSet<String> = BTreeSet::new();
    let mut scored = 0;
    if !todo.is_empty() {
        let fresh = !path.exists() || std::fs::metadata(path)?.len() == 0;
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
        if fresh {
            writeln!(file, "{HEADER}")?;
        }
        let mut epicure = Epicure::connect(url)?;
        for (n, (a, b)) in todo.iter().enumerate() {
            let (ea, eb) = (epicure_name[a.as_str()], epicure_name[b.as_str()]);
            if !unknown_epicure.contains(ea) && !unknown_epicure.contains(eb) {
                match epicure.score(ea, eb)? {
                    Reply::Scored { score, label } => {
                        let p = Pairing { a: a.clone(), b: b.clone(), score, label, source: "epicure".into() };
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
    Ok(RefreshReport { pairs: pairs.len(), already_saved, scored, unknown })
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
        assert_eq!(parse_reply(SCORED).unwrap(), Reply::Scored { score: 0.3444, label: "very high (>=p90)".into() });
    }

    #[test]
    fn parses_an_unknown_ingredient_reply() {
        assert_eq!(parse_reply(UNKNOWN).unwrap(), Reply::Unknown("chicken thigh".into()));
    }

    #[test]
    fn a_json_rpc_error_is_an_http_error() {
        let err = parse_reply(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad"}}"#).unwrap_err();
        assert_eq!(err.code(), "HTTP_ERROR");
    }

    #[test]
    fn only_cross_slot_pairs_are_asked() {
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        let pairs = cross_slot_pairs(&ingredients);
        let slot: BTreeMap<_, _> = ingredients.iter().map(|i| (i.name.clone(), i.slot.clone())).collect();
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
        assert_eq!(load(&mut store, &pairings).unwrap(), json!({"pairings": 1, "skipped": 1}));
        let score = store
            .scalar("MATCH (:Ingredient {name: 'rice'})-[p:PAIRS_WITH]-(:Ingredient {name: 'chicken thighs'}) RETURN p.score", Json::Null)
            .unwrap();
        assert_eq!(score, json!(0.25));
    }

    #[test]
    fn csv_round_trips_through_the_file() {
        let path = std::env::temp_dir().join(format!("pvsc-pairings-{}.csv", std::process::id()));
        let rows = vec![Pairing { a: "a, b".into(), b: "c".into(), score: 0.5, label: "high".into(), source: "epicure".into() }];
        write_csv(&path, &rows).unwrap();
        assert_eq!(parse_csv(&std::fs::read_to_string(&path).unwrap()).unwrap(), rows);
        std::fs::remove_file(path).unwrap();
    }
}
