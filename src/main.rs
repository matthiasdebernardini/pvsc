//! The `pvsc` command line: parses arguments with agcli and calls the library.
//! Every command answers one JSON envelope with `next_actions`.

use agcli::{AgentCli, Command, CommandError, CommandOutput, CommandRequest, ErrorCode, ExitCode, NextAction};
use pvsc::store::DEFAULT_DB;
use pvsc::Store;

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

fn cli() -> AgentCli {
    AgentCli::new("pvsc", "Plan meals and groceries with PCSV (Protein, Carbohydrate, Sauce, Vegetable) on a Relate graph. Every command takes --db=<path> (else PVSC_DB, else data/pvsc.rl).")
        .version(env!("CARGO_PKG_VERSION"))
        .command(status_command())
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
}
