//! The `pvsc` command line: parses arguments with agcli and calls the library.
//! Every command answers one JSON envelope with `next_actions`.

use agcli::{
    ActionParam, AgentCli, Command, CommandError, CommandOutput, CommandRequest, ErrorCode, ExitCode, NextAction,
    StreamEvent,
};
use pvsc::store::DEFAULT_DB;
use pvsc::{Store, catalog, kitchen, pairings, profile, suggest};
use serde_json::{Value as Json, json};

/// The store path: `--db`, else `PVSC_DB`, else `data/pvsc.rl`.
fn db_path(req: &CommandRequest) -> String {
    req.flag("db")
        .map(str::to_string)
        .or_else(|| std::env::var("PVSC_DB").ok())
        .unwrap_or_else(|| DEFAULT_DB.to_string())
}

/// Turn a library error into the envelope's error.
fn fail(e: pvsc::Error) -> CommandError {
    let exit = match &e {
        pvsc::Error::NotFound { .. } => ExitCode::NOT_FOUND,
        pvsc::Error::Invalid { .. } => ExitCode::USAGE,
        pvsc::Error::Http(_) => ExitCode::API,
        _ => ExitCode::ERROR,
    };
    CommandError::new(ErrorCode::owned(e.code()), e.to_string(), e.fix())
        .exit_code(exit)
        .retryable(e.retryable())
}

/// Open the store for one command, run `f`, and close (checkpoint) it.
fn with_store<T>(req: &CommandRequest, f: impl FnOnce(&mut Store) -> pvsc::Result<T>) -> Result<T, CommandError> {
    let mut store = Store::open(&db_path(req)).map_err(fail)?;
    let out = f(&mut store);
    let closed = store.close();
    let value = out.map_err(fail)?;
    closed.map_err(fail)?;
    Ok(value)
}

fn status_command() -> Command {
    Command::new("status", "Open the store, make sure its schema is in place, and count its nodes by label")
        .usage("pvsc status [--db=<path>]")
        .handler(|req| async move {
            let status = with_store(&req, |s| s.status())?;
            Ok(CommandOutput::new(status).next_action(NextAction::new("pvsc", "See every command")))
        })
}

/// Read a whole file, naming it in the error.
fn read_file(path: &str) -> Result<String, CommandError> {
    std::fs::read_to_string(path).map_err(|e| {
        CommandError::new(
            ErrorCode::new("FILE_UNREADABLE"),
            format!("cannot read {path}: {e}"),
            "Run pvsc from the repository root, or pass the file's path.",
        )
        .exit_code(ExitCode::NOT_FOUND)
    })
}

fn rows_output(rows: Vec<pvsc::store::Row>) -> CommandOutput {
    CommandOutput::list(rows.into_iter().map(Json::Object).collect())
}

fn catalog_command() -> Command {
    Command::new("catalog", "List the catalogue: ingredients by PCSV slot, each with its Kroger and Whole Foods product")
        .usage("pvsc catalog [--slot=<slot>] [--db=<path>]")
        .handler(|req| async move {
            let slot = req.flag("slot").map(str::to_string);
            let rows = with_store(&req, |s| catalog::list(s, slot.as_deref()))?;
            let empty = rows.is_empty();
            let mut out = rows_output(rows);
            if empty {
                out = out.next_action(NextAction::new("pvsc catalog load", "Load the catalogue and pairings into the store"));
            } else {
                out = out.next_action(add_action(None));
            }
            Ok(out)
        })
        .subcommand(
            Command::new("load", "Load data/catalog.csv and data/pairings.csv into the store; only strong pairings become PAIRS_WITH links (the 3 best for either ingredient against the other's slot); safe to rerun")
                .usage("pvsc catalog load [--catalog=<csv>] [--pairings=<csv>] [--db=<path>]")
                .handler(|req| async move {
                    let catalog_path = req.flag("catalog").unwrap_or(catalog::DEFAULT_CATALOG);
                    let pairings_path = req.flag("pairings").unwrap_or(pairings::DEFAULT_PAIRINGS);
                    let ingredients = catalog::parse(&read_file(catalog_path)?).map_err(fail)?;
                    let saved = pairings::parse_csv(&read_file(pairings_path)?).map_err(fail)?;
                    let (counts, paired) = with_store(&req, |s| {
                        let counts = catalog::load(s, &ingredients)?;
                        let paired = pairings::load(s, &saved)?;
                        Ok((counts, paired))
                    })?;
                    Ok(CommandOutput::new(json!({"catalog": counts, "pairings": paired}))
                        .next_action(NextAction::new("pvsc catalog", "List the catalogue"))
                        .next_action(add_action(None)))
                }),
        )
}

fn add_action(ingredient: Option<&str>) -> NextAction {
    let param = match ingredient {
        Some(name) => ActionParam::new().value(name),
        None => ActionParam::new().required(true).description("An ingredient name from `pvsc catalog`"),
    };
    NextAction::new("pvsc kitchen add <ingredient> [--qty=<units>]", "Put a lot of an ingredient in the kitchen")
        .with_param("ingredient", param)
}

fn use_action(lot: Option<&Json>) -> NextAction {
    let param = match lot {
        Some(id) => ActionParam::new().value(id.clone()),
        None => ActionParam::new().required(true).description("A lot id from `pvsc kitchen`"),
    };
    NextAction::new("pvsc kitchen use <lot> [--servings=<n>]", "Take servings out of a lot").with_param("lot", param)
}

fn kitchen_command() -> Command {
    Command::new("kitchen", "List what is in the kitchen: every lot with servings left, by location and use-by date")
        .usage("pvsc kitchen [--location=<location>] [--date=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let location = req.flag("location").map(str::to_string);
            let date = req.flag("date").map(str::to_string);
            let rows = with_store(&req, |s| {
                let today = kitchen::date_or_today(s, date.as_deref())?;
                kitchen::list(s, &today, location.as_deref())
            })?;
            Ok(rows_output(rows)
                .next_action(NextAction::new("pvsc soon", "What to eat soon, oldest use-by first"))
                .next_action(add_action(None)))
        })
        .subcommand(
            Command::new("add", "Put a lot in the kitchen: from the profile's store (Kroger unless the tier is premium), kept at the ingredient's usual place unless --location says otherwise; use-by comes from its shelf life there")
                .usage("pvsc kitchen add <ingredient> [--qty=<units>] [--store=<store>] [--location=<location>] [--date=<YYYY-MM-DD>] [--db=<path>]")
                .handler(|req| async move {
                    let qty = req.flag_parse::<f64>("qty")?;
                    let ingredient = req.require_arg(0, "ingredient")?.to_string();
                    let (store, location, date) = (req.flag("store"), req.flag("location"), req.flag("date"));
                    let lot = with_store(&req, |s| {
                        kitchen::add(s, kitchen::NewLot { ingredient: &ingredient, store, qty, location, date })
                    })?;
                    let id = lot.get("lot").cloned();
                    Ok(CommandOutput::new(Json::Object(lot))
                        .next_action(NextAction::new("pvsc kitchen", "List the kitchen"))
                        .next_action(use_action(id.as_ref())))
                }),
        )
        .subcommand(
            Command::new("use", "Take servings out of a lot (one when --servings is absent)")
                .usage("pvsc kitchen use <lot> [--servings=<n>] [--db=<path>]")
                .handler(|req| async move {
                    let servings = req.flag_parse::<f64>("servings")?;
                    let id = req.require_arg(0, "lot")?.to_string();
                    let lot = with_store(&req, |s| kitchen::use_lot(s, &id, servings))?;
                    Ok(CommandOutput::new(Json::Object(lot))
                        .next_action(NextAction::new("pvsc soon", "What to eat soon")))
                }),
        )
}

fn soon_command() -> Command {
    Command::new("soon", "What to eat soon: lots whose use-by date is within --days (default 3) or past, oldest first")
        .usage("pvsc soon [--days=<n>] [--date=<YYYY-MM-DD>] [--db=<path>]")
        .handler(|req| async move {
            let days = req.flag_parse::<i64>("days")?.unwrap_or(kitchen::SOON_DAYS);
            let date = req.flag("date").map(str::to_string);
            let rows = with_store(&req, |s| {
                let today = kitchen::date_or_today(s, date.as_deref())?;
                kitchen::soon(s, &today, days)
            })?;
            let first = rows.first().and_then(|r| r.get("lot")).cloned();
            let mut out = rows_output(rows);
            if let Some(id) = first {
                out = out.next_action(use_action(Some(&id)));
            }
            Ok(out.next_action(NextAction::new("pvsc kitchen", "List the whole kitchen")))
        })
}

fn profile_output(profile: &profile::Profile, saved: bool) -> CommandOutput {
    CommandOutput::new(json!({
        "saved": saved,
        "answers": profile.to_json(),
        "weights": profile::weights_json(&profile.weights()),
    }))
}

fn profile_command() -> Command {
    Command::new(
        "profile",
        "Show the profile (the eight self-assessment answers, meals a day, store tier) and the trade-off weights the planner takes from it",
    )
    .usage("pvsc profile [--db=<path>]")
    .handler(|req| async move {
        let (profile, saved) = with_store(&req, profile::get)?;
        Ok(profile_output(&profile, saved).next_action(NextAction::new(
            "pvsc profile set [--household=<people>] [--diet=<diet>] [--budget=<usd-per-week>] [--tier=<tier>]",
            "Change some answers",
        )))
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
            let profile = with_store(&req, |s| profile::set(s, &answers))?;
            Ok(profile_output(&profile, true).next_action(NextAction::new("pvsc profile", "Show the profile")))
        }),
    )
}

fn suggest_command() -> Command {
    Command::new(
        "suggest",
        "The next meal from what is in stock: one lot per PCSV slot plus a seasoning and a vegetable prep, strong pairings, oldest use-by first, nothing disliked, sauces and carbs not repeated unless a lot is due within 2 days, within the profile's minutes (20 by default); one meal per protein, each with its path (the lot due first and the pairing links); fewer slots when stock is thin",
    )
    .usage("pvsc suggest [--limit=<n>] [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let limit = req.flag_parse::<i64>("limit")?.unwrap_or(3).clamp(1, 20);
        let date = req.flag("date").map(str::to_string);
        let result = with_store(&req, |s| {
            let today = kitchen::date_or_today(s, date.as_deref())?;
            suggest::suggest(s, &today, limit)
        })
        .map_err(|e| e.next_action(add_action(None)))?;
        let meal = &result["meals"][0];
        let lots: Vec<&str> = ["protein", "carb", "sauce", "vegetable", "seasoning"]
            .iter()
            .filter_map(|slot| meal[*slot]["lot"].as_str())
            .collect();
        let mut eat = NextAction::new("pvsc ate <lots...> [--prep=<prep>] [--time=<time>]", "Record that you ate the first meal")
            .with_param("lots", ActionParam::new().value(lots.join(" ")));
        if let Some(prep) = meal["vegetable"]["prep"].as_str() {
            eat = eat.with_param("prep", ActionParam::new().value(prep));
        }
        let eat = eat.with_param("time", ActionParam::new().enum_values(suggest::MEAL_TIMES.iter().copied()).default_value("dinner"));
        Ok(CommandOutput::new(result).next_action(eat).next_action(NextAction::new("pvsc soon", "What to eat soon")))
    })
}

fn ate_command() -> Command {
    Command::new(
        "ate",
        "Record a meal made from these lots: each gives the profile's servings, and the next suggestion rotates its sauce, carb and vegetable prep",
    )
    .usage("pvsc ate <lots...> [--prep=<prep>] [--time=<time>] [--date=<YYYY-MM-DD>] [--db=<path>]")
    .handler(|req| async move {
        let lots: Vec<String> = req.positionals().to_vec();
        let (prep, time, date) = (req.flag("prep"), req.flag("time"), req.flag("date").map(str::to_string));
        let meal = with_store(&req, |s| {
            let today = kitchen::date_or_today(s, date.as_deref())?;
            suggest::ate(s, &lots, &today, time, prep)
        })?;
        Ok(CommandOutput::new(Json::Object(meal))
            .next_action(NextAction::new("pvsc suggest", "Suggest the next meal"))
            .next_action(NextAction::new("pvsc kitchen", "See what is left")))
    })
}

fn pairings_command() -> Command {
    Command::new("pairings", "Ingredient pairings scored by the Epicure MCP").subcommand(
        Command::new(
            "refresh",
            "Score every cross-slot pair of catalogue ingredients with Epicure's pairing_score and save data/pairings.csv. Resumes: pairs already in the file are skipped; delete the file to score all again.",
        )
        .usage("pvsc pairings refresh [--catalog=<csv>] [--out=<csv>] [--delay-ms=<ms>]")
        .stream_handler(|req, out| async move {
            let catalog_path = req.flag("catalog").unwrap_or(catalog::DEFAULT_CATALOG).to_string();
            let out_path = req.flag("out").unwrap_or(pairings::DEFAULT_PAIRINGS).to_string();
            let delay = std::time::Duration::from_millis(req.flag_parse::<u64>("delay-ms")?.unwrap_or(500));
            let ingredients = catalog::parse(&read_file(&catalog_path)?).map_err(fail)?;
            let report = pairings::refresh(&ingredients, std::path::Path::new(&out_path), pairings::EPICURE_URL, delay, |done, todo| {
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
    AgentCli::new("pvsc", "Plan meals and groceries with PCSV (Protein, Carbohydrate, Sauce, Vegetable) on a Relate graph. Every command takes --db=<path> (else PVSC_DB, else data/pvsc.rl).")
        .version(env!("CARGO_PKG_VERSION"))
        .command(status_command())
        .command(catalog_command())
        .command(pairings_command())
        .command(kitchen_command())
        .command(soon_command())
        .command(profile_command())
        .command(suggest_command())
        .command(ate_command())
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
    async fn status_on_memory_store() {
        let result = ok(&["pvsc", "status", "--db=:memory:"]).await;
        assert_eq!(result["path"], ":memory:");
        assert!(result["constraints"].as_array().unwrap().len() >= 6);
    }

    #[tokio::test]
    async fn profile_set_answers_with_weights() {
        let result = ok(&["pvsc", "profile", "set", "--db=:memory:", "--tier=premium", "--meals=3", "--variety=high"]).await;
        assert_eq!(result["saved"], true);
        assert_eq!(result["answers"]["meals_per_day"], 3);
        assert_eq!(result["weights"]["store"], "Whole Foods");
        assert_eq!(result["weights"]["sauce_window"], 3);
        let run = cli().run(["pvsc", "profile", "set", "--db=:memory:", "--diet=keto"]).await;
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
    async fn suggest_on_an_empty_kitchen_points_to_kitchen_add() {
        let run = cli().run(["pvsc", "suggest", "--db=:memory:"]).await;
        assert_eq!(run.exit_code(), ExitCode::NOT_FOUND);
        let Envelope::Error(failure) = run.envelope() else { panic!("{}", run.to_json()) };
        assert_eq!(failure.error.code, ErrorCode::new("MEAL_NOT_FOUND"));
        assert!(failure.next_actions.iter().any(|a| a.command.starts_with("pvsc kitchen add")));
    }
}
