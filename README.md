# PVSC

PVSC (Protein, Veggie, Sauce, Carbs) plans a week of meals and the grocery shopping for it, and keeps the kitchen in a [Relate](https://github.com/relatedb/relate) graph. It is an entry for the Relate by Neo4j Hackathon.

The idea comes from Ethan Chlebowski's video ["Why Grocery Shopping is bleeding you dry."](https://www.youtube.com/watch?v=bb1GohjaYPk), where the framework is called PCSV (Protein, Carbohydrate, Sauce, Vegetable). Build each meal from the four slots, use what is in stock first, shop twice a week (a short PCSV trip and a weekend trip), and waste less. This project is not affiliated with the video or its author.

## What it does

`pvsc` is a CLI (Command Line Interface) that answers JSON. It keeps:

- **The kitchen.** Every lot in the freezer, fridge, pantry and ferments, with its use-by date and servings left. A leftover is a lot of its own, `MADE_FROM` the lots it came from, so its dollars and its ingredients can be traced back. A jar or can opened by a meal moves from the pantry to the fridge with its fridge days (`opened`); `kitchen move` thaws a frozen lot or freezes one about to spoil, and its use-by follows the new place. Food thrown away is a `Binning` event on the lot, with its date, servings and dollars. Every command that opens the store answers `expiring`: the lots due within two days of that command's date, or past and not binned.
- **The next meal.** `pvsc suggest` fills the PCSV slots from stock: what is due first leads, within the profile's minutes (20 by default), not the last sauces or carbs again unless a lot is due within two days, nothing disliked or bored-of, leaning to what was rated well, and less for a meal that costs more (the profile's cost weight). Each suggestion says why: the lot due first and the strong pairing links between its ingredients.
- **The lists.** `pvsc shop pcsv` (trip 1) and `pvsc shop weekend` (trip 2) cover the planned meals up to the next trip. Stock comes first, shared out by a maximum flow over every planned meal (named needs first, due first). The rest is bought in whole packs: the fewest lines, then the lowest cost, then the fewest packs; liking, on-sale and pairing links only break ties between equal lines. Each line says where it is kept (`keep_in`): food that would spoil at home before its meal goes in the freezer, with the day to thaw it (`thaw_on`), and a need nothing keeps for, or one the diet or a dislike rules out, is listed as `unmet`. Each list shows the premium store's total beside it and the week's budget (spent before, this list, left, and a warning past it). The weekend trip also plans one meal to look forward to (ramen from scratch is one), marks a line `overlap` only when it feeds that meal and a later one, and names the rest of that meal's lines `fun_only`.
- **Plans and dishes.** A small set of dishes (`data/dishes.csv`) and planned meals on dates. `plan week` fills a week stock first: each free meal time, in date order, takes the dish that scores best on the stock it would use that day (each serving weighted by how soon its lot is due), plus the needs it shares with the week's other dishes and its strong pairing links to lots due soon, and says why. Each planned dish holds the lots it will use (`PLANS_TO_USE`), one allocation over every planned meal, rewritten after every command that changes stock or plans. `plan cancel --show-list` shows the trip's list before and after, what dropped off or came on, the dollars saved, and the lots no planned meal takes any more (`freed`).
- **Swaps.** `pvsc swap <meal> <ingredient>` ranks the lots in stock that could take the place of one need of a planned meal, by their strong pairing links to the rest of the dish (graph question 6 below); `--use=<lot>` swaps one in, keeps the swap in the graph (`SWAP`) so every later allocation honours it, and shows what it does to the trip's list.
- **Learning.** Ratings, dislikes and "bored of" move the suggestions, a little at a time.
- **A simulator.** It starts from an empty kitchen and runs the clock day by day: plan, shop, cook, keep leftovers, bin what spoiled, rate.

Run `cargo run --release --` with no command to see every command and its flags.

## Run the demo

You need a Rust toolchain (`cargo`). The first `cargo build` downloads the crates; once built, the demo and `simulate` need no model key and no network: the catalogue, pairings and dishes are built into the binary.

```bash
cargo run --release -- demo --out=docs/demo-output.json
```

From the repository root it:

1. deletes and rebuilds `data/pvsc.rl`, or the `.rl` file `--db` names (it never reads `PVSC_DB`, so a kitchen kept there is safe, and it refuses an `--out` that is the store),
2. loads the catalogue (`data/catalog.csv`), the saved pairing scores (`data/pairings.csv`) and the dishes,
3. simulates four weeks from Monday 2026-12-07 with seed 42 and two trips a week, one week in each mode (economical, home, every meal out, premium),
4. simulates the same weeks with one trip a week, in memory, and compares the binned dollars; then does both again, in memory, for seeds 1, 7, 13 and 99,
5. plans the next week, then asks the six graph questions below on Monday 2027-01-04 and answers each with its Cypher beside it.

It takes about 5 seconds (4.8 to 5.1 s for a release build on an Apple-silicon Mac). The same run gives the same answer and the same graph every time: two runs wrote byte-identical `docs/demo-output.json` and the same nodes, links and properties, while the two `.rl` files differed in 186 bytes of Relate's own bookkeeping.

`docs/demo-output.json` is the answer of the committed run. A few ways into it with `jq`:

```bash
jq '.comparison.seeds[] | {seed, binned}' docs/demo-output.json   # binned dollars, one trip a week vs two, per seed
jq '.comparison.working' docs/demo-output.json                     # seed 42: per week, first trip, binned items, fallbacks
jq '.two_trips.weeks[] | {week, mode, groceries, eat_out, binned}' docs/demo-output.json
jq '.questions[] | {question, file, rows: (.rows | length)}' docs/demo-output.json
jq '.questions[2].rows[] | {trip, paid, eaten, binned, in_stock, adds_up}' docs/demo-output.json
```

Then try the everyday commands on the demo store, for example:

```bash
cargo run --release -- kitchen --date=2027-01-04
cargo run --release -- suggest --date=2027-01-04
cargo run --release -- shop pcsv --date=2027-01-05
cargo run --release -- log
```

A command that only reads (`kitchen`, `soon`, `suggest`, `shop pcsv` without `--buy`, `plan` with no subcommand, `dishes`, `catalog`, `trip`, `log`, `likes`, `profile`, `status`) opens the store read-only and leaves it byte for byte as it was: the MD5 (Message Digest 5, a file fingerprint) of `data/pvsc.rl` was the same before and after the four commands above and the five queries below. The others (`--buy`, `ate`, `plan add`, `kitchen move`, `bin`, ...) write to `data/pvsc.rl` in one transaction, so a command that fails changes nothing; `git checkout data/pvsc.rl` puts the committed store back. `--db=<path>` or `PVSC_DB` points them at another store (the demo takes only `--db`), and every next action an answer suggests carries that store and the command's `--date`.

## The Relate store

**Mode: one single-file `.rl` bundle, `data/pvsc.rl`, committed to the repository** (876,544 bytes, under 1 MB (megabyte) against the 500 MB limit).

- Judges open it with one command and nothing to build: `relate query --database data/pvsc.rl --read-only "..."`.
- It has the same transactions as Relate's directory form, but it is one file, so git sees one change instead of a churn of write-ahead-log and snapshot files.
- `:memory:` disappears on exit, so it cannot be the store judges inspect. The tests use it, or a temporary `.rl` file.
- The CLI opens the bundle for one command at a time: read-only for a command that reads, or for one transaction for a command that writes, so the committed file is whole.

To install the Relate CLI: `curl -sSfL https://relatedb.ai/install.sh | bash` (this project uses Relate 1.5.0).

### The graph

- `Ingredient` (PCSV slot, shelf life, minutes, preps), `Product` and `Store` (Kroger, Whole Foods), `Location`.
- `Lot`: bought (`(Trip)-[:BOUGHT]->(Lot)-[:IS]->(Product)-[:OF]->(Ingredient)`) or a leftover (`(Meal)-[:LEFT]->(Lot)-[:MADE_FROM {servings}]->(Lot)`, `-[:PROVIDES]->(Ingredient)`); `-[:IN]->(Location)`. A lot has its use-by, servings left, binned servings and, once a meal opens it, the date it was `opened`. `kitchen move` points `IN` at another location and sets a new use-by.
- `Binning` `-[:BINNED]->(Lot)`: one event each time food is thrown away, with its date, servings and dollars.
- `Meal` (planned, eaten, out, cancelled): `-[:USED {servings, slot, prep}]->(Lot)`, `-[:OF_DISH]->(Dish)`; a planned dish `-[:PLANS_TO_USE {need, slot, servings}]->(Lot)` for the stock reserved for it, and `-[:SWAP {need, slot}]->(Lot)` for a lot `pvsc swap --use` put in a need's place (the allocation gives the need that lot while it can serve the meal).
- `Dish` `-[:NEEDS {slot, servings}]->` an `Ingredient`, or a `Slot` for "any protein".
- `Trip` `-[:NEXT]->` the next trip; `Week` `-[:HAS]->` its trips and meals.
- `(Ingredient)-[:PAIRS_WITH {score}]->(Ingredient)`: only strong pairs (each ingredient's 3 best against every other slot), so a link means something.
- `Person` `-[:RATED]->` meals, `-[:DISLIKES]->` and `-[:BORED_OF {until}]->` ingredients.

### The graph questions

Each is one file in `queries/`, with its parameters at the top. The demo runs the same text (the binary includes the files), and you can run it yourself, read-only:

```bash
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' < queries/1-grocery-loop.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' --param days=2 --param 'store="Kroger"' --param servings=1.0 --param 'excluded=[]' --param max=20 < queries/2-use-it-up.cypher
relate query --database data/pvsc.rl --read-only < queries/3-follow-the-dollar.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-115"' < queries/4-cancel-a-meal.cypher
relate query --database data/pvsc.rl --read-only --param 'lots=["lot-49","lot-41","lot-47","lot-52","lot-23"]' < queries/5-why-this-suggestion.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-113"' --param 'ingredient="coconut milk"' --param servings=1.0 --param 'excluded=[]' --param 'store="Kroger"' < queries/6-substitute.cypher
```

These are the demo's own parameters: `meal-115` is the meal the demo cancels, and the five lots are the first meal `pvsc suggest --date=2027-01-04` offers. On the committed store they return 49, 2, 8, 4 and 5 rows. Add `--mode table` for a table, `--max-rows 0` for every row. A string parameter needs its JSON quotes, as above.

What each one is, honestly:

1. **Follow the grocery loop** (`1-grocery-loop.cypher`): a real traversal. For every lot bought on or before `$today` it walks a chain of leftovers of any length (`(l)<-[:MADE_FROM*0..]-(:Lot)<-[:USED]-(m:Meal)`) to the meals it fed, naming the leftovers on the way, counts the meals that came on or after the trip's `NEXT` trip, and follows the rest down the same chain: binned, still in stock (named, with its lot), or past its use-by and not binned (`fate`). In SQL this needs a recursive query.
2. **Use it up** (`2-use-it-up.cypher`): a pattern match that also walks leftover chains of any length. For each lot in the kitchen and due within `$days` days: the stock that goes with it through strong pairing links (a leftover pairs through every bought ingredient down its `MADE_FROM` chain), the slots still missing, and the one purchase at `$store` that best fills the most important missing slot, within the diet and `$max` minutes. Stock counts only when it holds `$servings`, fits the diet (`$excluded`) and is not disliked. A few joins and a recursive query in SQL; the graph keeps it short.
3. **Follow the dollar** (`3-follow-the-dollar.cypher`): a real traversal, then sums. Each trip's dollars go down every leftover chain, multiplied by the share each `MADE_FROM` took, to what was eaten, binned or is still in stock, with every meal the dollars reached. `adds_up` checks eaten + binned + in stock = paid for each trip before rounding; it is true on all 8 trips of the committed store, and a test checks it too.
4. **Cancel a meal** (`4-cancel-a-meal.cypher`): a pattern match over the reservations. For each need of the meal's dish, the lots the meal reserves (`PLANS_TO_USE`) and their servings; for each lot, the other planned meals that could use it before its use-by, and whether they already reserve it; `use_sooner` marks a lot due within a week that no other planned meal could use. The list before and after is not Cypher: the demo cancels the meal inside a Relate transaction, builds the trip's list twice with the app's list search (`src/shop.rs`), and rolls the transaction back, so the committed store still has the meal planned.
5. **Why this suggestion** (`5-why-this-suggestion.cypher`): a graph search. From the suggestion's lot due first, the shortest walk over strong pairing links to each other ingredient, staying inside the meal, and what each leftover was made from. The suggestion itself comes from `pvsc suggest`, whose queries are built in `src/suggest.rs` for each set of slots.
6. **Substitute** (`6-substitute.cypher`): a pattern match over the reservations, the pairing links and the leftover chains. Parameters: `$meal`, a planned meal; `$ingredient`, the need to replace (a named ingredient, `any <slot>`, or a lot the meal holds, by id or name); `$servings`, the household; `$excluded`, the diet's animal kinds; `$store`, for a purchase. The lots in the need's slot that could take its place: in the kitchen and in date on the meal's day, within the dish's minutes, not left out by the diet nor disliked anywhere down their `MADE_FROM` chain, with servings enough once the other planned meals' `PLANS_TO_USE` holds are taken off (`free_servings`, and `held_by_other` when another meal holds part of the lot). They rank by their strong `PAIRS_WITH` links to the dish's other ingredients (the sum of the scores, then the count; each link listed as a path), then due first. When nothing in stock fits, one row with `buy`: the best-paired ingredient of the slot not in stock, at its cheapest at `$store`. `pvsc swap` runs the same file; the demo asks it for the first need of a planned meal from 2027-01-04 that stock could replace.

Plain aggregates, not graph questions: waste and spending per week (`pvsc log`), liking per ingredient (`pvsc likes`), and the one-trip versus two-trip comparison.

## What is simulated or estimated

- **Prices are estimates.** Every Kroger and Whole Foods price in `data/catalog.csv` was written by AI as a plausible price and is marked `estimate` with its date. Whole Foods publishes no price API. The app is registered with Kroger's API on its Certification (test) host only, where few products carry a price; live Kroger prices are not wired in yet.
- **Pairing scores are real but saved.** They come from the Epicure MCP's `pairing_score`, captured once into `data/pairings.csv`. `pvsc pairings refresh` resumes: it scores only the pairs not already in the file, so delete the file to fetch them all again.
- **The weeks are simulated, and the simulation is circular.** The simulated person eats what the planner offers, keeps leftovers by fixed rules, eats out at made-up prices (breakfast $9, lunch $15, dinner $24, give or take 30%), and rates meals from a hidden taste the seed draws. So whatever the simulation finds follows from the planner's own rules; it is not a measurement of a real kitchen. The demo runs the four weeks from 2026-12-07 twice, with two trips a week and with one, on five seeds (`.comparison` in the output):

| Seed | Binned, two trips | Binned, one trip | One trip minus two |
|---|---|---|---|
| 42 | $13.89 | $7.83 | -$6.06 |
| 1 | $13.89 | $7.83 | -$6.06 |
| 7 | $13.89 | $7.83 | -$6.06 |
| 13 | $13.89 | $7.83 | -$6.06 |
| 99 | $13.89 | $7.83 | -$6.06 |

Two trips binned less on 0 of the 5 seeds; the mean difference, one trip minus two, is -$6.06. The five seeds are one result, not five: the seed draws only the hidden taste behind each rating, the rating noise and the price of each meal out, and none of these changes what is bought, cooked or binned.

Seed 42, binned per week, two trips against one: the economical week $0.00 and $0.00, the home week $3.49 and $2.09, the week of eating out $10.40 and $5.74, the premium week $0.00 and $0.00. So the whole gap is in the second and third weeks, most of it in the week of eating out, when food already at home spoiled: with two trips sourdough bread, coconut milk, marinara and the bean chili and braised pork leftovers (the largest item, $3.99); with one trip coconut milk, flour tortillas, black beans, marinara, green onions and the bean chili and miso salmon leftovers. The first stocking trip, on the first day, cost $7.66 in both runs; the rest of the groceries cost $158.47 over 7 more trips with two a week and $155.44 over 4 with one. At the end two trips left $56.96 of food in stock and one trip $52.14, $4.82 less. One trip had 4 planned dishes fall back to `suggest` because the stock reserved for them left a need short (bok choy for braised pork belly twice, black beans for a bean quesadilla, lettuce for a big salad); two trips had none. The lists never buy food that would spoil at home before its meal: they freeze it when it keeps frozen, and otherwise leave the need unmet. Under these rules, the run does not support the video's two-trip advice on waste: one trip a week binned less, though it planned 4 dishes it could not cook.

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
cargo test     # every test runs on an in-memory store or a temporary .rl file
cargo clippy --all-targets -- -D warnings
```

Nashville Automation · Matthias Debernardini
