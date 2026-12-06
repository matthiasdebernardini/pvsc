# PVSC

PVSC (Protein, Veggie, Sauce, Carbs) is a way to plan a week of meals and the grocery shopping for it. It comes from Ethan Chlebowski's video "Why Grocery Shopping is bleeding you dry.", where the framework is called PCSV (Protein, Carbohydrate, Sauce, Vegetable): https://www.youtube.com/watch?v=bb1GohjaYPk

This repo is an entry for the Relate by Neo4j Hackathon (relate.devpost.com). Deadline: Friday 2026-12-11, 18:00 Pacific.

## Sources

`sources/` holds the author's spoken brief and, in `sources/video/`, a breakdown of the video, its full transcript and 26 screenshots. Git ignores all of it. The transcript and the screenshots are someone else's work: never commit them, and never copy a screenshot or more than a short quote into a committed file.

## What the contest requires

- A public GitHub repository with the topic `relate`.
- A persistent Relate store that judges can open and inspect, under 500 MB.
- Working code, and a README that says which Relate store mode is used and why.
- A video of up to 2 minutes, or a link to a working demo.
- Judges bring their own model keys, so the main path must run without one.
- The README says what AI wrote and which third-party tools are used.

Scoring, out of 100: Relate and connected context 30, functionality and completeness 25, usefulness 20, documentation and reproducibility 15, creativity 10.

## Tools

- Rust, built with mbx: `mbx build`, `mbx test`, `mbx clippy --all-targets -- -D warnings` (mbx takes the Cargo subcommand directly; `mbx cargo build` fails). Decided 2026-12-06: the spoken brief asks for Rust.
- agcli 0.19 (the author's crate) for the CLI: every command answers one JSON envelope, with no human mode.
- Relate 1.5.0: the `relate` crate and the `relate` command line must be the same version. The command line is installed.
- Relate is new. Read the `relate` skill in `.claude/skills/relate/` before writing a query. It comes from `relate skill install` and is not committed.

@AGENTS.md
