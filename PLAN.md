# PVSC plan

Task ids are echtpy tasks (`echtpy tasks` lists them with the sentence each came from). Every commit names the task it serves.

## What the app does

`pvsc` is a CLI (Command Line Interface) that keeps a kitchen in a Relate graph and plans eating and shopping with Ethan Chlebowski's PCSV (Protein, Carbohydrate, Sauce, Vegetable) framework.

- **Kitchen.** What is in the freezer, the fridge, the pantry and the ferments, each lot with its buy date and use-by date. It answers "what should I eat soon?" so the lettuce is not forgotten. (task_42d319c6, task_2fec96fc, task_816bbef9)
- **Next meal.** From what is in stock, a meal that fills the five slots (protein, seasoning, carb, sauce, vegetable and how it is prepared), takes 20 minutes or less, uses the oldest stock first, does not repeat the last sauces, and avoids what I dislike. As stock runs out the suggestions get simpler. (task_df23955b, task_66349fde, task_7a66c7fb, task_3130aaa7, task_d5f38de5, task_84879ba5)
- **Two trips a week.** Trip 1 is the PCSV trip: a short list of a couple of proteins, carbs and sauces and a few vegetables, at the low-cost store, picking what is on sale, built around what is left over. Trip 2 is the weekend trip: it asks what is on this weekend, what must be used up, and what one meal to look forward to (a fancy one, like ramen from scratch, fits here), and it buys overlap ingredients that carry to the next trip, never one recipe alone. Each list is the smallest that covers the planned meals. (task_b1717bef, task_faf4d2a7, task_0038e4ad, task_5c4ef0b7, task_4cd0b658, task_7db395b5, task_6f72c4b4, task_cab2ef35, task_2da7ada2)
- **Profile.** The eight self-assessment questions from the video set the trade-offs: budget, time, variety, waste, store tier, meals a day. (task_f0e79b73, task_12ec7dde)
- **Stores.** Kroger is the low-cost default; Whole Foods is the premium tier. Every list shows what the premium version would cost. (task_c055f58d, task_d826fe0b)
- **Spending log.** Every purchase, every meal cooked, every meal eaten out, with its cost, from today. (task_c445fc77)
- **Learning.** I rate meals and mark ingredients I dislike or am bored of; suggestions weigh those. (task_fbfa6651)
- **Simulation.** Start from an empty kitchen ("airdropped"), run the clock forward day by day at 1 to 3 meals a day, and vary the weeks: eating out every day, cooking at home, economical, premium brands. The split of home meals follows the video: about 80% low effort, about one eat-out, the rest higher effort, unless the week's mode says otherwise. (task_70cc9e44, task_73370291, task_81812200, task_354eaeca)
- **For agents.** The CLI is built on agcli 0.19: every command answers one JSON envelope with `next_actions`, errors carry a code and a fix, and `pvsc` with no arguments describes every command, so an agent can call it as a tool. The CLI is a thin layer over a library crate, so the same logic can later sit behind an MCP (Model Context Protocol) server. (task_6f992d1f, task_fa59349d)

## The graph in Relate

Nodes:

| Label | Holds |
|---|---|
| `Ingredient` | name, PCSV slot (protein, carb, sauce, vegetable, seasoning), shelf life by location |
| `Product` | a store's item for an ingredient: brand, tier, price, unit, on sale |
| `Store` | Kroger, Whole Foods; tier |
| `Location` | Freezer, Fridge, Pantry, Ferments |
| `Lot` | one purchase of one product in the kitchen: quantity left, bought on, use by |
| `Trip` | date, kind (pcsv or weekend), total |
| `Meal` | date, time of day, effort (low, high, out), minutes, cost |
| `Week` | start date, mode (economical, home, out, premium) |
| `Person` | the profile: answers to the eight questions |

Links:

- `(Product)-[:OF]->(Ingredient)`, `(Store)-[:SELLS]->(Product)`
- `(Trip)-[:AT]->(Store)`, `(Trip)-[:BOUGHT {qty, price}]->(Lot)`, `(Lot)-[:IS]->(Product)`, `(Lot)-[:IN]->(Location)`
- `(Meal)-[:USED {qty, slot, prep}]->(Lot)`, `(Meal)-[:LEFT]->(Lot)` for leftovers
- `(Trip)-[:NEXT]->(Trip)`, `(Week)-[:HAS]->(Trip|Meal)`
- `(Ingredient)-[:PAIRS_WITH {source}]->(Ingredient)`
- `(Person)-[:RATED {score}]->(Meal)`, `(Person)-[:DISLIKES]->(Ingredient)`

The question a table would not answer easily: **follow the grocery loop.** "For each thing bought on trip N, which meals did it feed, which leftovers did those meals make, and which meals after the next trip ate those leftovers, and what was bought and never eaten?" That is a path of unknown length, `(Trip)-[:BOUGHT]->(Lot)<-[:USED]-(Meal)-[:LEFT]->(Lot)<-[:USED]-(Meal)...`, which is one variable-length Cypher match and a chain of self-joins in SQL. The second graph question is the core of `suggest`: a four-node pattern, one in-stock lot per slot, each pair linked by `PAIRS_WITH`, none disliked, the sauce not used in the last few meals, ordered by the earliest use-by date.

## Store mode

A single-file `.rl` bundle, `data/pvsc.rl`, committed to the repo.

- Judges open it with one command, `relate query --database data/pvsc.rl --read-only "..."`, with nothing to build.
- It has the same transactional semantics as the directory form, but it is one file: git sees one change, not a churn of write-ahead-log and snapshot files.
- `:memory:` vanishes on exit, so it cannot be the store judges inspect. The tests use it.
- The demo checkpoints the bundle before it exits, so the committed file is whole. A bundle cannot be read beside a writer, so the CLI opens it for one command at a time.
- A few simulated weeks of one kitchen is far under the 500 MB (megabyte) limit.

## Demo path with no model key

`cargo run --release -- demo` needs no key and no network (judges need only a Rust toolchain):

1. Loads the committed catalogue (`data/catalog.csv`: ingredients, Kroger and Whole Foods products and prices) and the committed pairings (`data/pairings.csv`: Epicure `pairing_score` for each pair of catalogue ingredients, captured once).
2. Starts an empty kitchen and a profile, then simulates four weeks, one per mode, with a fixed random seed so every run gives the same store.
3. Answers, as JSON, each week: both trips with their lists and totals, the premium price beside each, every meal in PCSV slots, what was eaten out, what spoiled.
4. Runs the two graph questions above and returns their answers, with the Cypher beside them.
5. Writes `data/pvsc.rl`.

Then the everyday commands: `pvsc kitchen`, `pvsc soon`, `pvsc suggest`, `pvsc shop pcsv|weekend`, `pvsc ate`, `pvsc rate`, `pvsc log`. Output is JSON; the README shows `jq` one-liners for reading it.

Kroger prices: `pvsc prices refresh` reads Kroger's Products API (client id and secret from `KROGER_CLIENT_ID` and `KROGER_CLIENT_SECRET`, host from `KROGER_API_HOST`) and updates the catalogue's Kroger prices. Our app is on Kroger's Certification (test) host, `api-ce.kroger.com`, where few products carry a price, so the catalogue marks each price with its source and date and keeps the estimate where Kroger gives none. The demo uses the committed catalogue, so judges need no Kroger key. Whole Foods publishes no API (only third-party scrapers), so its prices are hand-made estimates, labelled as such.

The Epicure MCP (https://github.com/KAIKAKU-AI/epicure-mcp, MIT, public, no key) scores ingredient pairs. `pvsc pairings refresh` calls its `pairing_score` over HTTP for every pair of catalogue ingredients and rewrites `data/pairings.csv`; the demo reads the saved file. An agent can also call Epicure directly for pairings beyond the catalogue.

## Where my brief and the video disagree (my brief wins)

1. **Stores.** The video uses H-E-B and Central Market. The brief says Kroger or Whole Foods. The app uses Kroger as the low-cost store and Whole Foods as the premium one.
2. **Meals a day.** The video counts 14 a week, lunch and dinner, no breakfast. The brief says 1 to 3 a day. The profile sets it; the 80% split applies to whatever home meals there are.
3. **Spending.** The video steers to the low-cost store and about one meal out a week. The brief wants weeks that eat out every day and weeks on premium brands. The video's split is the default; a week's mode overrides it.
4. **Effort.** The video's everyday meals take 20 minutes or less. The brief wants room for ramen with its own broth and noodles. That goes in the weekend's higher-effort slot, so both hold.

## Decisions (2026-12-06)

1. **Language: Rust**, as the brief says, built with mbx, on the `relate` 1.5.0 crate and `agcli` 0.19. The echtpy hook is Python, so it cannot catch this app's errors; the app does not log to `.echtpy-log/`.
2. **"AG CLI, version 19"** is `agcli` 0.19.
3. **Epicure**: pairings captured once into `data/pairings.csv`, refreshable.
4. **Kroger**: Certification credentials only (record in `CLAUDE.local.md`, git-ignored). Live prices wait for a Production app.

## Order of work

One task per commit, its task id in the message, `echtpy ingest` after each commit. Each step leaves a `cargo test` check that runs on a `:memory:` store.

| # | Step | Tasks |
|---|---|---|
| 1 | Crate skeleton: `pvsc` library, agcli CLI over it, open/close a Relate store, schema and constraints | task_fa59349d, task_6f992d1f |
| 2 | Catalogue: ingredients with PCSV slots and shelf life, Kroger and Whole Foods products; `pvsc pairings refresh` and the saved Epicure pairings | task_c055f58d, task_d826fe0b, task_83deba87 |
| 3 | Kitchen: add and use lots, locations, use-by; `kitchen` and `soon` | task_42d319c6, task_2fec96fc, task_816bbef9 |
| 4 | Profile from the eight questions; trade-off weights | task_f0e79b73, task_12ec7dde |
| 5 | `suggest`: the PCSV pattern query, sauce and carb rotation, oldest first, simpler as stock runs out | task_df23955b, task_66349fde, task_7a66c7fb, task_3130aaa7, task_d5f38de5, task_84879ba5 |
| 6 | Spending log: trips, meals, eat-outs | task_c445fc77 |
| 7 | Trip 1, the PCSV list: short, minimal, on sale, built on leftovers | task_b1717bef, task_0038e4ad, task_5c4ef0b7, task_faf4d2a7, task_cab2ef35 |
| 8 | Trip 2, the weekend list: three questions, one fun meal (ramen), overlap ingredients | task_4cd0b658, task_7db395b5, task_2da7ada2, task_6f72c4b4 |
| 9 | Ratings and dislikes feed `suggest` and the lists | task_fbfa6651 |
| 10 | Simulator: empty kitchen, clock, 1 to 3 meals a day, week modes, 80% split | task_70cc9e44, task_73370291, task_81812200, task_354eaeca |
| 11 | `pvsc demo`, the committed `data/pvsc.rl`, the grocery-loop query, README (store mode and why, what AI wrote, third-party tools) | all of the above |
| 12 | `pvsc prices refresh` from the Kroger API (Certification host for now) | task_c055f58d |
| 13 | Reviews: GPT Astra (Codex) and Gemini 4 Neon (agy, plan mode) on the plan and the build; one Claude review of the final diff | task_1634fb3e |

Not code, and for you to approve when it comes: the public GitHub repo with the topic `relate`, and the video of up to two minutes. Deadline: Friday 2026-12-11, 18:00 Pacific.
