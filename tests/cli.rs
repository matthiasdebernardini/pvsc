//! The `pvsc` binary run as a judge runs it: from any directory, against
//! stores on disk, each answer one JSON envelope.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value as Json;

/// A fresh, empty temp directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pvsc-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run `pvsc` in `dir` with `PVSC_DB` set to `env_db` (unset when `None`):
/// its exit code and its envelope.
fn run_in(dir: &Path, env_db: Option<&Path>, args: &[&str]) -> (i32, Json) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pvsc"));
    cmd.current_dir(dir).env_remove("PVSC_DB").args(args);
    if let Some(db) = env_db {
        cmd.env("PVSC_DB", db);
    }
    let out = cmd.output().unwrap();
    let envelope = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().unwrap_or(-1), envelope)
}

/// Run `pvsc` in `dir` and answer the result of a success.
fn ok(dir: &Path, args: &[&str]) -> Json {
    let (code, envelope) = run_in(dir, None, args);
    assert_eq!(code, 0, "{args:?}: {envelope}");
    envelope["result"].clone()
}

fn db_flag(db: &Path) -> String {
    format!("--db={}", db.display())
}

/// A store with a week of simulated kitchen in it: trips, lots, meals,
/// ratings, leftovers and binnings. Its last day is 2026-12-13.
fn simulated(dir: &Path) -> PathBuf {
    let db = dir.join("kitchen.rl");
    ok(
        dir,
        &["simulate", "--start=2026-12-07", "--weeks=1", &db_flag(&db)],
    );
    db
}

/// A next action's command line with its template filled from its params
/// (a value, else a default); an optional `[...]` part with nothing to fill
/// it is left out, and `<name...>` takes its value's words as arguments.
fn fill(action: &Json) -> Vec<String> {
    let params = &action["params"];
    let value = |name: &str| -> Option<String> {
        let p = &params[name];
        let v = if p["value"].is_null() {
            &p["default"]
        } else {
            &p["value"]
        };
        match v {
            Json::Null => None,
            Json::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        }
    };
    let mut args = Vec::new();
    for token in action["command"]
        .as_str()
        .unwrap()
        .split_whitespace()
        .skip(1)
    {
        let optional = token.starts_with('[');
        let token = token.trim_start_matches('[').trim_end_matches(']');
        let (Some(open), Some(close)) = (token.find('<'), token.find('>')) else {
            args.push(token.to_string());
            continue;
        };
        let name = &token[open + 1..close];
        let (name, many) = match name.strip_suffix("...") {
            Some(n) => (n, true),
            None => (name, false),
        };
        match value(name) {
            Some(v) if many && open == 0 => args.extend(v.split_whitespace().map(str::to_string)),
            Some(v) => args.push(format!("{}{v}{}", &token[..open], &token[close + 1..])),
            None if optional => {}
            None => panic!("no value for <{name}> in {action}"),
        }
    }
    args
}

#[test]
fn simulate_runs_from_an_empty_directory_on_the_built_in_data() {
    let dir = scratch("simulate");
    let db = dir.join("sim.rl");
    let sim = ok(
        &dir,
        &["simulate", "--start=2026-12-07", "--weeks=1", &db_flag(&db)],
    );
    assert_eq!(sim["end"], "2026-12-13");
    let loaded = ok(&dir, &["catalog", "load", &db_flag(&dir.join("cat.rl"))]);
    assert!(
        loaded["dishes"]["dishes"].as_u64().unwrap() >= 14,
        "catalog load uses the built-in copies too"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn read_commands_leave_the_store_byte_for_byte() {
    let dir = scratch("read-only");
    let db = simulated(&dir);
    let flag = db_flag(&db);
    let before = std::fs::read(&db).unwrap();
    let reads: &[&[&str]] = &[
        &["status"],
        &["catalog"],
        &["kitchen", "--date=2026-12-14"],
        &["soon", "--date=2026-12-14"],
        &["suggest", "--date=2026-12-14"],
        &["shop", "pcsv", "--date=2026-12-14"],
        &["plan", "--from=2026-12-07"],
        &["dishes"],
        &["trip", "trip-2026-12-07-kroger"],
        &["log", "--to=2026-12-13"],
        &["likes", "--date=2026-12-14"],
        &["profile"],
    ];
    for args in reads {
        let mut args = args.to_vec();
        args.push(&flag);
        ok(&dir, &args);
        assert!(
            std::fs::read(&db).unwrap() == before,
            "{args:?} changed the store"
        );
    }
    let (code, envelope) = run_in(&dir, None, &["kitchen", &db_flag(&dir.join("missing.rl"))]);
    assert_eq!(code, 3, "{envelope}");
    assert_eq!(envelope["error"]["code"], "STORE_NOT_FOUND");
    assert!(envelope["fix"].as_str().unwrap().contains("pvsc demo"));
    assert!(
        !dir.join("missing.rl").exists(),
        "a read does not create a store"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn swap_reads_read_only_and_its_next_action_moves_the_reservation() {
    let dir = scratch("swap");
    let db = simulated(&dir);
    let flag = db_flag(&db);
    // 12-20: after the simulated person's bored-of ends (12-19). Before it, the
    // top candidate is a leftover made with marinara they are bored of, which
    // `pvsc swap` offers but the allocation refuses (a known gap in
    // queries/6-substitute.cypher, reported, not fixed here).
    let meal = ok(
        &dir,
        &["plan", "add", "rice bowl", "--date=2026-12-20", &flag],
    )["meal"]
        .as_str()
        .unwrap()
        .to_string();
    let before = std::fs::read(&db).unwrap();
    let (code, listed) = run_in(
        &dir,
        None,
        &["swap", &meal, "any protein", "--date=2026-12-20", &flag],
    );
    assert_eq!(code, 0, "{listed}");
    assert!(
        std::fs::read(&db).unwrap() == before,
        "listing the candidates changed the store"
    );
    let top = listed["result"]["candidates"][0]["lot"]
        .as_str()
        .expect("a candidate in stock")
        .to_string();
    let action = listed["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["command"].as_str().unwrap().contains("--use="))
        .unwrap();
    let args = fill(action);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let swapped = ok(&dir, &args);
    assert_eq!(swapped["swap"]["to"]["lot"], top.as_str());
    let plan = ok(&dir, &["plan", "--from=2026-12-20", &flag]);
    let item = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["meal"] == meal.as_str())
        .unwrap();
    assert!(
        item["reserved"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["need"] == "any protein" && r["lot"] == top.as_str()),
        "{item}"
    );
    let (code, refused) = run_in(&dir, None, &["swap", &meal, "lasagne", &flag]);
    assert_eq!(code, 2, "{refused}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_failed_weekend_list_changes_nothing() {
    let dir = scratch("weekend");
    let db = dir.join("t.rl");
    let flag = db_flag(&db);
    ok(&dir, &["catalog", "load", &flag]);
    // A high-effort dinner on Saturday 2027-01-09: --busy=sat would swap it.
    ok(
        &dir,
        &[
            "plan",
            "add",
            "ramen from scratch",
            "--date=2027-01-09",
            &flag,
        ],
    );
    let before = std::fs::read(&db).unwrap();
    let (code, _) = run_in(
        &dir,
        None,
        &[
            "shop",
            "weekend",
            "--date=2027-01-09",
            "--busy=sat",
            "--store=aldi",
            &flag,
        ],
    );
    assert_eq!(code, 2);
    let (code, _) = run_in(
        &dir,
        None,
        &[
            "shop",
            "weekend",
            "--date=2026-12-11",
            "--fun=ramen from scratch",
            "--store=Typo",
            &flag,
        ],
    );
    assert_eq!(code, 2);
    assert!(
        std::fs::read(&db).unwrap() == before,
        "a failed command wrote"
    );
    let plan = ok(&dir, &["plan", "--from=2026-12-01", &flag]);
    assert_eq!(plan["count"], 1, "{plan}");
    assert_eq!(plan["items"][0]["date"], "2027-01-09");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_suggested_meal_is_eaten_in_the_same_store_on_the_same_day() {
    let dir = scratch("scope");
    let a = simulated(&dir);
    let b = dir.join("other.rl");
    std::fs::copy(&a, &b).unwrap();
    let before_b = std::fs::read(&b).unwrap();
    // PVSC_DB names B: an action that dropped --db would write there.
    let (code, suggested) = run_in(
        &dir,
        Some(&b),
        &["suggest", "--date=2026-12-14", &db_flag(&a)],
    );
    assert_eq!(code, 0, "{suggested}");
    let eat = suggested["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["command"].as_str().unwrap().starts_with("pvsc ate"))
        .unwrap();
    let args = fill(eat);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, eaten) = run_in(&dir, Some(&b), &args);
    assert_eq!(code, 0, "{args:?}: {eaten}");
    assert_eq!(eaten["result"]["date"], "2026-12-14");
    let meal = eaten["result"]["meal"].as_str().unwrap();
    let likes = ok(&dir, &["likes", "--date=2026-12-14", &db_flag(&a)]);
    assert!(
        likes["unrated"].to_string().contains(meal),
        "the meal is in A: {likes}"
    );
    assert!(std::fs::read(&b).unwrap() == before_b, "B was written");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_plan_offers_its_reserved_lots_as_one_string_that_eats_the_meal() {
    let dir = scratch("plan-lots");
    let db = dir.join("t.rl");
    let flag = db_flag(&db);
    ok(&dir, &["catalog", "load", &flag]);
    ok(
        &dir,
        &["plan", "add", "fried rice", "--date=2026-12-09", &flag],
    );
    for food in ["eggs", "rice", "soy sauce", "carrots"] {
        ok(&dir, &["kitchen", "add", food, "--date=2026-12-08", &flag]);
    }
    let (code, plan) = run_in(&dir, None, &["plan", "--from=2026-12-08", &flag]);
    assert_eq!(code, 0, "{plan}");
    let eat = plan["next_actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["command"].as_str().unwrap().starts_with("pvsc ate"))
        .unwrap();
    let lots = &eat["params"]["lots"]["value"];
    assert!(lots.is_string(), "the same shape as suggest's: {eat}");
    assert_eq!(
        lots.as_str().unwrap().split_whitespace().count(),
        4,
        "{eat}"
    );
    let args = fill(eat);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let eaten = ok(&dir, &args);
    assert_eq!(eaten["status"], "eaten");
    assert_eq!(eaten["missing"], serde_json::json!([]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn kitchen_add_records_the_price_paid() {
    let dir = scratch("price");
    let db = dir.join("t.rl");
    let flag = db_flag(&db);
    ok(&dir, &["catalog", "load", &flag]);
    let added = ok(
        &dir,
        &[
            "kitchen",
            "add",
            "rice",
            "--price=3.50",
            "--date=2026-12-08",
            &flag,
        ],
    );
    assert_eq!(added["lots"][0]["cost"], 3.5, "{added}");
    let trip = added["trip"].as_str().unwrap().to_string();
    let shown = ok(&dir, &["trip", &trip, &flag]);
    assert_eq!(
        shown["bought"][0]["price"], 3.5,
        "the price on BOUGHT: {shown}"
    );
    assert_eq!(shown["total"], 3.5);
    // Three packs for $10: split by quantity, adding up to what was paid.
    let packs = ok(
        &dir,
        &[
            "kitchen",
            "add",
            "salsa",
            "--qty=3",
            "--price=10",
            "--date=2026-12-08",
            &flag,
        ],
    );
    let costs: Vec<f64> = packs["lots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["cost"].as_f64().unwrap())
        .collect();
    assert_eq!(costs, [3.33, 3.33, 3.34]);
    assert_eq!(ok(&dir, &["trip", &trip, &flag])["total"], 13.5);
    let log = ok(&dir, &["log", &flag]);
    assert_eq!(log["weeks"][0]["groceries"], 13.5, "{log}");
    for bad in ["--price=-1", "--price=NaN", "--price=inf"] {
        let (code, refused) = run_in(
            &dir,
            None,
            &["kitchen", "add", "rice", bad, "--date=2026-12-08", &flag],
        );
        assert_eq!(code, 2, "{bad}: {refused}");
    }
    assert_eq!(
        ok(&dir, &["trip", &trip, &flag])["total"],
        13.5,
        "a refused price changes nothing"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn simulate_judges_expiring_on_its_last_day() {
    let dir = scratch("expiring");
    let db = dir.join("sim.rl");
    let sim = ok(
        &dir,
        &["simulate", "--start=2026-12-07", "--weeks=1", &db_flag(&db)],
    );
    let end = sim["end"].as_str().unwrap().to_string();
    let kitchen = ok(&dir, &["kitchen", &format!("--date={end}"), &db_flag(&db)]);
    assert!(
        !sim["expiring"].as_array().unwrap().is_empty(),
        "something is due at the end of the week"
    );
    assert_eq!(sim["expiring"], kitchen["expiring"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_demo_never_overwrites_its_store_with_out() {
    let dir = scratch("demo-out");
    let db = dir.join("x.rl");
    std::fs::write(&db, "a kitchen").unwrap();
    let same = format!("--out={}", dir.join(".").join("x.rl").display());
    let (code, envelope) = run_in(&dir, None, &["demo", &db_flag(&db), &same]);
    assert_eq!(code, 2, "{envelope}");
    assert_eq!(
        std::fs::read_to_string(&db).unwrap(),
        "a kitchen",
        "nothing was deleted"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_demo_ignores_pvsc_db() {
    let dir = scratch("demo-env");
    let kitchen = dir.join("kitchen.rl");
    std::fs::write(&kitchen, "a kitchen").unwrap();
    let (code, envelope) = run_in(&dir, Some(&kitchen), &["demo"]);
    assert_eq!(code, 0, "{envelope}");
    assert_eq!(
        std::fs::read_to_string(&kitchen).unwrap(),
        "a kitchen",
        "PVSC_DB's store is untouched"
    );
    assert!(
        dir.join("data/pvsc.rl").is_file(),
        "the demo built data/pvsc.rl under the working directory"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
