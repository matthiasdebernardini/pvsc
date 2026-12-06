<!-- echtpy:start -->
## echtpy: this project's memory

echtpy keeps every Claude Code session, prompt, tool call, commit, app error and app log record of this project, whole and linked, in `.echtpy/`.

- Run `echtpy ingest` before asking it anything: it rebuilds the memory from the raw history in seconds and is safe to re-run.
- `echtpy why <file:line | commit | error | log | "text">` walks from a line, a commit, an app error, a log record or a phrase back to the commit, the session and the prompts behind it. Add `--history` to a `file:line` for the line's earlier versions and the prompt behind each, and `--json` for the full ids.
- Before you change or remove an error, a check or a limit that is already in the code, ask why it is there: `echtpy why <file:line>`, or `echtpy why error` for an error the app logged. If the answer goes back to a task or to something a client said, tell the user that before you change it.
- Meetings and tasks: `echtpy meetings add FILE` keeps a meeting transcript (Superwhisper's JSON), `echtpy meetings show ID` prints its turns with their segment ids, and `echtpy tasks add --from SEGMENT_ID "title"` makes a task from one turn. Name the task id (like `task_1a2b3c4d`) in a prompt or in the commit message, and `why` walks on from the code to the task and the sentence that asked for it. `echtpy why task_1a2b3c4d` goes the other way, from the task to its prompts and commits, and `echtpy tasks` lists every task.
- Tables are Parquet files in `.echtpy/tables/`. Query them from the project root with `duckdb -init .echtpy/views.sql`.
- Links are one Relate file, `.echtpy/links.rl`. Query it read-only: `relate query --database .echtpy/links.rl --read-only "MATCH (c:Commit) RETURN count(c)"`.
- Put `import echtpy_hook` at the app's entry point so every uncaught error, in any thread, is logged to `.echtpy-log/errors.jsonl`; where the app catches an error itself, and in the function a multiprocessing child runs, call `echtpy_hook.record(*sys.exc_info())` in that handler. Then `echtpy why error` explains the latest one and lists what the app logged before it.
- The hook also keeps every record the app's `logging` handlers emit, in `.echtpy-log/logs.jsonl` (`print` output is not kept, so use `logging` for diagnostics and leave what the app prints for its user as it is). `echtpy why log` or `echtpy why log_<id>` walks from a record to the prompt behind the line that logged it.
- `echtpy_hook.py` must stay at the project root, so the import works only with the root on `sys.path`: start the app from the root as `python -m package.module` or as a script at the root. For an entry script in a subdirectory, run it with `PYTHONPATH=.` from the root.
- Change files with the Edit and Write tools, not with shell redirection (`cat > file`, `sed -i`): echtpy can then name the exact edit and the prompt behind a line. A shell command does not say which files it writes.
- Never edit `.echtpy/` by hand: it is rebuilt from the transcripts, the git history and the app's error and log files.
<!-- echtpy:end -->
