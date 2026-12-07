# PVSC

PVSC (Protein, Veggie, Sauce, Carbs) plans a week of meals and the grocery shopping for it, and keeps the kitchen in a [Relate](https://github.com/relatedb/relate) graph. It is an entry for the Relate by Neo4j Hackathon.

The idea comes from Ethan Chlebowski's video ["Why Grocery Shopping is bleeding you dry."](https://www.youtube.com/watch?v=bb1GohjaYPk), where the framework is called PCSV (Protein, Carbohydrate, Sauce, Vegetable). Build each meal from the four slots, use what is in stock first, shop twice a week (a short PCSV trip and a weekend trip), and waste less. This project is not affiliated with the video or its author.

## What it does

`pvsc` is a CLI (Command Line Interface) that answers JSON. It keeps:

- **The kitchen.** Every lot in the freezer, fridge, pantry and ferments, with its use-by date and servings left. A leftover is a lot of its own, `MADE_FROM` the lots it came from, so its dollars and its ingredients can be traced back. Food thrown away is recorded as binned. Every answer lists what expires in the next two days.
- **The next meal.** `pvsc suggest` fills the PCSV slots from stock: oldest first, 20 minutes or less, not the last sauces again unless one is about to spoil, nothing disliked, leaning to what was rated well. Each suggestion says why: the lot due first and the strong pairing links between its ingredients.
- **The lists.** `pvsc shop pcsv` (trip 1) and `pvsc shop weekend` (trip 2) cover the planned meals up to the next trip: stock first, then the fewest lines, then the lowest cost, in whole packs, with the premium store's total beside it. Food that would spoil at home before its meal goes in the freezer, or is left for a trip nearer the meal when it does not freeze. The weekend trip also plans one meal to look forward to (ramen from scratch is one), and marks a line `overlap` only when it feeds that meal and a later one.
- **Plans and dishes.** A small set of dishes (`data/dishes.csv`) and planned meals on dates. Cancelling a planned meal shows what drops off the list.
- **Learning.** Ratings, dislikes and "bored of" move the suggestions, a little at a time.
- **A simulator.** It starts from an empty kitchen and runs the clock day by day: plan, shop, cook, keep leftovers, bin what spoiled, rate.

Run `cargo run --release --` with no command to see every command and its flags.

## Run the demo

You need a Rust toolchain (`cargo`). No model key and no network: the catalogue, pairings and dishes are built into the binary.

```bash
cargo run --release -- demo --out=docs/demo-output.json
```

From the repository root it:

1. deletes and rebuilds `data/pvsc.rl`,
2. loads the catalogue (`data/catalog.csv`), the saved pairing scores (`data/pairings.csv`) and the dishes,
3. simulates four weeks from Monday 2026-12-07 with seed 42 and two trips a week, one week in each mode (economical, home, every meal out, premium),
4. simulates the same weeks with one trip a week, in memory, and compares the binned dollars,
5. plans the next week, then asks the five graph questions below on Monday 2027-01-04 and answers each with its Cypher beside it.

It takes about a second. The same run gives the same answer and the same graph every time; the `.rl` file itself differs by a few hundred bytes of Relate's own bookkeeping between runs, but every node, link and property is the same.

`docs/demo-output.json` is the answer of the committed run. A few ways into it with `jq`:

```bash
jq '.comparison.binned' docs/demo-output.json                   # binned dollars, one trip a week vs two
jq '.two_trips.weeks[] | {week, mode, groceries, eat_out, binned}' docs/demo-output.json
jq '.questions[] | {question, file, rows: (.rows | length)}' docs/demo-output.json
jq '.questions[2].rows[] | {trip, paid, eaten, binned, in_stock}' docs/demo-output.json
```

Then try the everyday commands on the demo store, for example:

```bash
cargo run --release -- kitchen --date=2027-01-04
cargo run --release -- suggest --date=2027-01-04
cargo run --release -- shop pcsv --date=2027-01-05
cargo run --release -- log
```

A command that only reads (`kitchen`, `soon`, `suggest`, `shop pcsv` without `--buy`, `plan`, `dishes`, `catalog`, `trip`, `log`, `likes`, `profile`, `status`) opens the store read-only and leaves it byte for byte as it was. The others write to `data/pvsc.rl` (`--buy`, `ate`, `plan add`, ...) in one transaction, so a command that fails changes nothing; `git checkout data/pvsc.rl` puts the committed store back. `--db=<path>` or `PVSC_DB` points them at another store (the demo takes only `--db`), and every next action an answer suggests carries that store and the command's `--date`.

## The Relate store

**Mode: one single-file `.rl` bundle, `data/pvsc.rl`, committed to the repository** (about 0.5 MB).

- Judges open it with one command and nothing to build: `relate query --database data/pvsc.rl --read-only "..."`.
- It has the same transactions as Relate's directory form, but it is one file, so git sees one change instead of a churn of write-ahead-log and snapshot files.
- `:memory:` disappears on exit, so it cannot be the store judges inspect. The tests use it.
- The CLI opens the bundle for one command at a time and checkpoints it on close, so the committed file is whole.

To install the Relate CLI: `curl -sSfL https://relatedb.ai/install.sh | bash` (this project uses Relate 1.5.0).

### The graph

- `Ingredient` (PCSV slot, shelf life, minutes, preps), `Product` and `Store` (Kroger, Whole Foods), `Location`.
- `Lot`: bought (`(Trip)-[:BOUGHT]->(Lot)-[:IS]->(Product)-[:OF]->(Ingredient)`) or a leftover (`(Meal)-[:LEFT]->(Lot)-[:MADE_FROM {servings}]->(Lot)`, `-[:PROVIDES]->(Ingredient)`).
- `Meal` (planned, eaten, out, cancelled): `-[:USED {servings, slot, prep}]->(Lot)`, `-[:OF_DISH]->(Dish)`.
- `Dish` `-[:NEEDS {slot, servings}]->` an `Ingredient`, or a `Slot` for "any protein".
- `Trip` `-[:NEXT]->` the next trip; `Week` `-[:HAS]->` its trips and meals.
- `(Ingredient)-[:PAIRS_WITH {score}]->(Ingredient)`: only strong pairs (each ingredient's 3 best against every other slot), so a link means something.
- `Person` `-[:RATED]->` meals, `-[:DISLIKES]->` and `-[:BORED_OF {until}]->` ingredients.

### The graph questions

Each is one file in `queries/`, with its parameters at the top. The demo runs the same text (the binary includes the files), and you can run it yourself, read-only:

```bash
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' < queries/1-grocery-loop.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' --param days=2 --param 'store="Kroger"' < queries/2-use-it-up.cypher
relate query --database data/pvsc.rl --read-only < queries/3-follow-the-dollar.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-122"' < queries/4-cancel-a-meal.cypher
relate query --database data/pvsc.rl --read-only --param 'lots=["lot-60","lot-49","lot-50","lot-58","lot-43"]' < queries/5-why-this-suggestion.cypher
```

Add `--mode table` for a table, `--max-rows 0` for every row. A string parameter needs its JSON quotes, as above.

What each one is, honestly:

1. **Follow the grocery loop** (`1-grocery-loop.cypher`): a real traversal. For every bought lot it walks a chain of leftovers of any length (`(l)<-[:MADE_FROM*0..]-(:Lot)<-[:USED]-(m:Meal)`) to the meals it fed, checks each meal against the trip's `NEXT` trip, and says what was never eaten or was binned, including binned leftovers made from it. In SQL this needs a recursive query.
2. **Use it up** (`2-use-it-up.cypher`): a fixed-length pattern match. For each lot due within two days: the stock that goes with it through strong pairing links, the slots still missing, and the one purchase that best fills the first missing slot. A few joins in SQL; the graph keeps it short.
3. **Follow the dollar** (`3-follow-the-dollar.cypher`): a real traversal, then sums. Each trip's dollars go down every leftover chain, multiplied by the share each `MADE_FROM` took, to what was eaten, binned or is still in stock. For every trip, eaten + binned + in stock = paid (a test checks it).
4. **Cancel a meal** (`4-cancel-a-meal.cypher`): a fixed-length pattern match: the stock a planned meal holds for each need of its dish, and which lots no other planned meal names. The list before and after is not Cypher: the demo cancels the meal inside a Relate transaction, builds the trip's list twice with the app's list search (`src/shop.rs`), and rolls the transaction back, so the committed store still has the meal planned.
5. **Why this suggestion** (`5-why-this-suggestion.cypher`): a graph search. From the suggestion's lot due first, the shortest walk over strong pairing links to each other ingredient, staying inside the meal, and what each leftover was made from. The suggestion itself comes from `pvsc suggest`, whose queries are built in `src/suggest.rs` for each set of slots.

Plain aggregates, not graph questions: waste and spending per week (`pvsc log`), liking per ingredient (`pvsc likes`), and the one-trip versus two-trip comparison.

## What is simulated or estimated

- **Prices are estimates.** Every Kroger and Whole Foods price in `data/catalog.csv` was written by AI as a plausible price and is marked `estimate` with its date. Whole Foods publishes no price API. The app is registered with Kroger's API on its Certification (test) host only, where few products carry a price; live Kroger prices are not wired in yet.
- **Pairing scores are real but saved.** They come from the Epicure MCP's `pairing_score`, captured once into `data/pairings.csv`; `pvsc pairings refresh` fetches them again.
- **The weeks are simulated, and the simulation is circular.** The simulated person eats what the planner offers, keeps leftovers by fixed rules, eats out at made-up prices (breakfast $9, lunch $15, dinner $24, give or take 30%), and rates meals from a hidden taste the seed draws. So whatever the simulation finds follows from the planner's own rules. In the committed run, two trips a week binned $22.34 over four weeks and one trip binned $25.77, $3.43 more. The lists never buy food that would spoil before its meal: they freeze it when it keeps frozen, and otherwise leave the need unmet. What makes the gap is the rest of each pack. With one trip, the pesto, tofu and bok choy for the last week's dishes were bought four to six days before those meals, and what the dish did not use spoiled before the next trip ($7.35; two trips binned none of them). The largest item, an $8.64 pork broth made before the week of eating out, is binned in both runs. One trip also had 5 planned dishes fall back to `suggest` (two trips: none), because meals earlier in the week that take any vegetable or sauce ate first what the list had bought for a later dish. That supports the video's two-trip advice under these rules, by a small margin; it is not a measurement of a real kitchen.

## What AI wrote

AI (Claude, through Claude Code) wrote the code, the Cypher in `queries/`, the prices in `data/catalog.csv`, the dishes in `data/dishes.csv`, this README, and the plan in `PLAN.md`, from the author's spoken brief. Other AI models reviewed sample queries during planning. The author directed and reviewed the work.

## Third-party tools

- [Relate](https://github.com/relatedb/relate) 1.5.0, the embedded graph database: the `relate` crate and the `relate` CLI (Apache-2.0).
- [agcli](https://crates.io/crates/agcli) 0.19, the JSON command-line framework (MIT), by the author.
- [Epicure MCP](https://github.com/KAIKAKU-AI/epicure-mcp) (MIT), for ingredient pairing scores, saved in `data/pairings.csv`.
- The Kroger Products API, Certification host (`api-ce.kroger.com`), registered for prices; the demo does not call it.
- Rust crates: `serde_json`, `csv`, `tokio`, `ureq`.

## Develop

```bash
cargo test     # every test runs on an in-memory store
cargo clippy --all-targets -- -D warnings
```

Nashville Automation · Matthias Debernardini
