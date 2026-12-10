//! The `pvsc` command line: parses arguments with agcli and calls the library.
//! Every command answers one JSON envelope with `next_actions`; every command
//! that opens the store also answers `expiring`, the lots due within two days.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agcli::{
    ActionParam, AgentCli, Command, CommandError, CommandOutput, CommandRequest, ErrorCode,
    ExitCode, NextAction, StreamEvent,
};
use pvsc::store::{DEFAULT_DB, Row};
use pvsc::{
    Error, Store, catalog, demo, dishes, kitchen, learning, load_committed, meals, pairings, plan,
    profile, queries, shop, simulate, spending, suggest, swap,
};
use serde_json::{Value as Json, json};

/// The store path: `--db`, else `PVSC_DB`, else `data/pvsc.rl`.
fn db_path(req: &CommandRequest) -> String {
    req.flag("db")
        .map(str::to_string)
        .or_else(|| std::env::var("PVSC_DB").ok())
        .unwrap_or_else(|| DEFAULT_DB.to_string())
}

/// Turn a library error into the envelope's error.
fn fail(e: Error) -> CommandError {
    let exit = match &e {
        Error::NotFound { .. } => ExitCode::NOT_FOUND,
        Error::Invalid { .. } => ExitCode::USAGE,
        Error::Http(_) => ExitCode::API,
        _ => ExitCode::ERROR,
    };
    CommandError::new(ErrorCode::owned(e.code()), e.to_string(), e.fix())
        .exit_code(exit)
        .retryable(e.retryable())
}

/// Whether a command may write to the store. A reading command opens it
/// read-only, so the file stays byte for byte as it was.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Read,
    Write,
}

/// The commands that take `--date`, by their path. A follow-up to one of
/// them keeps the day the command ran on.
const DATED: &[&str] = &[
    "pvsc kitchen",
    "pvsc kitchen add",
    "pvsc kitchen move",
    "pvsc soon",
    "pvsc bin",
    "pvsc suggest",
    "pvsc ate",
    "pvsc plan add",
    "pvsc plan move",
    "pvsc plan cancel",
    "pvsc plan week",
    "pvsc shop pcsv",
    "pvsc shop weekend",
    "pvsc swap",
    "pvsc bored",
    "pvsc likes",
];

/// Where a command's follow-ups run: the store it opened and, when it was
/// given a date, the day it ran on.
struct Scope {
    db: String,
    date: Option<String>,
}

impl Scope {
    /// The scope of a command that failed before it resolved its day.
    fn of(req: &CommandRequest) -> Scope {
        Scope {
            db: db_path(req),
            date: req.flag("date").map(str::to_string),
        }
    }

    /// The action, run against the same store and, when the command was
    /// given a date, on the same day: `--db` and `--date` (`--from` for the
    /// plan list) are added as filled params, unless the action names them.
    fn on(&self, mut action: NextAction) -> NextAction {
        let path: Vec<&str> = action
            .command
            .split_whitespace()
            .take_while(|w| !w.starts_with(['<', '[', '-']))
            .collect();
        let path = path.join(" ");
        if !path.starts_with("pvsc ") || path.starts_with("pvsc pairings") || path == "pvsc demo" {
            return action;
        }
        if !action.command.contains("--db=") {
            action.command.push_str(" --db=<db>");
            action = action.with_param("db", ActionParam::new().value(self.db.as_str()));
        }
        let Some(date) = &self.date else {
            return action;
        };
        let flag = match path.as_str() {
            "pvsc plan" => "from",
            p if DATED.contains(&p) => "date",
            _ => return action,
        };
        let optional = format!("[--{flag}=<YYYY-MM-DD>]");
        if action.command.contains(&optional) {
            action.command = action
                .command
                .replace(&optional, &format!("--{flag}=<{flag}>"));
        } else if action.command.contains(&format!("--{flag}=")) {
            return action;
        } else {
            action.command.push_str(&format!(" --{flag}=<{flag}>"));
        }
        action.with_param(flag, ActionParam::new().value(date.as_str()))
    }
}

/// What a store command answers: its value, the lots due within two days
/// of the command's day after it ran, and where its follow-ups run.
struct Stored<T> {
    value: T,
    expiring: Vec<Row>,
    scope: Scope,
}

/// Whether the command was given its day.
fn date_given(req: &CommandRequest) -> bool {
    ["date", "from", "to", "start"]
        .iter()
        .any(|f| req.flag(f).is_some())
}

/// Open the store for one command, resolve its day (`day`, else today), run
/// `f` on it, read what is expiring on that day, and close (checkpoint) the
/// store. A writing command runs in one transaction: it commits when `f`
/// answers Ok and rolls back when it fails, so a failed command changes
/// nothing, and rewrites the reservations (`shop::reserve`) before it
/// commits. The one place every answer gets `expiring`.
fn with_store<T>(
    req: &CommandRequest,
    access: Access,
    day: Option<&str>,
    f: impl FnOnce(&mut Store, &str) -> pvsc::Result<T>,
) -> Result<Stored<T>, CommandError> {
    with_store_judged(req, access, day, f, |_, today| today)
}

/// `with_store` for a command whose day is known only once it ran: `judge`
/// takes the value and the resolved day and answers the day to judge
/// `expiring` on.
fn with_store_judged<T>(
    req: &CommandRequest,
    access: Access,
    day: Option<&str>,
    f: impl FnOnce(&mut Store, &str) -> pvsc::Result<T>,
    judge: impl FnOnce(&T, String) -> String,
) -> Result<Stored<T>, CommandError> {
    let db = db_path(req);
    let mut store = match access {
        Access::Read => Store::open_read_only(&db),
        Access::Write => Store::open(&db),
    }
    .map_err(fail)?;
    let given = date_given(req);
    let run = |s: &mut Store| -> pvsc::Result<Stored<T>> {
        let today = kitchen::date_or_today(s, day)?;
        let value = f(s, &today)?;
        // Whatever a writing command changed, the reservations follow.
        if access == Access::Write {
            shop::reserve(s, &today)?;
        }
        let day = judge(&value, today);
        let expiring = kitchen::expiring(s, &day)?;
        Ok(Stored {
            value,
            expiring,
            scope: Scope {
                db: db.clone(),
                date: given.then_some(day),
            },
        })
    };
    let out = match access {
        Access::Read => run(&mut store),
        Access::Write => store.atomic(run),
    };
    let closed = store.close();
    let value = out.map_err(fail)?;
    closed.map_err(fail)?;
    Ok(value)
}

/// A command's output whose next actions keep its scope.
struct Reply {
    out: CommandOutput,
    scope: Scope,
}

impl Reply {
    fn next_action(mut self, action: NextAction) -> Reply {
        self.out = self.out.next_action(self.scope.on(action));
        self
    }
}

impl From<Reply> for CommandOutput {
    fn from(reply: Reply) -> CommandOutput {
        reply.out
    }
}

/// The value with `expiring` beside its fields.
fn with_expiring(value: Json, expiring: Vec<Row>) -> Json {
    let expiring = Json::Array(expiring.into_iter().map(Json::Object).collect());
    match value {
        Json::Object(mut map) => {
            map.insert("expiring".into(), expiring);
            Json::Object(map)
        }
        other => json!({"value": other, "expiring": expiring}),
    }
}

impl<T: Into<Json>> Stored<T> {
    /// The value as the envelope's result, with `expiring` beside its
    /// fields; next actions added to it keep the command's scope.
    fn output(self) -> Reply {
        Reply {
            out: CommandOutput::new(with_expiring(self.value.into(), self.expiring)),
            scope: self.scope,
        }
    }
}

impl Stored<Vec<Row>> {
    /// Rows as agcli's list result (`items`, `count`, `total`, `truncated`,
    /// `fields`), with `expiring`.
    fn list(self) -> Reply {
        self.list_with(serde_json::Map::new())
    }

    /// `list`, with `extra` fields beside the items.
    fn list_with(self, extra: serde_json::Map<String, Json>) -> Reply {
        let mut fields: Vec<String> = self
            .value
            .iter()
            .flat_map(|r| r.keys().map(|k| format!("items.{k}")))
            .collect();
        fields.sort();
        fields.dedup();
        let count = self.value.len();
        let items: Vec<Json> = self.value.into_iter().map(Json::Object).collect();
        let mut value = json!({"items": items, "count": count, "total": count, "truncated": false, "fields": fields});
        if let Json::Object(map) = &mut value {
            map.extend(extra);
        }
        Stored {
            value,
            expiring: self.expiring,
            scope: self.scope,
        }
        .output()
    }
}

fn status_command() -> Command {
    Command::new(
        "status",
        "Open the store read-only and count its nodes by label, with its constraint names",
    )
    .usage("pvsc status [--db=<path>]")
    .handler(|req| async move {
        Ok(with_store(&req, Access::Read, None, |s, _| s.status())?
            .output()
            .next_action(NextAction::new("pvsc", "See every command"))
            .into())
    })
}

/// Read a whole file, naming it in the error.
fn read_file(path: &str) -> Result<String, CommandError> {
    std::fs::read_to_string(path).map_err(|e| {
        CommandError::new(
            ErrorCode::new("FILE_UNREADABLE"),
            format!("cannot read {path}: {e}"),
            "Check the file's path (a relative one is read from the working directory).",
        )
        .exit_code(ExitCode::NOT_FOUND)
    })
}

fn catalog_command() -> Command {
    Command::new("catalog", "List the catalogue: ingredients by PCSV slot, each with its Kroger and Whole Foods product")
        .usage("pvsc catalog [--slot=<slot>] [--db=<path>]")
        .handler(|req| async move {
            let slot = req.flag("slot").map(str::to_string);
            let rows = with_store(&req, Access::Read, None, |s, _| catalog::list(s, slot.as_deref()))?;
            let empty = rows.value.is_empty();
            let mut out = rows.list();
            if empty {
                out = out.next_action(NextAction::new("pvsc catalog load", "Load the catalogue and pairings into the store"));
            } else {
                out = out.next_action(add_action(None));
            }
            Ok(out.into())
        })
        .subcommand(
            Command::new("load", "Load the catalogue, pairings and dishes into the store: the committed copies built into the binary, or the CSV files --catalog, --pairings and --dishes name; only strong pairings become PAIRS_WITH links (the 3 best for either ingredient against the other's slot); safe to rerun")
                .usage("pvsc catalog load [--catalog=<csv>] [--pairings=<csv>] [--dishes=<csv>] [--db=<path>]")
                .handler(|req| async move {
                    let text = |flag: &str, built_in: &str| match req.flag(flag) {
                        Some(path) => read_file(path),
                        None => Ok(built_in.to_string()),
                    };
                    let ingredients = catalog::parse(&text("catalog", catalog::BUILT_IN)?).map_err(fail)?;
                    let saved = pairings::parse_csv(&text("pairings", pairings::BUILT_IN)?).map_err(fail)?;
                    let dish_list = dishes::parse(&text("dishes", dishes::BUILT_IN)?).map_err(fail)?;
                    let loaded = with_store(&req, Access::Write, None, |s, _| {
                        let counts = catalog::load(s, &ingredients)?;
                        let paired = pairings::load(s, &saved)?;
                        let dished = dishes::load(s, &dish_list)?;
                        Ok(json!({"catalog": counts, "pairings": paired, "dishes": dished}))
                    })?;
                    Ok(loaded
                        .output()
                        .next_action(NextAction::new("pvsc catalog", "List the catalogue"))
                        .next_action(NextAction::new("pvsc dishes", "List the dishes"))
                        .next_action(add_action(None))
                        .into())
                }),
        )
}

fn add_action(ingredient: Option<&str>) -> NextAction {
    let param = match ingredient {
        Some(name) => ActionParam::new().value(name),
        None => ActionParam::new()
            .required(true)
            .description("An ingredient name from `pvsc catalog`"),
    };
    NextAction::new(
        "pvsc kitchen add <ingredient> [--qty=<units>]",
        "Put a lot of an ingredient in the kitchen",
    )
    .with_param("ingredient", param)
}

fn lot_param(lot: Option<&Json>) -> ActionParam {
    match lot {
        Some(id) => ActionParam::new().value(id.clone()),
        None => ActionParam::new()
            .required(true)
            .description("A lot id from `pvsc kitchen`"),
    }
}

fn ate_action(lot: Option<&Json>) -> NextAction {
    NextAction::new("pvsc ate <lot>", "Record a meal made from this lot")
        .with_param("lot", lot_param(lot))
}

fn bin_action(lot: Option<&Json>) -> NextAction {
    NextAction::new(
        "pvsc bin <lot> [--servings=<n>]",
        "Throw a lot away (all that is left unless --servings)",
    )
    .with_param("lot", lot_param(lot))
}

fn kitchen_command() -> Command {
    Command::new("kitchen", "List what is in the kitchen: every lot with servings left (bought or leftover), by location and use-by date")
        .usage("pvsc kitchen [--location=<location>] [--date=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let location = req.flag("location").map(str::to_string);
            let rows = with_store(&req, Access::Read, req.flag("date"), |s, today| kitchen::list(s, today, location.as_deref()))?;
            Ok(rows
                .list()
                .next_action(NextAction::new("pvsc soon", "What to eat soon, oldest use-by first"))
                .next_action(add_action(None))
                .into())
        })
        .subcommand(
            Command::new("add", "Buy --qty packs (1 when absent) of an ingredient: from the profile's store (Kroger unless the tier is premium), kept at the ingredient's usual place unless --location says otherwise; use-by comes from its shelf life there. A pack is a lot: each whole pack is its own lot, and a fraction makes a last partial one, so opening one can or thawing one pack leaves the others as they are. Answers every lot (`lots`); a lot put in the Freezer carries its thaw command. --price is what the whole quantity cost in US dollars (zero or more), split over the packs by quantity, in place of the catalogue price: it is the price on BOUGHT, the lots' cost and what the trip total and `pvsc log` add. The purchase goes on --trip, else on the trip of that date and store, made if missing; trips link NEXT in date order")
                .usage("pvsc kitchen add <ingredient> [--qty=<units>] [--price=<usd>] [--store=<store>] [--location=<location>] [--date=<YYYY-MM-DD>] [--trip=<trip>] [--db=<path>]")
                .handler(|req| async move {
                    let qty = req.flag_parse::<f64>("qty")?;
                    let price = req.flag_parse::<f64>("price")?;
                    let ingredient = req.require_arg(0, "ingredient")?.to_string();
                    let (store, location, date, trip) = (req.flag("store"), req.flag("location"), req.flag("date"), req.flag("trip"));
                    let lot = with_store(&req, Access::Write, date, |s, _| {
                        let lots = kitchen::add(s, kitchen::NewLot { ingredient: &ingredient, store, qty, location, date, trip, thaw_on: None, price })?;
                        let trip = lots.first().and_then(|l| l.get("trip")).cloned().unwrap_or(Json::Null);
                        let lots: Vec<Json> = lots
                            .into_iter()
                            .map(|l| {
                                let mut l = Json::Object(l);
                                if l["location"] == "Freezer" {
                                    l["thaw"] = json!(format!("pvsc kitchen move {} --to=Fridge --date=<the day before the meal>", l["lot"].as_str().unwrap_or_default()));
                                }
                                l
                            })
                            .collect();
                        Ok(json!({"lots": lots, "count": lots.len(), "trip": trip}))
                    })?;
                    let id = lot.value["lots"][0].get("lot").cloned();
                    let trip = lot.value["trip"].clone();
                    Ok(lot
                        .output()
                        .next_action(NextAction::new("pvsc kitchen", "List the kitchen"))
                        .next_action(NextAction::new("pvsc trip <trip>", "See the trip and its total").with_param("trip", ActionParam::new().value(trip)))
                        .next_action(ate_action(id.as_ref()))
                        .next_action(bin_action(id.as_ref()))
                        .into())
                }),
        )
        .subcommand(
            Command::new("move", "Move a lot to another location on --date (today when absent). A move never makes its use-by later, but for two: freezing it (once in its life) gives that date plus its freezer days, and thawing it (out of the Freezer) gives that date plus its days at the new place, its fridge days in the Fridge. Refused where the ingredient does not keep, an opened jar outside the Fridge or Freezer, a leftover outside the Fridge or Freezer, a lot that was frozen and thawed going back into the Freezer, and a lot used up or past its use-by")
                .usage("pvsc kitchen move <lot> --to=<location> [--date=<YYYY-MM-DD>] [--db=<path>]")
                .handler(|req| async move {
                    let id = req.require_arg(0, "lot")?.to_string();
                    let to = req
                        .flag("to")
                        .map(str::to_string)
                        .ok_or_else(|| fail(Error::invalid("a move needs --to", "Pass --to=Fridge, Freezer, Pantry or Ferments.")))?;
                    let lot = with_store(&req, Access::Write, req.flag("date"), |s, today| kitchen::move_lot(s, &id, &to, today))?;
                    let id = lot.value.get("lot").cloned();
                    Ok(lot.output().next_action(ate_action(id.as_ref())).next_action(NextAction::new("pvsc kitchen", "List the kitchen")).into())
                }),
        )
}

fn soon_command() -> Command {
    Command::new("soon", "What to eat soon: lots whose use-by date is within --days (default 3) or past and not yet binned, oldest first")
        .usage("pvsc soon [--days=<n>] [--date=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let days = req.flag_parse::<i64>("days")?.unwrap_or(kitchen::SOON_DAYS);
            let rows = with_store(&req, Access::Read, req.flag("date"), |s, today| kitchen::soon(s, today, days))?;
            let first = rows.value.first().and_then(|r| r.get("lot")).cloned();
            let past = rows.value.iter().find(|r| r["days_left"].as_i64().unwrap_or(0) < 0).and_then(|r| r.get("lot")).cloned();
            let mut out = rows.list();
            if let Some(id) = first {
                out = out.next_action(ate_action(Some(&id)));
            }
            if let Some(id) = past {
                out = out.next_action(bin_action(Some(&id)));
            }
            Ok(out.next_action(NextAction::new("pvsc kitchen", "List the whole kitchen")).into())
        })
}

fn bin_command() -> Command {
    Command::new("bin", "Throw food away: take --servings (all that is left when absent) out of a lot and record them as binned on --date (today when absent, never before the lot was bought or made), with the dollars lost")
        .usage("pvsc bin <lot> [--servings=<n>] [--date=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let servings = req.flag_parse::<f64>("servings")?;
            let id = req.require_arg(0, "lot")?.to_string();
            let lot = with_store(&req, Access::Write, req.flag("date"), |s, today| kitchen::bin(s, &id, servings, today))?;
            Ok(lot
                .output()
                .next_action(NextAction::new("pvsc log", "Spending by week, binned dollars included"))
                .next_action(NextAction::new("pvsc soon", "What to eat soon"))
                .into())
        })
}

fn trip_command() -> Command {
    Command::new("trip", "One shopping trip: its store, date, total, what it bought, and the trips before and after it")
        .usage("pvsc trip <trip> [--db=<path>]")
        .handler(|req| async move {
            let id = req.require_arg(0, "trip")?.to_string();
            let trip = with_store(&req, Access::Read, None, |s, _| kitchen::trip(s, &id))?;
            let next = trip.value.get("next").cloned().unwrap_or(Json::Null);
            let mut out = trip.output().next_action(NextAction::new("pvsc log", "Spending by week"));
            if !next.is_null() {
                out = out.next_action(NextAction::new("pvsc trip <trip>", "The next trip").with_param("trip", ActionParam::new().value(next)));
            }
            Ok(out.into())
        })
}

fn profile_json(profile: &profile::Profile, saved: bool) -> Json {
    json!({
        "saved": saved,
        "answers": profile.to_json(),
        "weights": profile::weights_json(&profile.weights()),
    })
}

fn profile_command() -> Command {
    Command::new(
        "profile",
        "Show the profile (the eight self-assessment answers, meals a day, store tier) and the trade-off weights the planner takes from it",
    )
    .usage("pvsc profile [--db=<path>]")
    .handler(|req| async move {
        let profile = with_store(&req, Access::Read, None, |s, _| profile::get(s).map(|(p, saved)| profile_json(&p, saved)))?;
        Ok(profile
            .output()
            .next_action(NextAction::new(
                "pvsc profile set [--household=<people>] [--diet=<diet>] [--budget=<usd-per-week>] [--tier=<tier>]",
                "Change some answers",
            ))
            .into())
    })
    .subcommand(
        Command::new(
            "set",
            "Answer some of the questions; the other answers stay. 1 household: people per meal. 2 diet: omnivore|pescatarian|vegetarian|vegan. 3 budget: US dollars a week. 4 shop-days: weekdays like tue,sat. 5 cook-minutes on a normal day, and busy-days with no time to cook. 6 variety, 7 waste (sensitivity to it), 8 energy (mental energy for food): low|medium|high. meals: 1 to 3 a day. tier: low-cost (Kroger) or premium (Whole Foods).",
        )
        .usage("pvsc profile set [--household=<people>] [--diet=<diet>] [--budget=<usd-per-week>] [--shop-days=<days>] [--cook-minutes=<minutes>] [--busy-days=<days>] [--variety=<level>] [--waste=<level>] [--energy=<level>] [--meals=<per-day>] [--tier=<tier>] [--db=<path>]")
        .handler(|req| async move {
            let answers = profile::Answers {
                household: req.flag_parse("household")?,
                diet: req.flag("diet"),
                budget: req.flag_parse("budget")?,
                shop_days: req.flag("shop-days"),
                cook_minutes: req.flag_parse("cook-minutes")?,
                busy_days: req.flag("busy-days"),
                variety: req.flag("variety"),
                waste: req.flag("waste"),
                energy: req.flag("energy"),
                meals_per_day: req.flag_parse("meals")?,
                tier: req.flag("tier"),
            };
            let profile = with_store(&req, Access::Write, None, |s, _| profile::set(s, &answers).map(|p| profile_json(&p, true)))?;
            Ok(profile.output().next_action(NextAction::new("pvsc profile", "Show the profile")).into())
        }),
    )
}

fn suggest_command() -> Command {
    Command::new(
        "suggest",
        "The next meal from what is in stock, leftovers included: one lot per PCSV slot plus a seasoning and a vegetable prep, strong pairings, oldest use-by first, liked ingredients (from `pvsc rate`) weighed in, nothing disliked or bored-of, sauces and carbs not repeated unless a lot is due within 2 days, within the profile's minutes (20 by default); one meal per protein, each with its path (the lot due first and the pairing links) and the dish it fits, if any; fewer slots when stock is thin",
    )
    .usage("pvsc suggest [--limit=<n>] [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let limit = req.flag_parse::<i64>("limit")?.unwrap_or(3).clamp(1, 20);
        let result = with_store(&req, Access::Read, req.flag("date"), |s, today| suggest::suggest(s, today, limit))
            .map_err(|e| e.next_action(Scope::of(&req).on(add_action(None))))?;
        let meal = &result.value["meals"][0];
        let lots: Vec<&str> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
            .iter()
            .filter_map(|slot| meal[*slot]["lot"].as_str())
            .collect();
        let mut eat = NextAction::new("pvsc ate <lots...> [--prep=<prep>] [--time=<time>]", "Record that you ate the first meal")
            .with_param("lots", ActionParam::new().value(lots.join(" ")));
        if let Some(prep) = meal["vegetable"]["prep"].as_str() {
            eat = eat.with_param("prep", ActionParam::new().value(prep));
        }
        let eat = eat.with_param("time", ActionParam::new().enum_values(meals::MEAL_TIMES.iter().copied()).default_value("dinner"));
        Ok(result.output().next_action(eat).next_action(NextAction::new("pvsc soon", "What to eat soon")).into())
    })
}

/// The leftover flags of `ate`, when `--leftover` names one.
fn leftover_flags(req: &CommandRequest) -> Result<Option<meals::Leftover<'_>>, CommandError> {
    let others = [
        "leftover-servings",
        "leftover-location",
        "leftover-slot",
        "made-from",
    ];
    let Some(name) = req.flag("leftover") else {
        if let Some(flag) = others.iter().find(|f| req.flag(f).is_some()) {
            return Err(fail(Error::invalid(
                format!("--{flag} needs --leftover=<name>"),
                "Name the leftover with --leftover, or drop the leftover flags.",
            )));
        }
        return Ok(None);
    };
    let servings = req.flag_parse::<f64>("leftover-servings")?.ok_or_else(|| {
        fail(Error::invalid(
            "a leftover needs --leftover-servings",
            "Say how many servings are left, like --leftover-servings=2.",
        ))
    })?;
    let made_from = req.flag("made-from").map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect()
    });
    Ok(Some(meals::Leftover {
        name,
        servings,
        location: req.flag("leftover-location"),
        slot: req.flag("leftover-slot"),
        made_from,
    }))
}

fn ate_command() -> Command {
    Command::new(
        "ate",
        "Record a meal. At home: the lots it was made from (a lot named twice counts once; a lot past its use-by on --date, or bought after it, is refused), each giving the profile's servings, and the next suggestion rotates its sauce, carb and vegetable prep; the meal's cost is the price of every serving used. Every bought lot the meal (or its leftover) takes from and that still has servings left opens: it moves to the Fridge and its use-by becomes the sooner of its own and the meal's date plus its fridge days; a lot taken from the Freezer, a leftover too, thaws into the Fridge the same way (`opened` in the answer: the lots that moved, opened or got a sooner use-by). A pack is a lot, so opening one can leaves the rest of the purchase shut. --leftover=<name> with --leftover-servings keeps a leftover lot (Fridge 4 days, Freezer 60) made from the meal's lots or --made-from (checked like the meal's lots); one serving of it is one serving of each source ingredient, so it has the servings asked or, when a source ingredient holds less after the meal, that less (the answer then shows servings_asked), and it counts in --leftover-slot (by default the most important slot its sources fill). Out: --out --cost=<usd>, no lots. --meal=<meal> eats a planned meal from `pvsc plan`: it turns eaten (or out), keeps its dish and time, each need of the dish takes its servings per person times the household from the lots in order; a lot that fills none of the dish's needs is refused, and so are lots that leave a need short unless --partial (the answer lists what is missing); a dish that leaves something (ramen: pork broth) keeps that leftover, made only from the ingredients the dish names for it, unless --leftover says otherwise.",
    )
    .usage("pvsc ate [<lots...>] [--meal=<meal>] [--partial] [--prep=<prep>] [--time=<time>] [--date=<YYYY-MM-DD>] [--leftover=<name>] [--leftover-servings=<n>] [--leftover-location=<location>] [--leftover-slot=<slot>] [--made-from=<lots>] [--out] [--cost=<usd>] [--db=<path>]")
    .handler(|req| async move {
        let lots: Vec<String> = req.positionals().to_vec();
        let planned = req.flag("meal").map(str::to_string);
        let (prep, time, date) = (req.flag("prep"), req.flag("time"), req.flag("date"));
        let out = req.flag_on("out")?;
        let cost = req.flag_parse::<f64>("cost")?;
        let leftover = leftover_flags(&req)?;
        if out {
            if !lots.is_empty() || leftover.is_some() || prep.is_some() {
                return Err(fail(Error::invalid("a meal out uses no lots, prep or leftover", "Drop the lots and leftover flags, or drop --out.")));
            }
            let cost = cost.ok_or_else(|| fail(Error::invalid("a meal out needs --cost", "Pass what it cost, like --cost=14.50.")))?;
            let meal = with_store(&req, Access::Write, date, |s, today| match &planned {
                Some(id) => meals::ate_out_planned(s, id, today, time, cost),
                None => meals::ate_out(s, today, time, cost),
            })?;
            let id = meal.value.get("meal").cloned();
            return Ok(meal.output().next_action(rate_action(id)).next_action(NextAction::new("pvsc log", "Spending by week")).into());
        }
        if cost.is_some() {
            return Err(fail(Error::invalid("--cost is for a meal out", "Add --out, or drop --cost: a home meal costs what its servings cost.")));
        }
        let partial = req.flag_on("partial")?;
        if partial && planned.is_none() {
            return Err(fail(Error::invalid("--partial is for a planned meal", "Add --meal=<meal>, or drop --partial.")));
        }
        let meal = with_store(&req, Access::Write, date, |s, today| match &planned {
            Some(id) => meals::ate_planned(s, id, &lots, today, time, prep, leftover.as_ref(), if partial { meals::Shortfall::Allow } else { meals::Shortfall::Refuse }),
            None => meals::ate(s, &lots, today, time, prep, leftover.as_ref()),
        })?;
        let id = meal.value.get("meal").cloned();
        Ok(meal
            .output()
            .next_action(rate_action(id))
            .next_action(NextAction::new("pvsc suggest", "Suggest the next meal"))
            .next_action(NextAction::new("pvsc kitchen", "See what is left"))
            .into())
    })
}

fn dishes_command() -> Command {
    Command::new(
        "dishes",
        "List the dishes (data/dishes.csv, written by AI): effort (low: 20 minutes or less; high: a weekend project), minutes, the leftover a batch makes, and what each needs per person; a need with no ingredient takes any ingredient of its slot",
    )
    .usage("pvsc dishes [--effort=<low|high>] [--db=<path>]")
    .handler(|req| async move {
        let effort = req.flag("effort").map(str::to_string);
        let rows = with_store(&req, Access::Read, None, |s, _| dishes::list(s, effort.as_deref()))?;
        let empty = rows.value.is_empty();
        let out = rows.list();
        Ok(if empty {
            out.next_action(NextAction::new("pvsc catalog load", "Load the catalogue, pairings and dishes"))
        } else {
            out.next_action(plan_add_action(None)).next_action(plan_week_action())
        }
        .into())
    })
}

fn plan_add_action(dish: Option<&str>) -> NextAction {
    let param = match dish {
        Some(name) => ActionParam::new().value(name),
        None => ActionParam::new()
            .required(true)
            .description("A dish name from `pvsc dishes`"),
    };
    NextAction::new(
        "pvsc plan add <dish> [--date=<YYYY-MM-DD>] [--time=<time>]",
        "Plan a dish on a date",
    )
    .with_param("dish", param)
}

fn plan_week_action() -> NextAction {
    NextAction::new(
        "pvsc plan week [--date=<YYYY-MM-DD>] [--mode=<mode>]",
        "Fill the week's empty meal times",
    )
    .with_param(
        "mode",
        ActionParam::new()
            .enum_values(plan::WEEK_MODES.iter().map(|(m, _)| *m))
            .default_value(plan::DEFAULT_MODE),
    )
}

fn plan_command() -> Command {
    Command::new(
        "plan",
        "List the planned meals from --from (today when absent) to --to, in date and time order: each a dish on a date at a time, or a meal out. A dish answers the lots reserved for it (`reserved`: in the graph as (Meal)-[:PLANS_TO_USE]->(Lot), one allocation of stock over every planned meal, each judged on its own date, rewritten after every command that changes stock or plans, from that command's day on) and the needs stock leaves short for the household (`uncovered`). Meals still planned before --from hold nothing: `overdue` lists them, with a warning to cancel or record each",
    )
    .usage("pvsc plan [--from=<YYYY-MM-DD>] [--to=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let to = req.flag("to");
        let Stored { value: (rows, overdue, from), expiring, scope } = with_store(&req, Access::Read, req.flag("from"), |s, from| {
            let to = to.map(|d| kitchen::date_or_today(s, Some(d))).transpose()?;
            Ok((plan::list(s, Some(from), to.as_deref())?, shop::overdue(s, from)?, from.to_string()))
        })?;
        let rows = Stored { value: rows, expiring, scope };
        let first = rows.value.first().cloned();
        // Meals still planned before the day: they hold nothing.
        let mut extra = serde_json::Map::new();
        if !overdue.is_empty() {
            extra.insert(
                "warnings".into(),
                json!([format!(
                    "{} planned meal(s) are dated before {from}: they hold no stock and no list buys for them. Cancel each with `pvsc plan cancel`, or record it with `pvsc ate --meal`.",
                    overdue.len()
                )]),
            );
        }
        let late = overdue.first().map(|m| m["meal"].clone());
        extra.insert("overdue".into(), json!(overdue));
        let mut out = rows.list_with(extra);
        if let Some(meal) = late {
            out = out.next_action(NextAction::new("pvsc plan cancel <meal>", "Cancel an overdue planned meal").with_param("meal", ActionParam::new().value(meal)));
        }
        if let Some(meal) = first {
            // Eaten on its own day; a meal planned out is eaten out.
            let action = if meal["out"] == true {
                NextAction::new("pvsc ate --out --cost=<usd> --meal=<meal> --date=<date>", "Record the next planned meal, eaten out")
                    .with_param("usd", ActionParam::new().required(true).description("What it cost, in US dollars"))
            } else {
                // The lots reserved for it, when they cover every need.
                let lots: Vec<&str> = meal["reserved"].as_array().into_iter().flatten().filter_map(|r| r["lot"].as_str()).fold(Vec::new(), |mut all, l| {
                    if !all.contains(&l) {
                        all.push(l);
                    }
                    all
                });
                let covered = meal["uncovered"].as_array().is_some_and(Vec::is_empty) && !lots.is_empty();
                let param = if covered {
                    ActionParam::new().value(lots.join(" "))
                } else {
                    ActionParam::new().required(true).description("Lot ids from `pvsc kitchen`: stock does not cover every need (see uncovered)")
                };
                NextAction::new("pvsc ate <lots...> --meal=<meal> --date=<date>", "Eat the next planned meal from the lots reserved for it")
                    .with_param("lots", param)
            };
            out = out.next_action(
                action
                    .with_param("meal", ActionParam::new().value(meal["meal"].clone()))
                    .with_param("date", ActionParam::new().value(meal["date"].clone())),
            );
        }
        Ok(out.next_action(plan_week_action()).next_action(plan_add_action(None)).into())
    })
    .subcommand(
        Command::new("add", "Plan a dish on --date (today when absent) at --time (dinner when absent); one meal per date and time. `warnings` names what the dish needs that the diet leaves out: the lists never buy it")
            .usage("pvsc plan add <dish> [--date=<YYYY-MM-DD>] [--time=<time>] [--db=<path>]")
            .handler(|req| async move {
                let dish = req.require_arg(0, "dish")?.to_string();
                let time = req.flag("time");
                let meal = with_store(&req, Access::Write, req.flag("date"), |s, day| plan::add(s, &dish, day, time))
                    .map_err(|e| e.next_action(Scope::of(&req).on(NextAction::new("pvsc dishes", "List the dishes"))))?;
                let id = meal.value["meal"].clone();
                Ok(meal
                    .output()
                    .next_action(NextAction::new("pvsc plan", "List the planned meals"))
                    .next_action(NextAction::new("pvsc plan cancel <meal>", "Cancel it").with_param("meal", ActionParam::new().value(id)))
                    .into())
            }),
    )
    .subcommand(
        Command::new("move", "Move a planned meal to --date at --time (its own time when absent): it keeps its dish and joins the week of its new date. Refused when a meal is already planned or eaten there, and for a meal that is not planned. The reservations are rewritten from --date, and the answer is the meal with its new holds (`reserved`), the needs stock leaves short (`uncovered`) and where it was (`moved_from`)")
            .usage("pvsc plan move <meal> --date=<YYYY-MM-DD> [--time=<time>] [--db=<path>]")
            .handler(|req| async move {
                let id = req.require_arg(0, "meal")?.to_string();
                let date = req
                    .flag("date")
                    .ok_or_else(|| fail(Error::invalid("a move needs --date", "Pass the new day, like --date=2026-12-15.")))?;
                let time = req.flag("time");
                let meal = with_store(&req, Access::Write, Some(date), |s, day| plan::move_meal(s, &id, day, time))
                    .map_err(|e| e.next_action(Scope::of(&req).on(NextAction::new("pvsc plan", "List the planned meals"))))?;
                Ok(meal
                    .output()
                    .next_action(NextAction::new("pvsc plan", "List the planned meals"))
                    .next_action(shop_action())
                    .into())
            }),
    )
    .subcommand(
        Command::new("cancel", "Cancel a planned meal; it stays in the graph as cancelled and its date and time are free again. --show-list also answers the PCSV list of the trip on --date (today when absent) at --store before and after: the lines that drop off or shrink, any that come on instead, the dollars saved, and the stock no planned meal takes any more (freed); with nothing left planned the list after is empty")
            .usage("pvsc plan cancel <meal> [--show-list] [--date=<YYYY-MM-DD>] [--store=<store>] [--db=<path>]")
            .handler(|req| async move {
                let id = req.require_arg(0, "meal")?.to_string();
                let show = req.flag_on("show-list")?;
                let shop = req.flag("store");
                let meal = with_store(&req, Access::Write, req.flag("date"), |s, day| {
                    if show { shop::cancel_with_list(s, &id, day, shop) } else { plan::cancel(s, &id).map(|row| json!(row)) }
                })?;
                Ok(meal
                    .output()
                    .next_action(NextAction::new("pvsc plan", "List the planned meals"))
                    .next_action(shop_action())
                    .into())
            }),
    )
    .subcommand(
        Command::new(
            "week",
            "Fill the empty meal times of the week (Monday to Sunday) holding --date (today when absent) from the profile: meals a day (1 dinner, 2 lunch and dinner, 3 all), busy days, diet and dislikes. --mode sets the week's mode, else it keeps its own (home when new). home: one meal out, about 80% of home meals low effort (rounded up), the rest high effort on days with time to cook, the weekend first; economical: the same with no meal out; premium: as home, shopping premium; out: every meal out. Meals already in the week count toward the split, so a rerun adds nothing. Each free time, in date order, takes the dish the graph ranks best: the stock it would use that day, due first; the named ingredients it shares with the week's other dishes; its pairing links to lots due soon; then least planned. No dish twice in a week while another fits; `why` gives each pick's reasons.",
        )
        .usage("pvsc plan week [--date=<YYYY-MM-DD>] [--mode=<mode>] [--db=<path>]")
        .handler(|req| async move {
            let mode = req.flag("mode");
            let week = with_store(&req, Access::Write, req.flag("date"), |s, day| plan::week(s, day, mode))?;
            Ok(week
                .output()
                .next_action(NextAction::new("pvsc plan", "List the planned meals"))
                .next_action(
                    NextAction::new("pvsc plan cancel <meal>", "Cancel a planned meal")
                        .with_param("meal", ActionParam::new().required(true).description("A meal id from this week")),
                )
                .into())
        }),
    )
}

fn swap_command() -> Command {
    Command::new(
        "swap",
        "What in stock could take the place of one need of a planned meal, by the graph question in queries/6-substitute.cypher. <ingredient> names the need: a named ingredient of the dish, `any <slot>`, or a lot the meal holds (its id or its name). Candidates: lots of the need's slot in the kitchen and in date on the meal's day, within the dish's minutes, not left out by the diet nor disliked down their MADE_FROM chain, with servings enough once other planned meals' PLANS_TO_USE holds are taken off (free_servings); ranked by their strong PAIRS_WITH links to the dish's other ingredients (a leftover, and a lot the meal holds, pair through the bought ingredients down their MADE_FROM chain; sum of scores, then count, each link a path), then due first; held_by_other says another meal holds part of the lot. When nothing fits: `buy`, the best-paired ingredient of the slot whose lots do not have the servings free, at its cheapest at the profile's store. --use=<lot> swaps it in: kept as (Meal)-[:SWAP]->(Lot), so the reservations give the need that lot (rewritten in the same transaction) and `ate --meal` takes it; answers the swap, what the meal held before and after, and the PCSV list of the trip on --date (today when absent) before and after: lines dropped or added, dollars saved, stock freed",
    )
    .usage("pvsc swap <meal> <ingredient> [--use=<lot>] [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let meal = req.require_arg(0, "meal")?.to_string();
        let need = req.require_arg(1, "ingredient")?.to_string();
        let lot = req.flag("use").map(str::to_string);
        let plan_action = || NextAction::new("pvsc plan", "List the planned meals and the lots each holds");
        let Some(lot) = lot else {
            let found = with_store(&req, Access::Read, req.flag("date"), |s, _| swap::candidates(s, &meal, &need))
                .map_err(|e| e.next_action(Scope::of(&req).on(plan_action())))?;
            let (top, buy, need) = (found.value["candidates"][0].clone(), found.value["buy"].clone(), found.value["need"].clone());
            let mut out = found.output();
            if top.is_object() {
                out = out.next_action(
                    NextAction::new("pvsc swap <meal> <ingredient> --use=<lot>", "Swap in the best-paired candidate")
                        .with_param("meal", ActionParam::new().value(meal.as_str()))
                        .with_param("ingredient", ActionParam::new().value(need))
                        .with_param("lot", ActionParam::new().value(top["lot"].clone())),
                );
            } else if let Some(name) = buy["ingredient"].as_str() {
                out = out.next_action(add_action(Some(name)));
            }
            return Ok(out.next_action(plan_action()).into());
        };
        let swapped = with_store(&req, Access::Write, req.flag("date"), |s, day| swap::swap(s, &meal, &need, &lot, day))
            .map_err(|e| {
                e.next_action(Scope::of(&req).on(
                    NextAction::new("pvsc swap <meal> <ingredient>", "List the lots that could take its place")
                        .with_param("meal", ActionParam::new().value(meal.as_str()))
                        .with_param("ingredient", ActionParam::new().value(need.as_str())),
                ))
            })?;
        Ok(swapped.output().next_action(plan_action()).next_action(shop_action()).into())
    })
}

fn shop_action() -> NextAction {
    NextAction::new(
        "pvsc shop pcsv [--date=<YYYY-MM-DD>] [--store=<store>]",
        "The PCSV shopping list to the next trip",
    )
}

/// The list mode `--buy` asks for.
fn list_mode(buy: bool) -> shop::ListMode {
    if buy {
        shop::ListMode::Buy
    } else {
        shop::ListMode::Preview
    }
}

fn shop_command() -> Command {
    Command::new("shop", "Shopping lists built from the plan and the kitchen").subcommand(
        Command::new(
            "pcsv",
            "Trip 1, the PCSV list for a trip on --date (today when absent) at --store (else Whole Foods in a premium week, else the profile's store): covers the planned meals up to the next shop day in the profile, from stock first (lots in the kitchen on --date, leftovers included, in date on each meal's day; a maximum flow: named needs first, due first, a later need may take a lot an earlier one can replace; a named need takes only bought lots; an unopened Pantry can serves only the meals within its fridge days of the first meal that opens it, and a Freezer lot only those within its fridge days of its thaw, the day before its first meal), then whole packs, each its own lot: fewest lines, then lowest cost, then fewest packs; a dish's need for any ingredient of a slot takes one that fits the diet, dislikes, bored-of and the dish's minutes, ties going to liked, on-sale and strongly paired ones; a disliked ingredient, or one the diet leaves out, is never bought (unmet). Packs are counted per open window (`windows`: the meals one opened or thawed pack can serve), and a line kept in the Freezer thaws per window on its thaw_on, the day before the window's first meal. A planned meal with an unmet need is `unstocked`: nothing is bought for it, its stock goes to the other meals, and it names `pvsc plan cancel` and `pvsc swap`. Answers each line's packs, price, the meals it serves and its windows; the total, the premium store's total for the same lines, the week's budget (spent before, this list, left; a warning when past it) and the stock allocation; empty when stock covers it. With nothing planned: 2 proteins, 2 carbs, 3 vegetables and 2 sauces less what is in stock (not counting what the person is bored of). --buy buys every pack as a lot on the trip of that date and store, marked pcsv, each frozen pack with its window's thaw_on and thaw command.",
        )
        .usage("pvsc shop pcsv [--date=<YYYY-MM-DD>] [--store=<store>] [--buy] [--db=<path>]")
        .handler(|req| async move {
            let shop = req.flag("store");
            let buy = req.flag_on("buy")?;
            let access = if buy { Access::Write } else { Access::Read };
            let list = with_store(&req, access, req.flag("date"), |s, day| shop::pcsv(s, day, shop, list_mode(buy)))?;
            let (trip, day, store) = (list.value["trip"]["id"].clone(), list.value["trip"]["date"].clone(), list.value["trip"]["store"].clone());
            let (empty, basis, bought) = (list.value["empty"] == true, list.value["basis"].clone(), !list.value["bought"].is_null());
            let unstocked = list.value["unstocked"][0]["meal"].clone();
            let mut out = list.output();
            if !unstocked.is_null() {
                out = out.next_action(
                    NextAction::new("pvsc plan cancel <meal>", "Cancel a planned meal this trip cannot stock (or swap its unmet need with `pvsc swap`)")
                        .with_param("meal", ActionParam::new().value(unstocked)),
                );
            }
            if bought {
                out = out
                    .next_action(NextAction::new("pvsc trip <trip>", "See the trip and its total").with_param("trip", ActionParam::new().value(trip)))
                    .next_action(NextAction::new("pvsc kitchen", "List the kitchen"));
            } else if !empty {
                out = out.next_action(
                    NextAction::new("pvsc shop pcsv --buy --date=<date> --store=<store>", "Buy this list")
                        .with_param("date", ActionParam::new().value(day))
                        .with_param("store", ActionParam::new().value(store)),
                );
            }
            if basis == "targets" {
                out = out.next_action(plan_week_action());
            }
            Ok(out.next_action(NextAction::new("pvsc plan", "List the planned meals")).into())
        }),
    )
    .subcommand(
        Command::new(
            "weekend",
            "Trip 2, the weekend list for a trip on --date (today when absent). It first answers the weekend's three questions and writes the plan they give (a rerun changes nothing more): what is on (on each --busy weekend day, comma-separated sat,sun, else the profile's busy days, a planned high-effort meal becomes an everyday dish), the one meal to look forward to (--fun=<dish>, planned on a free weekend day unless it already is: a free time first, dinner first, else in place of a planned home meal, high effort first; without --fun, the first high-effort meal already planned on a free day), and what must be used up (lots due before the next trip, with the planned meals that take them). Then the list, built as trip 1's over every planned meal from --date to the first shop day after Sunday, never for the fun dish alone: overlap names the lines that feed the fun dish and a planned meal after it, fun_only the ones that feed it alone, and a warning comes when nothing is planned after it. --store and --buy as for pcsv; --buy marks the trip weekend.",
        )
        .usage("pvsc shop weekend [--date=<YYYY-MM-DD>] [--busy=<days>] [--fun=<dish>] [--store=<store>] [--buy] [--db=<path>]")
        .handler(|req| async move {
            let shop = req.flag("store");
            let (busy, fun) = (req.flag("busy"), req.flag("fun"));
            let buy = req.flag_on("buy")?;
            let list = with_store(&req, Access::Write, req.flag("date"), |s, day| shop::weekend(s, day, busy, fun, shop, list_mode(buy)))
                .map_err(|e| e.next_action(Scope::of(&req).on(NextAction::new("pvsc dishes --effort=high", "List the weekend dishes"))))?;
            let v = &list.value;
            let (day, store) = (v["trip"]["date"].clone(), v["trip"]["store"].clone());
            let (empty, bought, no_fun, alone) = (v["empty"] == true, !v["bought"].is_null(), v["fun"].is_null(), v["fun"].is_object() && v["later_meals"] == 0);
            let (trip, next_week) = (v["trip"]["id"].clone(), v["weekend"]["next_week"].clone());
            let mut out = list.output();
            if bought {
                out = out
                    .next_action(NextAction::new("pvsc trip <trip>", "See the trip and its total").with_param("trip", ActionParam::new().value(trip)))
                    .next_action(NextAction::new("pvsc kitchen", "List the kitchen"));
            } else if !empty {
                out = out.next_action(
                    NextAction::new("pvsc shop weekend --buy --date=<date> --store=<store>", "Buy this list")
                        .with_param("date", ActionParam::new().value(day))
                        .with_param("store", ActionParam::new().value(store)),
                );
            }
            if no_fun {
                out = out.next_action(
                    NextAction::new("pvsc shop weekend --fun=<dish>", "Plan one meal to look forward to")
                        .with_param("dish", ActionParam::new().required(true).description("A dish from `pvsc dishes --effort=high`")),
                );
            }
            if alone {
                out = out.next_action(
                    NextAction::new("pvsc plan week --date=<date>", "Plan the days after the weekend, so the list also covers them")
                        .with_param("date", ActionParam::new().value(next_week)),
                );
            }
            Ok(out.next_action(NextAction::new("pvsc plan", "List the planned meals")).into())
        }),
    )
}

fn rate_action(meal: Option<Json>) -> NextAction {
    let param = match meal {
        Some(id) => ActionParam::new().value(id),
        None => ActionParam::new()
            .required(true)
            .description("A meal id from `pvsc likes` (unrated) or `pvsc ate`"),
    };
    NextAction::new("pvsc rate <meal> <score>", "Rate the meal from 1 to 5")
        .with_param("meal", param)
        .with_param(
            "score",
            ActionParam::new()
                .required(true)
                .enum_values(["1", "2", "3", "4", "5"]),
        )
}

fn likes_action() -> NextAction {
    NextAction::new(
        "pvsc likes",
        "What has been learned: liking per ingredient, dislikes, bored-of",
    )
}

fn rate_command() -> Command {
    Command::new(
        "rate",
        "Rate a meal that was eaten (at home or out) from 1 to 5; a new rating replaces the old one. Each ingredient the meal used (a leftover's own sources included) gains this rating in `pvsc likes`.",
    )
    .usage("pvsc rate <meal> <score> [--db=<path>]")
    .handler(|req| async move {
        let meal = req.require_arg(0, "meal")?.to_string();
        let score = req.require_arg(1, "score")?.to_string();
        let score: i64 = score.parse().map_err(|_| {
            fail(Error::invalid(format!("rating {score:?} is not a whole number"), "Rate the meal from 1 to 5, like `pvsc rate meal-3 4`."))
        })?;
        let rated = with_store(&req, Access::Write, None, |s, _| learning::rate(s, &meal, score))?;
        Ok(rated.output().next_action(likes_action()).next_action(NextAction::new("pvsc suggest", "Suggest the next meal")).into())
    })
}

fn dislike_command() -> Command {
    Command::new(
        "dislike",
        "Mark an ingredient disliked: never suggested (nor a leftover made from it) and never bought, even for a dish that names it; plan week leaves out dishes that name it. --undo takes the mark off.",
    )
    .usage("pvsc dislike <ingredient> [--undo] [--db=<path>]")
    .handler(|req| async move {
        let ingredient = req.require_arg(0, "ingredient")?.to_string();
        let undo = req.flag_on("undo")?;
        let marked = with_store(&req, Access::Write, None, |s, _| if undo { learning::undo_dislike(s, &ingredient) } else { learning::dislike(s, &ingredient) })?;
        Ok(marked.output().next_action(likes_action()).next_action(NextAction::new("pvsc suggest", "Suggest the next meal")).into())
    })
}

fn bored_command() -> Command {
    Command::new(
        "bored",
        "Skip an ingredient for --days days from --date (today when absent), that day included: suggest leaves it out and the lists do not pick it for a dish's any-ingredient need (a dish that names it still gets it). A new call replaces the date.",
    )
    .usage("pvsc bored <ingredient> --days=<n> [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let ingredient = req.require_arg(0, "ingredient")?.to_string();
        let days = req.flag_parse::<i64>("days")?.ok_or_else(|| {
            fail(Error::invalid("bored needs --days", "Say how long to skip it, like --days=14."))
        })?;
        let marked = with_store(&req, Access::Write, req.flag("date"), |s, today| learning::bored(s, &ingredient, today, days))?;
        Ok(marked.output().next_action(likes_action()).next_action(NextAction::new("pvsc suggest", "Suggest the next meal")).into())
    })
}

fn likes_command() -> Command {
    Command::new(
        "likes",
        "What has been learned on --date (today when absent): each ingredient's liking from the rated meals (each meal counted once per ingredient, a leftover crediting its sources), shrunk towards the mean rating by 3 prior meals, with its lift over the mean and the meals behind it; the dislikes; what the person is bored of and until when; and the latest meals not yet rated. A plain aggregate.",
    )
    .usage("pvsc likes [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let learned = with_store(&req, Access::Read, req.flag("date"), learning::likes)?;
        let first_unrated = learned.value["unrated"][0]["meal"].clone();
        let mut out = learned.output();
        if !first_unrated.is_null() {
            out = out.next_action(rate_action(Some(first_unrated)));
        }
        Ok(out
            .next_action(
                NextAction::new("pvsc dislike <ingredient>", "Never suggest or buy an ingredient")
                    .with_param("ingredient", ActionParam::new().required(true).description("An ingredient name from `pvsc catalog`")),
            )
            .next_action(NextAction::new("pvsc suggest", "Suggest the next meal"))
            .into())
    })
}

fn log_command() -> Command {
    Command::new("log", "Spending by week (Monday first): groceries paid on trips, meals eaten out, the cost of home meals, and the dollars binned; `expiring` is judged on --to (today when absent)")
        .usage("pvsc log [--from=<YYYY-MM-DD>] [--to=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let (from, to) = (req.flag("from"), req.flag("to"));
            let log = with_store(&req, Access::Read, to, |s, _| {
                let from = from.map(|d| kitchen::date_or_today(s, Some(d))).transpose()?;
                let to = to.map(|d| kitchen::date_or_today(s, Some(d))).transpose()?;
                spending::log(s, from.as_deref(), to.as_deref())
            })?;
            Ok(log.output().next_action(NextAction::new("pvsc soon", "What to eat before it is binned")).into())
        })
}

fn simulate_command() -> Command {
    Command::new(
        "simulate",
        "Simulate weeks of one kitchen from an empty one, day by day with real dates, into a fresh store (it loads the committed catalogue, pairings and dishes, built into the binary, first). Each day: bin what expired; on a Monday plan the week in its mode if it is not yet planned, and the next week (--modes cycles, default economical,home,out,premium), the same in every run whatever its shop days; shop on the first day and on each shop day (--shop-days, default the profile's), the weekend list on Saturday or Sunday, the PCSV list otherwise, and every Saturday runs the weekend list for its plan changes; a meal a bought list cannot stock (unstocked) is cancelled; thaw each frozen lot a planned meal of that day or the next holds; eat each planned meal (a dish from the lots reserved for it, swapping a short need for the best `pvsc swap` candidate, else the first suggestion, else out at a plausible price; a meal not eaten for want of stock is a miss; the seed skips about 1 planned home dish in 10 for a meal out, and makes about 1 day in 4 busy, when a dish longer than the profile's minutes gives way to the first suggestion); keep leftovers of high-effort dishes, and in an economical week only of what is left in lots due within 2 days; rate each meal around a hidden taste the seed fixes, dislike an ingredient the person secretly dislikes after 2 poorly rated meals with it, and be bored for 7 days of a sauce in 3 of the last 4 home meals. One seed gives one run. Answers each week's trips (lines, total, premium total), meals by status, eat-out spend, binned dollars, misses and what they cost, and the stock left at the end in dollars; `expiring` is judged on the last simulated day.",
    )
    .usage("pvsc simulate --start=<YYYY-MM-DD> [--weeks=<n>] [--seed=<n>] [--shop-days=<days>] [--modes=<mode,mode>] [--db=<path>]")
    .handler(|req| async move {
        let start = req.flag("start").map(str::to_string).ok_or_else(|| {
            fail(Error::invalid("simulate needs --start", "Pass the first day, a Monday, like --start=2026-12-07."))
        })?;
        let weeks = req.flag_parse::<i64>("weeks")?.unwrap_or(4);
        let seed = req.flag_parse::<u64>("seed")?.unwrap_or(1);
        let shop_days = req.flag("shop-days").map(str::to_string);
        let modes = req.flag("modes").map(str::to_string);
        // `expiring` is judged on the last simulated day.
        let run = with_store_judged(
            &req,
            Access::Write,
            None,
            |s, _| {
                load_committed(s)?;
                simulate::simulate(s, &simulate::Options { start: &start, weeks, seed, shop_days: shop_days.as_deref(), modes: modes.as_deref() })
            },
            |run, today| run["end"].as_str().map_or(today, str::to_string),
        )?;
        let (from, to) = (run.value["start"].clone(), run.value["end"].clone());
        // The other arm of the comparison: one Tuesday trip, or two.
        let other = if run.value["shop_days"].as_array().is_some_and(|d| d.len() > 1) { "tue" } else { "tue,sat" };
        Ok(run
            .output()
            .next_action(
                NextAction::new("pvsc log --from=<from> --to=<to>", "Spending by week over the run")
                    .with_param("from", ActionParam::new().value(from))
                    .with_param("to", ActionParam::new().value(to.clone())),
            )
            .next_action(NextAction::new("pvsc likes --date=<date>", "What the ratings taught").with_param("date", ActionParam::new().value(to)))
            .next_action(
                NextAction::new("pvsc simulate --start=<start> --weeks=<weeks> --seed=<seed> --shop-days=<days> --db=<path>", "The same weeks with other shop days, into another store, to compare binned dollars and misses")
                    .with_param("start", ActionParam::new().value(start.as_str()))
                    .with_param("weeks", ActionParam::new().value(weeks))
                    .with_param("seed", ActionParam::new().value(seed))
                    .with_param("days", ActionParam::new().value(other))
                    .with_param("path", ActionParam::new().required(true).description("A new store path, not this one")),
            )
            .into())
    })
}

/// A path as its canonical parent directory and its file name, so two
/// spellings of one file compare equal before the file exists.
fn file_key(path: &str) -> (PathBuf, Option<OsString>) {
    let p = Path::new(path);
    let parent = p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    (
        parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf()),
        p.file_name().map(|n| n.to_os_string()),
    )
}

/// Build the demo store at `path` from nothing: seed 1's two-trip run
/// there, the comparison's other runs in memory. Checked before anything is deleted: `path` must
/// be a `.rl` file and `out` (where the answer goes) must not be it. The
/// answer carries `expiring`, read on the demo's own day.
fn run_demo(path: &str, out: Option<&str>) -> pvsc::Result<Json> {
    let file = Path::new(path);
    if path != ":memory:" && (file.extension().is_none_or(|e| e != "rl") || file.is_dir()) {
        return Err(Error::invalid(
            format!("the demo rebuilds its store from nothing, and {path} is not a .rl file"),
            "Pass --db=<path>.rl, like --db=data/pvsc.rl (the default).",
        ));
    }
    if let Some(out) = out
        && file_key(out) == file_key(path)
    {
        return Err(Error::invalid(
            format!("--out={out} is the store the demo builds"),
            "Write the answer elsewhere, like --out=docs/demo-output.json.",
        ));
    }
    if file.is_file() {
        std::fs::remove_file(file)?;
    }
    let mut store = Store::open(path)?;
    let built = demo::demo(&mut store).and_then(|value| {
        let today = value["today"].as_str().unwrap_or_default().to_string();
        let expiring = kitchen::expiring(&mut store, &today)?;
        Ok(with_expiring(value, expiring))
    });
    let closed = store.close();
    let value = built?;
    closed?;
    Ok(value)
}

fn demo_command() -> Command {
    Command::new(
        "demo",
        "Build the demo store from nothing, with no key and no network: delete --db (a .rl file, default data/pvsc.rl; PVSC_DB is never used here, so a kitchen it names is safe), load the committed catalogue, pairings and dishes, simulate 8 weeks from 2026-12-07 (the four week modes twice) with seed 1 (the seed whose two-trip run fires every rule of the simulated person: swap, dislike, bored) and two trips a week (tue,sat); compare three arms (two trips, one on Tuesday, one on Saturday) on seed 1 and four more seeds (each other run in memory): binned dollars beside misses and what they cost, unmet needs, groceries, eating out and the stock left at the end, summed, by week mode and by food, with seed 1's weeks, first stocking trip and binned items; plan the next week; then answer the graph questions (first one purchase, start to finish, with the cancel of a meal holding it in a rolled-back transaction; then follow the grocery loop, use it up, follow the dollar, cancel a meal in a rolled-back transaction, why this suggestion, substitute), each with its Cypher from queries/. --out also writes the answer to a file, never the store itself.",
    )
    .usage("pvsc demo [--db=<path.rl>] [--out=<file.json>]")
    .handler(|req| async move {
        let path = req.flag("db").unwrap_or(DEFAULT_DB).to_string();
        let result = run_demo(&path, req.flag("out")).map_err(fail)?;
        if let Some(out) = req.flag("out") {
            let write = || -> io::Result<()> {
                if let Some(dir) = Path::new(out).parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(out, serde_json::to_string_pretty(&result).unwrap_or_default() + "\n")
            };
            write().map_err(|e| fail(e.into()))?;
        }
        let today = result["today"].clone();
        Ok(CommandOutput::new(result.clone())
            .next_action(
                NextAction::new("pvsc kitchen --date=<date> --db=<path>", "The kitchen on the demo's day")
                    .with_param("date", ActionParam::new().value(today.clone()))
                    .with_param("path", ActionParam::new().value(path.as_str())),
            )
            .next_action(
                NextAction::new("pvsc suggest --date=<date> --db=<path>", "The next meal from what is in stock")
                    .with_param("date", ActionParam::new().value(today))
                    .with_param("path", ActionParam::new().value(path.as_str())),
            )
            .next_action(
                NextAction::new("pvsc log --db=<path>", "Spending by week over the simulated weeks")
                    .with_param("path", ActionParam::new().value(path.as_str())),
            )
            .next_action(
                NextAction::new("relate query --database <path> --read-only < <query>", "Ask a graph question yourself, read-only")
                    .with_param("path", ActionParam::new().value(path.as_str()))
                    .with_param("query", ActionParam::new().value(queries::FOLLOW_THE_DOLLAR.file)),
            ))
    })
}

fn pairings_command() -> Command {
    Command::new("pairings", "Ingredient pairings scored by the Epicure MCP").subcommand(
        Command::new(
            "refresh",
            "Score every cross-slot pair of catalogue ingredients with Epicure's pairing_score and save data/pairings.csv. Resumes: pairs already in the file are skipped; delete the file to score all again. Opens no store, so it answers no expiring list.",
        )
        .usage("pvsc pairings refresh [--catalog=<csv>] [--out=<csv>] [--delay-ms=<ms>]")
        .stream_handler(|req, out| async move {
            let catalog_path = req.flag("catalog").unwrap_or(catalog::DEFAULT_CATALOG).to_string();
            let out_path = req.flag("out").unwrap_or(pairings::DEFAULT_PAIRINGS).to_string();
            let delay = Duration::from_millis(req.flag_parse::<u64>("delay-ms")?.unwrap_or(500));
            let ingredients = catalog::parse(&read_file(&catalog_path)?).map_err(fail)?;
            let report = pairings::refresh(&ingredients, Path::new(&out_path), pairings::EPICURE_URL, delay, |done, todo| {
                if done % 25 == 0 || done == todo {
                    // A reader that went away does not stop the run: the file keeps every answer.
                    let _ = out.emit(&StreamEvent::Progress {
                        name: "pairings".into(),
                        percent: Some((done * 100 / todo.max(1)) as u8),
                        message: Some(format!("{done} of {todo} pairs")),
                    });
                }
            })
            .map_err(|e| fail(e).next_action(NextAction::new("pvsc pairings refresh", "Rerun to resume where it stopped")))?;
            Ok(CommandOutput::new(json!({
                "file": out_path,
                "pairs": report.pairs,
                "already_saved": report.already_saved,
                "scored": report.scored,
                "unknown_to_epicure": report.unknown,
            }))
            .next_action(NextAction::new("pvsc catalog load", "Load the new pairings into the store")))
        }),
    )
}

fn cli() -> AgentCli {
    AgentCli::new("pvsc", "Plan meals and groceries with PCSV (Protein, Carbohydrate, Sauce, Vegetable) on a Relate graph. Every command takes --db=<path> (else PVSC_DB, else data/pvsc.rl; demo ignores PVSC_DB), and every command that opens the store answers `expiring`: the lots due within 2 days of the command's day. A command that only reads opens the store read-only; one that writes runs in one transaction, so a failed command changes nothing. Every next action carries the command's --db, and its --date when it was given one.")
        .version(env!("CARGO_PKG_VERSION"))
        .command(status_command())
        .command(catalog_command())
        .command(pairings_command())
        .command(kitchen_command())
        .command(soon_command())
        .command(bin_command())
        .command(trip_command())
        .command(profile_command())
        .command(suggest_command())
        .command(ate_command())
        .command(dishes_command())
        .command(plan_command())
        .command(shop_command())
        .command(swap_command())
        .command(log_command())
        .command(rate_command())
        .command(dislike_command())
        .command(bored_command())
        .command(likes_command())
        .command(simulate_command())
        .command(demo_command())
        .skill()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    cli().run_env().await.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agcli::Envelope;

    async fn ok(args: &[&str]) -> serde_json::Value {
        let run = cli().run(args.iter().copied()).await;
        match run.envelope() {
            Envelope::Success(answer) => answer.result.clone(),
            _ => panic!("{}", run.to_json()),
        }
    }

    #[test]
    fn command_tree_is_clean() {
        let report = cli().audit();
        assert!(report.is_clean(), "{report:?}");
    }

    #[tokio::test]
    async fn command_tree_has_the_spending_commands() {
        let root = ok(&["pvsc"]).await;
        let tree = root["commands"].to_string();
        for name in [
            "\"bin\"",
            "\"trip\"",
            "\"log\"",
            "\"ate\"",
            "\"soon\"",
            "\"dishes\"",
            "\"plan\"",
            "\"week\"",
            "\"cancel\"",
            "\"shop\"",
            "\"pcsv\"",
            "\"weekend\"",
            "\"rate\"",
            "\"dislike\"",
            "\"bored\"",
            "\"likes\"",
            "\"simulate\"",
            "\"demo\"",
        ] {
            assert!(tree.contains(name), "{name} missing from {tree}");
        }
    }

    #[tokio::test]
    async fn status_on_memory_store() {
        let result = ok(&["pvsc", "status", "--db=:memory:"]).await;
        assert_eq!(result["path"], ":memory:");
        assert!(result["constraints"].as_array().unwrap().len() >= 6);
        assert_eq!(
            result["expiring"],
            json!([]),
            "every store answer has the expiring line"
        );
    }

    #[tokio::test]
    async fn profile_set_answers_with_weights() {
        let result = ok(&[
            "pvsc",
            "profile",
            "set",
            "--db=:memory:",
            "--tier=premium",
            "--meals=3",
            "--variety=high",
        ])
        .await;
        assert_eq!(result["saved"], true);
        assert_eq!(result["answers"]["meals_per_day"], 3);
        assert_eq!(result["weights"]["store"], "Whole Foods");
        assert_eq!(result["weights"]["sauce_window"], 3);
        let run = cli()
            .run(["pvsc", "profile", "set", "--db=:memory:", "--diet=keto"])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
    }

    #[tokio::test]
    async fn catalog_load_reports_the_strong_links() {
        let result = ok(&["pvsc", "catalog", "load", "--db=:memory:"]).await;
        let paired = &result["pairings"];
        assert_eq!(paired["per_slot"], 3);
        assert!(paired["loaded"].as_u64().unwrap() < paired["scored"].as_u64().unwrap());
        assert_eq!(paired["without_links"], json!([]));
    }

    #[tokio::test]
    async fn plan_a_week_cancel_and_eat_a_planned_meal() {
        let dir = std::env::temp_dir().join(format!("pvsc-plan-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        let loaded = ok(&["pvsc", "catalog", "load", db]).await;
        assert!(loaded["dishes"]["dishes"].as_u64().unwrap() >= 14);
        let high = ok(&["pvsc", "dishes", "--effort=high", db]).await;
        assert!(
            high["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["dish"] == "ramen from scratch")
        );
        let week = ok(&["pvsc", "plan", "week", "--date=2026-12-09", db]).await;
        assert_eq!(week["week"], "2026-12-07");
        assert_eq!(week["planned"]["meals"], json!(14));
        let plan = ok(&["pvsc", "plan", "--from=2026-12-07", "--to=2026-12-13", db]).await;
        assert_eq!(plan["count"], json!(14));
        let first = plan["items"][0]["meal"].as_str().unwrap().to_string();
        let cancelled = ok(&["pvsc", "plan", "cancel", &first, db]).await;
        assert_eq!(cancelled["status"], "cancelled");
        let added = ok(&[
            "pvsc",
            "plan",
            "add",
            "fried rice",
            "--date=2026-12-07",
            "--time=lunch",
            db,
        ])
        .await;
        assert_eq!(added["dish"], "fried rice");
        let meal = added["meal"].as_str().unwrap().to_string();
        for food in ["eggs", "rice", "soy sauce", "frozen peas"] {
            ok(&["pvsc", "kitchen", "add", food, "--date=2026-12-07", db]).await;
        }
        let eat = format!("--meal={meal}");
        // Eggs and rice alone leave the soy sauce and the vegetable short.
        let run = cli()
            .run([
                "pvsc",
                "ate",
                "lot-1",
                "lot-2",
                &eat,
                "--date=2026-12-07",
                db,
            ])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        assert!(
            run.to_json().to_string().contains("soy sauce (sauce)"),
            "{}",
            run.to_json()
        );
        let eaten = ok(&[
            "pvsc",
            "ate",
            "lot-1",
            "lot-2",
            "lot-3",
            "lot-4",
            &eat,
            "--date=2026-12-07",
            db,
        ])
        .await;
        assert_eq!(eaten["status"], "eaten");
        assert_eq!(eaten["dish"], "fried rice");
        assert_eq!(eaten["time"], "lunch", "the planned time");
        assert_eq!(eaten["missing"], json!([]));
        let run = cli()
            .run(["pvsc", "plan", "cancel", meal.as_str(), db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        let run = cli().run(["pvsc", "plan", "add", "lasagne", db]).await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn plan_lists_the_lots_reserved_for_each_meal() {
        let dir = std::env::temp_dir().join(format!("pvsc-reserve-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        ok(&["pvsc", "plan", "add", "fried rice", "--date=2026-12-09", db]).await;
        for food in ["eggs", "rice", "soy sauce"] {
            ok(&["pvsc", "kitchen", "add", food, "--date=2026-12-08", db]).await;
        }
        let envelope =
            |run: agcli::Execution| serde_json::from_str::<Json>(&run.to_json()).unwrap();
        let plan = envelope(cli().run(["pvsc", "plan", "--from=2026-12-08", db]).await);
        let meal = &plan["result"]["items"][0];
        assert_eq!(meal["reserved"].as_array().unwrap().len(), 3, "{plan}");
        assert_eq!(
            meal["uncovered"],
            json!([{"slot": "vegetable", "need": "any vegetable", "servings": 1.0}])
        );
        let eat = plan["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["command"].as_str().unwrap().starts_with("pvsc ate"))
            .unwrap();
        assert_eq!(
            eat["params"]["lots"]["required"], true,
            "a need is uncovered: {eat}"
        );
        // The kitchen add rewrites the reservations: now the plan names every lot.
        ok(&["pvsc", "kitchen", "add", "carrots", "--date=2026-12-08", db]).await;
        let plan = envelope(cli().run(["pvsc", "plan", "--from=2026-12-08", db]).await);
        assert_eq!(plan["result"]["items"][0]["uncovered"], json!([]));
        let eat = plan["next_actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["command"].as_str().unwrap().starts_with("pvsc ate"))
            .unwrap();
        assert_eq!(
            eat["params"]["lots"]["value"],
            json!("lot-4 lot-2 lot-1 lot-3"),
            "any-ingredient needs first: {eat}"
        );
        let eaten = ok(&[
            "pvsc",
            "ate",
            "lot-4",
            "lot-2",
            "lot-1",
            "lot-3",
            "--meal=meal-1",
            "--date=2026-12-09",
            db,
        ])
        .await;
        assert_eq!(eaten["missing"], json!([]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_meal_planned_out_is_offered_as_eaten_out() {
        let dir = std::env::temp_dir().join(format!("pvsc-plan-out-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        ok(&[
            "pvsc",
            "plan",
            "week",
            "--date=2026-12-07",
            "--mode=out",
            db,
        ])
        .await;
        let run = cli().run(["pvsc", "plan", "--from=2026-12-07", db]).await;
        let Envelope::Success(plan) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(plan.result["items"][0]["out"], true);
        let action = plan
            .next_actions
            .iter()
            .find(|a| a.command.starts_with("pvsc ate"))
            .unwrap();
        assert!(
            action
                .command
                .starts_with("pvsc ate --out --cost=<usd> --meal=<meal>"),
            "{}",
            action.command
        );
        let params = action.params.as_ref().unwrap();
        let (meal, date) = (
            params["meal"].value.clone().unwrap(),
            params["date"].value.clone().unwrap(),
        );
        let eaten = ok(&[
            "pvsc",
            "ate",
            "--out",
            "--cost=12",
            &format!("--meal={}", meal.as_str().unwrap()),
            &format!("--date={}", date.as_str().unwrap()),
            db,
        ])
        .await;
        assert_eq!(eaten["status"], "out");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn partial_eats_a_planned_dish_short_and_lists_what_is_missing() {
        let dir = std::env::temp_dir().join(format!("pvsc-partial-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        let added = ok(&["pvsc", "plan", "add", "fried rice", "--date=2026-12-07", db]).await;
        let eat = format!("--meal={}", added["meal"].as_str().unwrap());
        ok(&["pvsc", "kitchen", "add", "eggs", "--date=2026-12-07", db]).await;
        ok(&["pvsc", "kitchen", "add", "rice", "--date=2026-12-07", db]).await;
        let run = cli()
            .run(["pvsc", "ate", "lot-1", "--partial", "--date=2026-12-07", db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE, "--partial needs --meal");
        let eaten = ok(&[
            "pvsc",
            "ate",
            "lot-1",
            "lot-2",
            &eat,
            "--partial",
            "--date=2026-12-07",
            db,
        ])
        .await;
        assert_eq!(eaten["status"], "eaten");
        assert_eq!(
            eaten["missing"],
            json!([{"slot": "sauce", "ingredient": "soy sauce", "servings": 1.0}, {"slot": "vegetable", "ingredient": null, "servings": 1.0}])
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn shop_pcsv_lists_buys_and_shows_what_a_cancel_drops() {
        let dir = std::env::temp_dir().join(format!("pvsc-shop-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        let empty = ok(&["pvsc", "shop", "pcsv", "--date=2026-12-08", db]).await;
        assert_eq!(empty["basis"], "targets", "nothing planned");
        assert_eq!(empty["expiring"], json!([]));
        let rice = ok(&["pvsc", "plan", "add", "fried rice", "--date=2026-12-09", db]).await;
        ok(&["pvsc", "plan", "add", "tacos", "--date=2026-12-10", db]).await;
        let list = ok(&["pvsc", "shop", "pcsv", "--date=2026-12-08", db]).await;
        assert_eq!(list["basis"], "planned");
        assert_eq!(list["trip"]["next_trip"], "2026-12-12");
        assert_eq!(list["count"], json!(6));
        let shown = ok(&[
            "pvsc",
            "plan",
            "cancel",
            rice["meal"].as_str().unwrap(),
            "--show-list",
            "--date=2026-12-08",
            db,
        ])
        .await;
        assert_eq!(shown["meal"]["status"], "cancelled");
        assert!(!shown["dropped"].as_array().unwrap().is_empty());
        let bought = ok(&["pvsc", "shop", "pcsv", "--buy", "--date=2026-12-08", db]).await;
        assert_eq!(
            bought["bought"].as_array().unwrap().len(),
            bought["packs"].as_u64().unwrap() as usize,
            "a lot a pack"
        );
        let trip = ok(&["pvsc", "trip", "trip-2026-12-08-kroger", db]).await;
        assert_eq!(
            trip["bought"].as_array().unwrap().len(),
            bought["packs"].as_u64().unwrap() as usize
        );
        let after = ok(&["pvsc", "shop", "pcsv", "--date=2026-12-08", db]).await;
        assert_eq!(after["empty"], true, "{after}");
        let run = cli()
            .run(["pvsc", "shop", "pcsv", "--store=aldi", db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn shop_weekend_plans_the_fun_dish_and_buys_a_weekend_trip() {
        let dir = std::env::temp_dir().join(format!("pvsc-weekend-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        ok(&["pvsc", "plan", "add", "fried rice", "--date=2026-12-14", db]).await;
        let list = ok(&[
            "pvsc",
            "shop",
            "weekend",
            "--date=2026-12-12",
            "--busy=sun",
            "--fun=ramen from scratch",
            db,
        ])
        .await;
        assert_eq!(list["fun"]["date"], "2026-12-12", "Sunday is busy");
        assert_eq!(list["trip"]["kind"], "weekend");
        assert!(!list["overlap"].as_array().unwrap().is_empty());
        assert_eq!(list["expiring"], json!([]));
        assert_eq!(list["weekend"]["next_week"], "2026-12-14");
        let bought = ok(&[
            "pvsc",
            "shop",
            "weekend",
            "--buy",
            "--date=2026-12-12",
            "--busy=sun",
            db,
        ])
        .await;
        assert_eq!(
            bought["fun"]["dish"], "ramen from scratch",
            "already planned"
        );
        assert_eq!(
            bought["bought"].as_array().unwrap().len(),
            bought["packs"].as_u64().unwrap() as usize,
            "a lot a pack"
        );
        let run = cli()
            .run(["pvsc", "shop", "weekend", "--busy=mon", db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        let run = cli()
            .run(["pvsc", "shop", "weekend", "--fun=lasagne", db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn rate_dislike_bored_and_likes() {
        let dir = std::env::temp_dir().join(format!("pvsc-learn-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        ok(&["pvsc", "kitchen", "add", "eggs", "--date=2026-12-07", db]).await;
        let run = cli()
            .run(["pvsc", "ate", "lot-1", "--date=2026-12-07", db])
            .await;
        let Envelope::Success(eaten) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert!(
            eaten
                .next_actions
                .iter()
                .any(|a| a.command.starts_with("pvsc rate")),
            "ate points to rate"
        );
        let run = cli().run(["pvsc", "likes", "--date=2026-12-07", db]).await;
        let Envelope::Success(learned) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(learned.result["unrated"][0]["meal"], "meal-1");
        assert!(
            learned
                .next_actions
                .iter()
                .any(|a| a.command.starts_with("pvsc rate"))
        );
        let rated = ok(&["pvsc", "rate", "meal-1", "4", db]).await;
        assert_eq!(rated["score"], 4);
        assert_eq!(rated["ingredients"], json!(["eggs"]));
        let disliked = ok(&["pvsc", "dislike", "cucumbers", db]).await;
        assert_eq!(disliked["dislikes"], json!(["cucumbers"]));
        let bored = ok(&["pvsc", "bored", "rice", "--days=3", "--date=2026-12-07", db]).await;
        assert_eq!(bored["until"], "2026-12-09");
        let learned = ok(&["pvsc", "likes", "--date=2026-12-07", db]).await;
        assert_eq!(learned["rated_meals"], 1);
        assert_eq!(learned["items"][0]["ingredient"], "eggs");
        assert_eq!(learned["bored"][0]["ingredient"], "rice");
        assert_eq!(learned["dislikes"], json!(["cucumbers"]));
        let profile = ok(&["pvsc", "profile", db]).await;
        assert_eq!(
            profile["saved"], false,
            "a rating does not save profile answers"
        );
        let run = cli().run(["pvsc", "rate", "meal-1", "nine", db]).await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        let run = cli().run(["pvsc", "rate", "meal-9", "3", db]).await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        let run = cli().run(["pvsc", "bored", "rice", db]).await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        let run = cli().run(["pvsc", "dislike", "lasagne", db]).await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn simulate_runs_a_week_into_a_fresh_store_only() {
        let run = cli()
            .run([
                "pvsc",
                "simulate",
                "--db=:memory:",
                "--start=2026-12-07",
                "--weeks=1",
                "--seed=3",
            ])
            .await;
        let Envelope::Success(sim) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(sim.result["weeks"].as_array().unwrap().len(), 1);
        assert_eq!(sim.result["end"], "2026-12-13");
        assert!(sim.result["totals"]["trips"].as_u64().unwrap() >= 2);
        assert!(sim.result["expiring"].is_array());
        assert!(
            sim.next_actions
                .iter()
                .any(|a| a.command.starts_with("pvsc simulate")),
            "points to the matched run"
        );
        let run = cli().run(["pvsc", "simulate", "--db=:memory:"]).await;
        assert_eq!(run.exit_code(), ExitCode::USAGE, "--start is required");
        let dir = std::env::temp_dir().join(format!("pvsc-sim-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        ok(&["pvsc", "catalog", "load", db.as_str()]).await;
        ok(&[
            "pvsc",
            "kitchen",
            "add",
            "eggs",
            "--date=2026-12-07",
            db.as_str(),
        ])
        .await;
        let run = cli()
            .run([
                "pvsc",
                "simulate",
                "--start=2026-12-07",
                "--weeks=1",
                db.as_str(),
            ])
            .await;
        assert_eq!(
            run.exit_code(),
            ExitCode::USAGE,
            "a store with a kitchen is refused"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn demo_rebuilds_only_a_rl_file_and_writes_its_answer() {
        let dir = std::env::temp_dir().join(format!("pvsc-demo-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = cli()
            .run(["pvsc", "demo", &format!("--db={}", dir.display())])
            .await;
        assert_eq!(
            run.exit_code(),
            ExitCode::USAGE,
            "a directory is not rebuilt"
        );
        let notes = dir.join("notes.txt");
        std::fs::write(&notes, "keep").unwrap();
        let run = cli()
            .run(["pvsc", "demo", &format!("--db={}", notes.display())])
            .await;
        assert_eq!(
            run.exit_code(),
            ExitCode::USAGE,
            "nor a file that is not .rl"
        );
        assert_eq!(std::fs::read_to_string(&notes).unwrap(), "keep");

        let (db, out) = (dir.join("demo.rl"), dir.join("out/demo.json"));
        std::fs::write(&db, "not a store").unwrap();
        let run = cli()
            .run([
                "pvsc",
                "demo",
                &format!("--db={}", db.display()),
                &format!("--out={}", out.display()),
            ])
            .await;
        let Envelope::Success(demo) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(demo.result["today"], "2027-02-01");
        assert!(demo.result["expiring"].is_array());
        assert!(
            demo.next_actions
                .iter()
                .any(|a| a.command.starts_with("relate query"))
        );
        let written: Json = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(written, demo.result, "--out writes the answer");
        let status = ok(&["pvsc", "status", &format!("--db={}", db.display())]).await;
        assert!(
            status["labels"].to_string().contains("\"Trip\""),
            "the old file was replaced by the demo store"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn suggest_on_an_empty_kitchen_points_to_kitchen_add() {
        let run = cli().run(["pvsc", "suggest", "--db=:memory:"]).await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        let Envelope::Error(failure) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(failure.error.code, ErrorCode::new("MEAL_NOT_FOUND"));
        assert!(
            failure
                .next_actions
                .iter()
                .any(|a| a.command.starts_with("pvsc kitchen add"))
        );
    }

    #[tokio::test]
    async fn plan_warns_about_overdue_meals_and_kitchen_add_answers_every_pack() {
        let dir = std::env::temp_dir().join(format!("pvsc-overdue-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        let added = ok(&[
            "pvsc",
            "kitchen",
            "add",
            "chicken thighs",
            "--qty=2",
            "--location=Freezer",
            "--date=2026-12-07",
            db,
        ])
        .await;
        assert_eq!(added["count"], json!(2), "{added}");
        assert_eq!(
            added["lots"][1]["thaw"],
            "pvsc kitchen move lot-2 --to=Fridge --date=<the day before the meal>"
        );
        let late =
            ok(&["pvsc", "plan", "add", "fried rice", "--date=2026-12-05", db]).await["meal"]
                .clone();
        let run = cli().run(["pvsc", "plan", "--from=2026-12-08", db]).await;
        let Envelope::Success(listed) = run.envelope() else {
            panic!("{}", run.to_json())
        };
        assert_eq!(listed.result["overdue"][0]["meal"], late);
        assert!(
            listed.result["warnings"][0]
                .as_str()
                .unwrap()
                .contains("before 2026-12-08"),
            "{}",
            listed.result
        );
        assert!(
            listed
                .next_actions
                .iter()
                .any(|a| a.command.starts_with("pvsc plan cancel"))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_store_on_disk_answers_expiring_and_logs_spending() {
        let dir = std::env::temp_dir().join(format!("pvsc-cli-test-{}", std::process::id()));
        let db = format!("--db={}", dir.join("t.rl").display());
        let db = db.as_str();
        ok(&["pvsc", "catalog", "load", db]).await;
        let lot = ok(&[
            "pvsc",
            "kitchen",
            "add",
            "chicken thighs",
            "--date=2026-12-01",
            db,
        ])
        .await;
        assert_eq!(lot["trip"], "trip-2026-12-01-kroger");
        assert_eq!(lot["count"], json!(1));
        assert_eq!(lot["lots"][0]["lot"], "lot-1");
        // Chicken keeps 2 days in the fridge: due 12-03, so it is expiring on 12-02.
        assert_eq!(lot["expiring"][0]["lot"], "lot-1");
        let kitchen = ok(&["pvsc", "kitchen", "--date=2026-12-10", db]).await;
        assert_eq!(kitchen["items"][0]["lot"], "lot-1");
        assert_eq!(
            kitchen["expiring"][0]["days_left"],
            json!(-7),
            "past and not binned still shows"
        );
        let out = ok(&[
            "pvsc",
            "ate",
            "--out",
            "--cost=14.5",
            "--date=2026-12-02",
            db,
        ])
        .await;
        assert_eq!(out["status"], "out");
        let binned = ok(&["pvsc", "bin", "lot-1", "--date=2026-12-04", db]).await;
        assert_eq!(binned["servings_left"], json!(0.0));
        assert_eq!(
            binned["expiring"],
            json!([]),
            "a binned lot is no longer expiring"
        );
        let log = ok(&["pvsc", "log", db]).await;
        assert_eq!(log["weeks"][0]["week"], "2026-11-30");
        assert_eq!(log["weeks"][0]["groceries"], json!(2.49));
        assert_eq!(log["weeks"][0]["eat_out"], json!(14.5));
        assert_eq!(log["weeks"][0]["binned"], json!(2.49));
        assert_eq!(log["totals"]["spent"], json!(16.99));
        let trip = ok(&["pvsc", "trip", "trip-2026-12-01-kroger", db]).await;
        assert_eq!(trip["total"], json!(2.49));
        let run = cli().run(["pvsc", "ate", "lot-1", "--cost=3", db]).await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        let run = cli()
            .run(["pvsc", "ate", "lot-1", "--leftover-servings=2", db])
            .await;
        assert_eq!(run.exit_code(), ExitCode::USAGE);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
