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
- **A simulator.** It starts from an empty kitchen and runs the clock day by day: plan, shop, cook, keep leftovers, bin what spoiled, rate. The seed decides which planned meals are skipped for a meal out and which days are too busy for a long dish.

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
5. plans the next week, then asks the seven graph questions below on Monday 2027-01-04 and answers each with its Cypher beside it, one purchase start to finish first.

It takes about 5 seconds (4.8 to 5.6 s for a release build on an Apple-silicon Mac). The same run gives the same answer and the same graph every time: two runs wrote byte-identical `docs/demo-output.json` and the same nodes, links and properties, while the two `.rl` files differed in 189 bytes of Relate's own bookkeeping.

### Start here: one purchase, start to finish

```bash
relate query --database data/pvsc.rl --read-only --param 'lot="lot-7"' < queries/7-one-purchase.cypher
jq '.questions[0]' docs/demo-output.json   # the same trace, with the cancel beside it
```

One row, whose `steps` read as a story. On the committed store, `lot-7` is 20 servings of rice bought at Kroger on 2026-12-08 for $2.19. Thirteen meals ate it directly. On 2026-12-13 the braised pork belly dinner left "braised pork", made from the pork belly and $0.22 of the rice. On 2026-12-16 a noodle stir fry lunch ate one serving of that and kept the rest as "noodle stir fry leftovers" (a leftover of a leftover, $0.11 of the rice), which a couscous plate ate that dinner. Fifteen meals ate $1.64 of the rice, nothing was binned, and 5 servings ($0.55) are still in the pantry. Five planned meals from 2027-01-04 to 01-09 hold all five servings through `PLANS_TO_USE`. `adds_up` checks that eaten + binned + in stock = $2.19 before rounding; it holds for all 48 purchases in the store, and a test checks it.

The demo then cancels one of those meals inside a Relate transaction and rolls it back: the fried rice on 2027-01-08 (`meal-121`), on the list of the 2027-01-05 trip. Its holds free one serving each of rice ($0.11), eggs ($0.92) and soy sauce ($0.08), each with the planned meals that could take it (question 4's Cypher). Once the allocation is rewritten, the pesto pasta on 01-05 takes the eggs for its any-protein need and the braised pork belly on 01-09 takes the rice. Because the pesto pasta now has eggs, one of two packs of black beans leaves the list, which saves $0.89 ($10.05 to $9.16). The committed store still has the meal planned.

How the demo picks the purchase: the bought lot with the lowest id number that has a leftover of a leftover down its `MADE_FROM` chain and that a planned meal on or after the demo's day still holds. Earlier runs had none: their leftover-of-leftover chains all came from food that keeps a few days (black beans, marinara, pork belly), which was used up long before the next week was planned. So one dish rule changed instead of the store: a braised pork belly batch now keeps its leftover from the pork belly and the rice (`data/dishes.csv`), as a portion of braised pork over rice would. The simulator's existing rules then made the chain.

`docs/demo-output.json` is the answer of the committed run. A few ways into it with `jq`:

```bash
jq '.comparison.seeds[] | {seed, binned}' docs/demo-output.json   # binned dollars, one trip a week vs two, per seed
jq '.comparison.working' docs/demo-output.json                     # seed 42: per week, first trip, binned items, fallbacks
jq '.two_trips.weeks[] | {week, mode, groceries, eat_out, binned}' docs/demo-output.json
jq '.questions[] | {question, file, rows: (.rows | length)}' docs/demo-output.json
jq '.questions[0].rows[0].steps[] | [.hop, .kind, .id, .date, .servings, .dollars] | @tsv' -r docs/demo-output.json
jq '.questions[3].rows[] | {trip, paid, eaten, binned, in_stock, adds_up}' docs/demo-output.json
```

Then try the everyday commands on the demo store, for example:

```bash
cargo run --release -- kitchen --date=2027-01-04
cargo run --release -- suggest --date=2027-01-04
cargo run --release -- shop pcsv --date=2027-01-05
cargo run --release -- log
```

A command that only reads (`kitchen`, `soon`, `suggest`, `shop pcsv` without `--buy`, `plan` with no subcommand, `dishes`, `catalog`, `trip`, `log`, `likes`, `profile`, `status`) opens the store read-only and leaves it byte for byte as it was: the MD5 (Message Digest 5, a file fingerprint) of `data/pvsc.rl` was the same before and after the four commands above and the seven queries below. The others (`--buy`, `ate`, `plan add`, `kitchen move`, `bin`, ...) write to `data/pvsc.rl` in one transaction, so a command that fails changes nothing; `git checkout data/pvsc.rl` puts the committed store back. `--db=<path>` or `PVSC_DB` points them at another store (the demo takes only `--db`), and every next action an answer suggests carries that store and the command's `--date`.

## The Relate store

**Mode: one single-file `.rl` bundle, `data/pvsc.rl`, committed to the repository** (872,448 bytes, under 1 MB (megabyte) against the 500 MB limit; 359 nodes and 1,390 links).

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
relate query --database data/pvsc.rl --read-only --param 'lot="lot-7"' < queries/7-one-purchase.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' < queries/1-grocery-loop.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' --param days=2 --param 'store="Kroger"' --param servings=1.0 --param 'excluded=[]' --param max=20 < queries/2-use-it-up.cypher
relate query --database data/pvsc.rl --read-only < queries/3-follow-the-dollar.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-115"' < queries/4-cancel-a-meal.cypher
relate query --database data/pvsc.rl --read-only --param 'lots=["lot-48","lot-6","lot-44","lot-53","lot-55"]' < queries/5-why-this-suggestion.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-113"' --param 'ingredient="any sauce"' --param servings=1.0 --param 'excluded=[]' --param 'store="Kroger"' < queries/6-substitute.cypher
```

These are the demo's own parameters: `lot-7` is the purchase the demo traces, `meal-115` is the meal question 4 cancels, and the five lots are the first meal `pvsc suggest --date=2027-01-04` offers. On the committed store they return 1, 48, 3, 8, 4, 5 and 5 rows. Add `--mode table` for a table, `--max-rows 0` for every row. A string parameter needs its JSON quotes, as above.

What each one is, honestly:

1. **Follow the grocery loop** (`1-grocery-loop.cypher`): a real traversal. For every lot bought on or before `$today` it walks a chain of leftovers of any length (`(l)<-[:MADE_FROM*0..]-(:Lot)<-[:USED]-(m:Meal)`) to the meals it fed, naming the leftovers on the way, counts the meals that came on or after the trip's `NEXT` trip, and follows the rest down the same chain: binned, still in stock (named, with its lot), or past its use-by and not binned (`fate`). In SQL this needs a recursive query.
2. **Use it up** (`2-use-it-up.cypher`): a pattern match that also walks leftover chains of any length. For each lot in the kitchen and due within `$days` days: the stock that goes with it through strong pairing links (a leftover pairs through every bought ingredient down its `MADE_FROM` chain), the slots still missing, and the one purchase at `$store` that best fills the most important missing slot, within the diet and `$max` minutes. Stock counts only when it holds `$servings`, fits the diet (`$excluded`) and is not disliked. A few joins and a recursive query in SQL; the graph keeps it short.
3. **Follow the dollar** (`3-follow-the-dollar.cypher`): a real traversal, then sums. Each trip's dollars go down every leftover chain, multiplied by the share each `MADE_FROM` took, to what was eaten, binned or is still in stock, with every meal the dollars reached. `adds_up` checks eaten + binned + in stock = paid for each trip before rounding; it is true on all 8 trips of the committed store, and a test checks it too.
4. **Cancel a meal** (`4-cancel-a-meal.cypher`): a pattern match over the reservations. For each need of the meal's dish, the lots the meal reserves (`PLANS_TO_USE`) and their servings; for each lot, the other planned meals that could use it before its use-by, and whether they already reserve it; `use_sooner` marks a lot due within a week that no other planned meal could use. The list before and after is not Cypher: the demo cancels the meal inside a Relate transaction, builds the trip's list twice with the app's list search (`src/shop.rs`), and rolls the transaction back, so the committed store still has the meal planned.
5. **Why this suggestion** (`5-why-this-suggestion.cypher`): a graph search. From the suggestion's lot due first, the shortest walk over strong pairing links to each other ingredient, staying inside the meal, and what each leftover was made from. The suggestion itself comes from `pvsc suggest`, whose queries are built in `src/suggest.rs` for each set of slots.
6. **Substitute** (`6-substitute.cypher`): a pattern match over the reservations, the pairing links and the leftover chains. Parameters: `$meal`, a planned meal; `$ingredient`, the need to replace (a named ingredient, `any <slot>`, or a lot the meal holds, by id or name); `$servings`, the household; `$excluded`, the diet's animal kinds; `$store`, for a purchase. The lots in the need's slot that could take its place: in the kitchen and in date on the meal's day, within the dish's minutes, not left out by the diet nor disliked anywhere down their `MADE_FROM` chain, with servings enough once the other planned meals' `PLANS_TO_USE` holds are taken off (`free_servings`, and `held_by_other` when another meal holds part of the lot). They rank by their strong `PAIRS_WITH` links to the dish's other ingredients (the sum of the scores, then the count; each link listed as a path), then due first. When nothing in stock fits, one row with `buy`: the best-paired ingredient of the slot not in stock, at its cheapest at `$store`. `pvsc swap` runs the same file; the demo asks it for the first need of a planned meal from 2027-01-04 that stock could replace.
7. **One purchase, start to finish** (`7-one-purchase.cypher`, the demo asks it first): a real traversal forward from one bought lot, `$lot`. The trip and the price paid; every meal that `USED` it; every leftover `MADE_FROM` it at any depth (`MADE_FROM*`) and the meals those fed; each `Binning`; what is in stock; the planned meals holding it or its leftovers (`PLANS_TO_USE`). It returns one row with `steps`, each `{hop, kind, id, date, time, servings, dollars, lot, name}`, ordered as a story: what happened by date, then the stock, then the holds. A leftover carries the purchase's dollars in the share it took, as in question 3, and `adds_up` checks that the leaves (eaten, binned, in stock) add up to the price paid.

Plain aggregates, not graph questions: waste and spending per week (`pvsc log`), liking per ingredient (`pvsc likes`), and the one-trip versus two-trip comparison.

## What is simulated or estimated

- **Prices are estimates.** Every Kroger and Whole Foods price in `data/catalog.csv` was written by AI as a plausible price and is marked `estimate` with its date. Whole Foods publishes no price API. The app is registered with Kroger's API on its Certification (test) host only, where few products carry a price; live Kroger prices are not wired in yet.
- **Pairing scores are real but saved.** They come from the Epicure MCP's `pairing_score`, captured once into `data/pairings.csv`. `pvsc pairings refresh` resumes: it scores only the pairs not already in the file, so delete the file to fetch them all again.
- **The weeks are simulated, and the simulation is circular.** The simulated person eats what the planner offers, keeps leftovers by fixed rules, eats out at made-up prices (breakfast $9, lunch $15, dinner $24, give or take 30%), and rates meals from a hidden taste the seed draws. Two more rules, drawn from the seed, change what happens: each planned home dish is skipped with a chance of 1 in 10 (the person eats out instead, unplanned, and the food it held stays at home), and each day is busy with a chance of 1 in 4 (a planned dish that takes longer than the profile's 20 minutes is cancelled and the first suggestion, which fits them, is eaten). So whatever the simulation finds follows from the planner's own rules; it is not a measurement of a real kitchen. The demo runs the four weeks from 2026-12-07 twice, with two trips a week and with one, on five seeds (`.comparison` in the output):

| Seed | Binned, two trips | Binned, one trip | One trip minus two | One trip's dishes that fell back to `suggest` |
|---|---|---|---|---|
| 42 | $16.36 | $5.22 | -$11.14 | 2 |
| 1 | $17.44 | $7.62 | -$9.82 | 2 |
| 7 | $15.52 | $7.42 | -$8.10 | 4 |
| 13 | $21.09 | $8.99 | -$12.10 | 3 |
| 99 | $16.43 | $10.29 | -$6.14 | 4 |
| Mean | $17.37 | $7.91 | -$9.46 | 3 |

One trip a week binned less on all 5 seeds, two trips on none. The gap runs from -$6.14 to -$12.10: each seed skips different meals and makes different days busy. The last column is `from_suggest`: planned dishes that fell back to `pvsc suggest` because the stock reserved for them left a need short. With two trips it is 0 on every seed.

**What drives the difference.** Summed over the five seeds (the same runs, one at a time, with `pvsc simulate --seed=<n> --trips=1|2`), two trips binned $86.84 and one trip $39.54, a gap of $47.30. Two foods account for all of it ($47.84), and everything else is about even:

- **Pork belly: $32.38 with two trips, $0 with one.** Raw pork belly binned $23.96 on four seeds and its braised pork leftover $8.42 on two. With two trips the Saturday trip buys it fresh for the weekend's braised pork belly, and it keeps 3 days in the fridge. When the seed skips that dinner or makes its day busy (seeds 1, 7, 13 and 42), the pork belly spoils. On seeds 1 and 13 the dish was cooked on 2026-12-20, the day before the week of eating out, and its leftover spoiled instead. With one trip the pork belly is bought on Tuesday 2026-12-08, five days before that dinner, so the list puts it in the freezer. The bok choy the dish also needs keeps nowhere for five days, so the list leaves it unmet. That dinner then falls back to `suggest` (seeds 7, 42 and 99), or a busy day or a skip cancels it (seeds 1 and 13). The pork belly then stays frozen and uneaten for all four weeks: $5.99 still in stock at the end on every seed. It is not binned, but nobody ate it either.
- **Sourdough bread: $21.46 with two trips, $6.00 with one.** A loaf is 8 servings. It keeps 5 days in the pantry. Two trips bought 2 or 3 loaves a run and one trip bought 1, and the slices nobody ate in time were binned.
- **Everything else: $33.00 with two trips, $33.54 with one,** about the same. In both runs most of it is binned in the week of eating out, when food already at home spoils.

**This disagrees with the video, and here is why.** The video recommends a second, short trip so that fresh food is bought close to when it is eaten. Here one trip a week binned less on every seed, because the planner already does that job. `plan week` uses the stock due first. The list freezes what would spoil before its meal, and it will not buy fresh food that keeps nowhere until the meal (bok choy keeps 4 days in the fridge and does not freeze). What the second trip added was fresh food bought for a weekend dinner, and that food was thrown away when the plan changed: a skipped dinner, a busy day, a week of eating out. One trip has its own cost. 2 to 4 planned dishes per seed fell back to `suggest` (15 in all; the need left short was bok choy 5 times, lettuce 5, black beans 4, pesto 1), and $5.99 of pork belly sat in the freezer. Groceries were not reliably cheaper with one trip either: less on seeds 7, 13 and 42, more on seeds 1 and 99.

The simulation is circular. The simulated person never changes a plan because of what is in the fridge, which is what a real second trip allows. So this result follows from the planner's rules, and it does not tell you what a real kitchen would do.

Seed 42, binned per week, two trips against one: the economical week $0.00 and $0.00, the home week $4.59 and $2.59, the week of eating out $11.77 and $2.63, the premium week $0.00 and $0.00. With two trips the largest item is the pork belly ($5.99) bought on 2026-12-19 for the braised pork belly that the busy day of 2026-12-20 cancelled. The rest is sourdough bread (two loaves), coconut milk, pesto, bok choy, marinara and three leftovers. With one trip it is sourdough bread, coconut milk, marinara and three leftovers. The first stocking trip, on the first day, cost $7.66 in both runs. The rest of the groceries cost $164.16 over 7 more trips with two a week and $150.77 over 4 with one. At the end two trips left $66.12 of food in stock and one trip left $54.07, including the frozen pork belly. The seed skipped 2 planned dishes and made 1 busy in each run. One trip also had 2 planned dishes fall back to `suggest`: bok choy was short for a braised pork belly and lettuce for a big salad.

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
