# PVSC

PVSC (Protein, Veggie, Sauce, Carbs) plans a week of meals and the grocery shopping for it, and keeps the kitchen in a [Relate](https://github.com/relatedb/relate) graph. It is an entry for the Relate by Neo4j Hackathon.

The idea comes from Ethan Chlebowski's video ["Why Grocery Shopping is bleeding you dry."](https://www.youtube.com/watch?v=bb1GohjaYPk), where the framework is called PCSV (Protein, Carbohydrate, Sauce, Vegetable). Build each meal from the four slots, use what is in stock first, shop twice a week (a short PCSV trip and a weekend trip), and waste less. This project is not affiliated with the video or its author.

## What it does

`pvsc` is a CLI (Command Line Interface) that answers JSON. It keeps:

- **The kitchen.** Every lot in the freezer, fridge, pantry and ferments, with its use-by date and servings left. Each pack bought is a lot of its own, so opening one can or thawing one pack leaves the others as they are. `kitchen add --price` records what a purchase really cost in place of the catalogue price. A leftover is a lot of its own, `MADE_FROM` the lots it came from, so its dollars and its ingredients can be traced back. A jar or can opened by a meal moves from the pantry to the fridge with its fridge days (`opened`). `kitchen move` thaws a frozen lot or freezes one about to spoil; a move never makes a use-by later, except freezing (once in a lot's life) and thawing. Food thrown away is a `Binning` event on the lot, with its date, servings and dollars. Every command that opens the store answers `expiring`: the lots due within two days of that command's date, or past and not binned.
- **The next meal.** `pvsc suggest` fills the PCSV slots from stock: what is due first leads, within the profile's minutes (20 by default), not the last sauces or carbs again unless a lot is due within two days, nothing disliked or bored-of, leaning to what was rated well, and less for a meal that costs more (the profile's cost weight). Each suggestion says why: the lot due first and the strong pairing links between its ingredients.
- **The lists.** `pvsc shop pcsv` (trip 1) and `pvsc shop weekend` (trip 2) cover the planned meals up to the next trip. Stock comes first, shared out by a maximum flow over every planned meal (named needs first, due first). An unopened can serves only the meals within its fridge days of the first meal that opens it, and a frozen lot only the meals within its fridge days of its thaw. The rest is bought in whole packs: the fewest lines, then the lowest cost, then the fewest packs; liking, on-sale and pairing links only break ties between equal lines. Packs are counted per open window (`windows`: the meals one opened or thawed pack can serve). Each line says where it is kept (`keep_in`): food that would spoil at home before its meal goes in the freezer, with the day to thaw each window's pack (`thaw_on`). A need nothing keeps for, or one the diet or a dislike rules out, is listed as `unmet`, and its meal as `unstocked`: nothing is bought for it, and the answer names `plan cancel` and `swap`. Each list shows the premium store's total beside it and the week's budget (spent before, this list, left, and a warning past it). The weekend trip also plans one meal to look forward to (ramen from scratch is one), marks a line `overlap` only when it feeds that meal and a later one, and names the rest of that meal's lines `fun_only`.
- **Plans and dishes.** A small set of dishes (`data/dishes.csv`) and planned meals on dates. `plan week` fills a week stock first: each free meal time, in date order, takes the dish with the best score. The score is the stock it would use that day (for each lot it takes from, the share of the need that lot fills, weighted by 1 / (1 + days to the lot's use-by)), plus 0.2 for each need it shares with the week's other dishes, plus its strong pairing links to the lots due within 3 days that it uses; each pick says why. Each planned dish holds the lots it will use (`PLANS_TO_USE`), one allocation over every planned meal, rewritten after every command that changes stock or plans. `plan move` moves a planned meal to another day or time. `plan cancel --show-list` shows the trip's list before and after, what dropped off or came on, the dollars saved, and the lots no planned meal takes any more (`freed`).
- **Swaps.** `pvsc swap <meal> <ingredient>` ranks the lots in stock that could take the place of one need of a planned meal, by their strong pairing links to the rest of the dish (graph question 6 below); `--use=<lot>` swaps one in, keeps the swap in the graph (`SWAP`) so every later allocation honours it, and shows what it does to the trip's list.
- **Learning.** Ratings, dislikes and "bored of" move the suggestions, a little at a time.
- **A simulator.** It starts from an empty kitchen and runs the clock day by day on the shop days given (`--shop-days`): plan, shop, thaw, cook, keep leftovers, bin what spoiled, rate. The seed decides which planned meals are skipped for a meal out, which days are too busy for a long dish, and the person's hidden taste, from which come the dislikes. A planned meal not eaten for want of stock is a miss, with what the meal eaten instead cost.

Run `cargo run --release --` with no command to see every command and its flags.

## Run the demo

You need a recent stable Rust toolchain (`cargo`): the crate uses the 2024 edition and was built and tested with Rust 1.100. The demo needs nothing else. The `relate` command line (1.5.0, [how to install it](#the-relate-store)) and `jq` are needed only for the query and `jq` examples further down. The first `cargo build` downloads the crates; once built, the demo and `simulate` need no model key and no network: the catalogue, pairings and dishes are built into the binary.

```bash
cargo run --release -- demo --out=docs/demo-output.json
```

From the repository root it:

1. deletes and rebuilds `data/pvsc.rl`, or the `.rl` file `--db` names (it never reads `PVSC_DB`, so a kitchen kept there is safe, and it refuses an `--out` that is the store),
2. loads the catalogue (`data/catalog.csv`), the saved pairing scores (`data/pairings.csv`) and the dishes,
3. simulates eight weeks from Monday 2026-12-07 with seed 1 and two trips a week (Tuesday and Saturday), the four modes twice (economical, home, every meal out, premium),
4. runs the same eight weeks in memory in two more arms, one trip a week on Tuesday and one on Saturday, and all three arms again for seeds 42, 7, 13 and 99, and compares them (`.comparison`),
5. plans the next week, then asks the seven graph questions below on Monday 2027-02-01 and answers each with its Cypher beside it, one purchase start to finish first.

It takes about 3 seconds (2.66 and 2.73 s for a release build on an Apple-silicon Mac; the 14 runs in memory run in parallel). The same run gives the same answer and the same graph every time: two runs wrote byte-identical `docs/demo-output.json` and the same nodes, links and properties, while the two `.rl` files differed in 183 bytes of Relate's own bookkeeping.

**Why seed 1.** The store keeps one run, and seed 1 is the seed whose two-trip run fires all three of the simulated person's rules (1 swap, 6 dislikes, bored 7 times), so the store holds a `SWAP`, `DISLIKES` and `BORED_OF` link to inspect. Seed 42, the earlier choice, fires no dislike in any arm, and no swap but one with one trip on Saturday. Swaps, dislikes and times bored, per seed and arm (`.comparison.seeds[].arms`):

| Seed | Two trips | One trip, Tuesday | One trip, Saturday |
|---|---|---|---|
| 1 | 1, 6, 7 | 2, 7, 7 | 1, 1, 9 |
| 42 | 0, 0, 7 | 0, 0, 6 | 1, 0, 5 |
| 7 | 0, 5, 4 | 0, 6, 7 | 1, 4, 5 |
| 13 | 0, 7, 6 | 1, 6, 6 | 1, 8, 6 |
| 99 | 0, 3, 6 | 0, 1, 7 | 0, 3, 6 |

The choice picks which run is stored. It changes no rule: the comparison below runs all five seeds in all three arms either way.

### Start here: one purchase, start to finish

```bash
relate query --database data/pvsc.rl --read-only --param 'lot="lot-74"' < queries/7-one-purchase.cypher
jq '.questions[0]' docs/demo-output.json   # the same trace, with the cancel beside it
```

One row, whose `steps` read as a story. On the committed store, `lot-74` is 20 servings of rice bought at Kroger on Saturday 2027-01-09 for $2.19. That evening the braised pork belly dinner left "braised pork" (2 servings), made from the pork belly and one serving each of two rice lots, $0.11 of this one. On 2027-01-11 a big salad lunch ate one serving of the braised pork and kept the other as "big salad leftovers" (a leftover of a leftover, $0.05 of the rice), which a couscous plate ate on 01-13. Seven meals ate the rice directly, from 01-10 to 01-28. Nine meals ate $0.88 of the rice, nothing was binned, and 12 servings ($1.31) are still in the pantry. Four planned meals from 2027-02-03 to 02-05 hold four of them through `PLANS_TO_USE`. `adds_up` checks that eaten + binned + in stock = $2.19 before rounding; it holds for all 95 purchases in the store, and a test checks it.

The demo then cancels one of those meals inside a Relate transaction and rolls it back: the rice bowl lunch on 2027-02-03 (`meal-229`), on the list of the 2027-02-02 trip. Its holds free one serving each of salsa ($0.80) and the rice ($0.11), each with the planned meals that could take it (question 4's Cypher); none of those meals is short, so the rewritten allocation gives no new holds. The rice bowl's any-protein need goes with it, so one of two packs of black beans leaves the list, which saves $0.89 ($9.84 to $8.95). The committed store still has the meal planned.

How the demo picks the purchase: of the bought lots that a planned meal on or after the demo's day still holds, the one with the deepest leftover chain down its `MADE_FROM` (at least one leftover), then the lowest id number. The cancelled meal is the first of those holders, in date order, that a coming trip shops for and whose cancel drops a line from the list. One dish rule makes such chains reach the next week: a braised pork belly batch keeps its leftover from the pork belly and the rice (`data/dishes.csv`), as a portion of braised pork over rice would, so rice that keeps for months carries a leftover chain.

`docs/demo-output.json` is the answer of the committed run. A few ways into it with `jq`:

```bash
jq '.comparison.sums' docs/demo-output.json                        # each arm summed over the five seeds
jq '.comparison.seeds[] | {seed, binned: (.arms | map_values(.binned)), missed: (.arms | map_values(.missed))}' docs/demo-output.json
jq '.comparison.working' docs/demo-output.json                     # seed 1: per week, first trip, binned items, fallbacks
jq '.run.weeks[] | {week, mode, groceries, eat_out, binned, missed}' docs/demo-output.json
jq '.questions[] | {question, file, rows: (.rows | length)}' docs/demo-output.json
jq '.questions[0].rows[0].steps[] | [.hop, .kind, .id, .date, .servings, .dollars] | @tsv' -r docs/demo-output.json
jq '.questions[3].rows[] | {trip, paid, eaten, binned, in_stock, adds_up}' docs/demo-output.json
```

Then try the everyday commands on the demo store, for example:

```bash
cargo run --release -- kitchen --date=2027-02-01
cargo run --release -- suggest --date=2027-02-01
cargo run --release -- shop pcsv --date=2027-02-02
cargo run --release -- log
```

A command that only reads (`kitchen`, `soon`, `suggest`, `shop pcsv` without `--buy`, `plan` with no subcommand, `dishes`, `catalog`, `trip`, `log`, `likes`, `profile`, `status`) opens the store read-only and leaves it byte for byte as it was: the MD5 (Message Digest 5, a file fingerprint) of `data/pvsc.rl` was the same before and after the four commands above and the seven queries below. The others (`--buy`, `ate`, `plan add`, `plan move`, `kitchen move`, `bin`, ...) write to `data/pvsc.rl` in one transaction, so a command that fails changes nothing; `git checkout data/pvsc.rl` puts the committed store back. `--db=<path>` or `PVSC_DB` points them at another store (the demo takes only `--db`), and every next action an answer suggests carries that store and the command's `--date`.

## The Relate store

**Mode: one single-file `.rl` bundle, `data/pvsc.rl`, committed to the repository** (1,867,776 bytes, about 1.9 MB (megabytes) against the 500 MB limit; 509 nodes and 1,919 links).

- Judges open it with one command and nothing to build: `relate query --database data/pvsc.rl --read-only "..."`.
- It has the same transactions as Relate's directory form, but it is one file, so git sees one change instead of a churn of write-ahead-log and snapshot files.
- `:memory:` disappears on exit, so it cannot be the store judges inspect. The tests use it, or a temporary `.rl` file.
- The CLI opens the bundle for one command at a time: read-only for a command that reads, or for one transaction for a command that writes, so the committed file is whole.

To install the Relate CLI: `curl -sSfL https://relatedb.ai/install.sh | bash` (this project uses Relate 1.5.0).

### The graph

Nodes: `Meal` 141, `Product` 114, `Lot` 113 (95 bought, 18 leftovers), `Ingredient` 57, `Binning` 27, `Dish` 22, `Trip` 14, `Week` 9, `Slot` 5, `Location` 4, `Store` 2, `Person` 1.

- `Ingredient` (PCSV slot, shelf life, minutes, preps), `Product` and `Store` (Kroger, Whole Foods), `Location`.
- `Lot`: one pack bought (`(Trip)-[:BOUGHT]->(Lot)-[:IS]->(Product)-[:OF]->(Ingredient)`) or a leftover (`(Meal)-[:LEFT]->(Lot)-[:MADE_FROM {servings}]->(Lot)`, `-[:PROVIDES]->(Ingredient)`); `-[:IN]->(Location)`. A lot has its use-by, servings left, binned servings and, once a meal opens it, the date it was `opened`. `kitchen move` points `IN` at another location and sets the use-by.
- `Binning` `-[:BINNED]->(Lot)`: one event each time food is thrown away, with its date, servings and dollars.
- `Meal` (planned, eaten, out, cancelled): `-[:USED {servings, slot, prep}]->(Lot)`, `-[:OF_DISH]->(Dish)`; a planned dish `-[:PLANS_TO_USE {need, slot, servings}]->(Lot)` for the stock reserved for it, and `-[:SWAP {need, slot}]->(Lot)` for a lot `pvsc swap --use` put in a need's place (the allocation gives the need that lot while it can serve the meal). The stored run's one swap: the couscous plate dinner of 2027-01-27 (`meal-188`) took spaghetti for its couscous.
- `Dish` `-[:NEEDS {slot, servings}]->` an `Ingredient`, or a `Slot` for "any protein".
- `Trip` `-[:NEXT]->` the next trip; `Week` `-[:HAS]->` its trips and meals.
- `(Ingredient)-[:PAIRS_WITH {score}]->(Ingredient)`: only strong pairs (each ingredient's 3 best against every other slot), so a link means something.
- `Person` `-[:RATED]->` meals, `-[:DISLIKES]->` and `-[:BORED_OF {until}]->` ingredients.

Links by type (`relate query --database data/pvsc.rl --read-only "MATCH ()-[r]->() RETURN type(r), count(*) ORDER BY type(r)"`): `AT` 14, `BINNED` 27, `BORED_OF` 4, `BOUGHT` 95, `DISLIKES` 6, `HAS` 155, `IN` 113, `IS` 95, `LEFT` 18, `MADE_FROM` 32, `NEEDS` 92, `NEXT` 13, `OF` 114, `OF_DISH` 94, `PAIRS_WITH` 480, `PLANS_TO_USE` 24, `PROVIDES` 18, `RATED` 112, `SELLS` 114, `SWAP` 1, `USED` 298. `BORED_OF` is one link per ingredient (salsa, coconut milk, marinara, gochujang), though the rule fired 7 times; a later bout moves its `until`.

### The graph questions

Each is one file in `queries/`, with its parameters at the top. The demo runs the same text (the binary includes the files), and you can run it yourself, read-only:

```bash
relate query --database data/pvsc.rl --read-only --param 'lot="lot-74"' < queries/7-one-purchase.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-02-01"' < queries/1-grocery-loop.cypher
relate query --database data/pvsc.rl --read-only --param 'today="2027-02-01"' --param days=2 --param 'store="Kroger"' --param servings=1.0 --param 'excluded=[]' --param max=20 < queries/2-use-it-up.cypher
relate query --database data/pvsc.rl --read-only < queries/3-follow-the-dollar.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-227"' --param servings=1.0 --param 'excluded=[]' < queries/4-cancel-a-meal.cypher
relate query --database data/pvsc.rl --read-only --param 'lots=["lot-108","lot-113","lot-106","lot-98"]' < queries/5-why-this-suggestion.cypher
relate query --database data/pvsc.rl --read-only --param 'meal="meal-225"' --param 'ingredient="any carb"' --param servings=1.0 --param 'excluded=[]' --param 'store="Kroger"' < queries/6-substitute.cypher
```

On the committed store they return 1, 95, 2, 14, 4, 4 and 2 rows. Add `--mode table` for a table, `--max-rows 0` for every row. A string parameter needs its JSON quotes, as above.

These are the demo's own parameters, and this is how the demo picks each:

- `lot-74` (question 7): the bought lot a planned meal still holds with the deepest leftover chain, then the lowest id (above). Its rice reaches a meal two leftovers deep.
- `2027-02-01`: the Monday after the eight weeks, the demo's day. Question 2's other parameters come from the profile: 2 days, Kroger, 1 serving, no diet, 20 minutes.
- `meal-227` (question 4): the tacos lunch of 2027-02-02, the first planned dish in the next trip's window whose cancel drops a line from the list (one of two packs of black beans, $0.89).
- The four lots (question 5): coconut milk (due 2027-02-01), fresh pasta, eggs and garlic, the first of `pvsc suggest --date=2027-02-01`'s top 5 meals whose answer has a walk of 2 or more strong links (here the first: coconut milk to bread flour to eggs).
- `meal-225` and `any carb` (question 6): the first need, in date and time order, of a planned meal from 2027-02-01 that stock could replace. The big salad lunch of 2027-02-01 holds fresh pasta for it; sourdough bread (5 servings free, two links, score 0.46) and flour tortillas (1 free, one link, 0.19) could take its place.

What each one is, honestly:

1. **Follow the grocery loop** (`1-grocery-loop.cypher`): a real traversal. For every lot bought on or before `$today` it walks a chain of leftovers of any length (`(l)<-[:MADE_FROM*0..]-(:Lot)<-[:USED]-(m:Meal)`) to the meals it fed, naming the leftovers on the way, counts the meals that came on or after the trip's `NEXT` trip, and follows the rest down the same chain: binned, still in stock (named, with its lot), or past its use-by and not binned (`fate`). In SQL this needs a recursive query.
2. **Use it up** (`2-use-it-up.cypher`): a pattern match that also walks leftover chains of any length. For each lot in the kitchen and due within `$days` days: the stock that goes with it through strong pairing links (a leftover pairs through every bought ingredient down its `MADE_FROM` chain), the slots still missing, and the one purchase at `$store` that best fills the most important missing slot, within the diet and `$max` minutes. Stock counts only when it holds `$servings`, fits the diet (`$excluded`), takes `$max` minutes or less and is not disliked; seasoning is not listed. A due lot the diet leaves out, or made from something disliked anywhere down its chain, is not offered at all. A few joins and a recursive query in SQL; the graph keeps it short.
3. **Follow the dollar** (`3-follow-the-dollar.cypher`): a real traversal, then sums. Each trip's dollars go down every leftover chain, multiplied by the share each `MADE_FROM` took, to what was eaten, binned or is still in stock, with every meal the dollars reached. `adds_up` checks eaten + binned + in stock = paid for each trip before rounding; it is true on all 14 trips of the committed store, and a test checks it too.
4. **Cancel a meal** (`4-cancel-a-meal.cypher`): a pattern match over the reservations. Parameters: `$meal`, `$servings` (the household) and `$excluded` (the diet). For each need of the meal's dish, the lots the meal reserves (`PLANS_TO_USE`) and their servings; for each lot, the other planned meals that could use it before its use-by (by name, or by slot within the dish's minutes; none for a lot the diet or a dislike rules out down its chain), whether they already reserve it, and how many servings their need is still `short`. `use_sooner` marks a lot due within a week that no other planned meal is short of. The list before and after is not Cypher: the demo cancels the meal inside a Relate transaction, builds the trip's list twice with the app's list search (`src/shop.rs`), and rolls the transaction back, so the committed store still has the meal planned.
5. **Why this suggestion** (`5-why-this-suggestion.cypher`): a graph search. Each lot pairs as the bought ingredients down its `MADE_FROM` chain, so a leftover joins the meal through what it was made from. From the lot due first, the shortest walk over strong pairing links to each other lot, staying inside the meal: `path` names the ingredients walked, `scores` each link's score and `hops` the links. The suggestion itself comes from `pvsc suggest` (`src/suggest.rs`: Cypher finds what can be eaten and what pairs, Rust ranks the combinations); `suggest` answers the links, and this question gives the walk.
6. **Substitute** (`6-substitute.cypher`): a pattern match over the reservations, the pairing links and the leftover chains. Parameters: `$meal`, a planned meal; `$ingredient`, the need to replace (a named ingredient, `any <slot>`, or a lot the meal holds, by id or name); `$servings`, the household; `$excluded`, the diet's animal kinds; `$store`, for a purchase. The lots in the need's slot that could take its place: in the kitchen and in date on the meal's day, within the dish's minutes, not left out by the diet nor disliked anywhere down their `MADE_FROM` chain, with servings enough once the other planned meals' `PLANS_TO_USE` holds are taken off (`free_servings`, and `held_by_other` when another meal holds part of the lot). They rank by their strong `PAIRS_WITH` links to the dish's other ingredients (a leftover on either side pairs through the bought ingredients down its chain; the sum of the scores, then the count; each link listed as a path), then due first. When nothing in stock fits, one row with `buy`: the best-paired ingredient of the slot, other than the need's own, at its cheapest at `$store`. `pvsc swap` runs the same file.
7. **One purchase, start to finish** (`7-one-purchase.cypher`, the demo asks it first): a real traversal forward from one bought lot, `$lot`. The trip and the price paid; every meal that `USED` it; every leftover `MADE_FROM` it at any depth (`MADE_FROM*`) and the meals those fed; each `Binning`; what is in stock; the planned meals holding it or its leftovers (`PLANS_TO_USE`). It returns one row with `steps`, each `{hop, kind, id, date, time, servings, dollars, lot, name}`, ordered as a story: what happened by date, then the stock, then the holds. A leftover carries the purchase's dollars in the share it took, as in question 3, and `adds_up` checks that the leaves (eaten, binned, in stock) add up to the price paid. In the committed store no leftover reaches a purchase by two `MADE_FROM` paths.

Plain aggregates, not graph questions: waste and spending per week (`pvsc log`), liking per ingredient (`pvsc likes`), and the comparison of shop days below.

## What is simulated or estimated

- **Most prices are estimates.** Every Kroger price in `data/catalog.csv`, and 37 of the 57 Whole Foods prices, was written by AI as a plausible price and is marked `estimate` with its date. The app is registered with Kroger's API on its Certification (test) host only, where few products carry a price; live Kroger prices are not wired in yet.
- **20 Whole Foods prices are real, and old.** Whole Foods publishes no price API, so these come from [Open Prices](https://prices.openfoodfacts.org/), Open Food Facts' crowd-sourced record of shelf tags and receipts. Each is marked `open-prices:<id>` with the day it was seen; `https://prices.openfoodfacts.org/prices/<id>` shows the record. They were seen between 2025-09-26 and 2026-12-02 at four Whole Foods Market stores in California (Sunnyvale, Los Altos, Palo Alto, Campbell), not in Nashville, and nothing refreshes them. How each was picked: the same food in the same form, with its pack size on record; the store's own brand first, then the newest price, then the pack nearest the Kroger one, then the plain product before the organic one. The row takes that product's brand, pack and servings. Where the price was seen on sale, the regular price is kept. Where no store-brand product of that food and form has its pack size on record, the row is a national brand (rice, bread flour, soy sauce, salsa, pesto, gochujang, sriracha, kimchi, cumin, thyme, sesame oil). At least six are organic, going by the name or brand on record (eggs, carrots, potatoes, sriracha, cumin, thyme), the rice is white basmati and the tofu is extra firm, because those are the products with a pack size on record. The records are crowd-sourced and can be wrong: one named "Organic Chicken Thighs" was left out because the dataset files its barcode under ground chicken, so chicken thighs stay an estimate. The other 37 foods, most of the fresh produce among them, have no Whole Foods record that fits. `duckdb -bail < scripts/check-open-prices.sql` checks the 20 rows against the dataset and prints each product, pack and city.
- **Pairing scores are real but saved.** They come from the Epicure MCP's (Model Context Protocol, a way for an app to call a tool server) `pairing_score`, captured once into `data/pairings.csv`. `pvsc pairings refresh` resumes: it scores only the pairs not already in the file, so delete the file to fetch them all again.
- **The weeks are simulated, and the simulation is circular.** The simulated person eats what the planner offers, keeps leftovers by fixed rules, eats out at made-up prices (breakfast $9, lunch $15, dinner $24, give or take 30%), and rates meals from a hidden taste the seed draws. Rules drawn from the seed change what happens:
  - **Skip.** Each planned home dish is skipped with a chance of 1 in 10: the person eats out instead, unplanned, and the food it held stays at home.
  - **Busy.** Each day is busy with a chance of 1 in 4: a planned dish that takes longer than the profile's 20 minutes is cancelled and the first suggestion, which fits them, is eaten.
  - **Thaw.** Each day, every bought freezer lot that a planned meal of that day or the next holds moves to the fridge.
  - **Swap.** When the stock held for a dish leaves a need short, the person asks `pvsc swap` and swaps in the best lot (`SWAP`), then cooks the dish. If a need is still short, the meal is a miss: the person eats the first suggestion, or eats out.
  - **Dislike.** An ingredient the person secretly dislikes (hidden taste -0.5 or lower) that was in 2 home meals rated 2 or less becomes disliked (`DISLIKES`), and the lists never buy it again.
  - **Bored.** A sauce used in 3 of the last 4 home meals is skipped for 7 days (`BORED_OF`).

  So whatever the simulation finds follows from the planner's own rules; it is not a measurement of a real kitchen.

### One trip a week or two

The video recommends two trips a week: a short PCSV trip and a weekend trip. The demo tests that with the simulator's own rules, in three arms: two trips (Tuesday and Saturday, the stored run's arm), one trip on Tuesday, and one trip on Saturday. Every arm starts with a stocking trip on Monday 2026-12-07, plans at the same moments and runs the same eight weeks on the same five seeds (1, 42, 7, 13 and 99). Summed over the five seeds (`.comparison.sums`):

| Arm | Binned | Missed meals | What the meals eaten instead cost | Unmet needs | Groceries | Stock left at the end (due within 7 days) | Trips |
|---|---|---|---|---|---|---|---|
| Two trips | $281.62 | 19 | $68.59 | 9 | $1,572.04 | $301.80 ($83.60) | 74 |
| One trip, Tuesday | $239.37 | 33 | $72.28 | 17 | $1,564.13 | $321.89 ($96.84) | 45 |
| One trip, Saturday | $298.69 | 25 | $56.15 | 6 | $1,672.89 | $327.20 ($84.78) | 45 |

A missed meal is a planned dish not eaten for want of stock. Skipped and busy dishes are the person's choice, so they are not misses. Per seed (`.comparison.seeds`), binned dollars and missed meals:

| Seed | Two trips | One trip, Tuesday | One trip, Saturday |
|---|---|---|---|
| 1 | $44.00, 6 missed | $47.06, 4 missed | $51.19, 0 missed |
| 42 | $59.86, 1 missed | $51.54, 2 missed | $61.99, 1 missed |
| 7 | $40.43, 8 missed | $43.65, 14 missed | $48.20, 11 missed |
| 13 | $72.17, 4 missed | $44.76, 10 missed | $67.50, 12 missed |
| 99 | $65.16, 0 missed | $52.36, 3 missed | $69.81, 1 missed |

**What it shows.** No arm wins on every count, and the answer depends on the trip's day and on the seed. One trip on Tuesday binned $42.25 less than two trips over the five seeds, and less on 3 of them (more on seeds 1 and 7). But it missed 33 planned meals against 19, more on 4 seeds, and left 17 needs unmet against 9: one trip has to buy fresh food days ahead, and food that keeps nowhere that long is not bought. One trip on Saturday binned $17.07 more than two trips (more on seeds 1, 42, 7 and 99, less on 13) and missed 25 meals against 19, though the meals eaten instead cost less ($56.15 against $68.59). It spent more on groceries on all 5 seeds, $100.85 in all; one reason is that its stocking trip on the first Monday covers the meals until Saturday (on seed 1 it cost $35.55, against $7.66 with two trips). Two trips sit between the two on waste and miss the fewest meals. The video's claim is about wasting less. Here a second trip did not reliably waste less: it depends on the day the single trip falls. What a second trip did do was miss fewer planned meals than one Tuesday trip.

Where the waste happens: all three arms bin most in the weeks of eating out every day, when food already at home spoils ($140.05 with two trips, $112.42 with one on Tuesday, $148.82 with one on Saturday, of the totals above; `.comparison.binned_by_mode`). The foods binned most (`.comparison.top_binned_foods`): with two trips sourdough bread ($41.26), pesto ($25.94), pork belly ($23.96), Greek yogurt ($22.46) and pork bones ($22.41); with one Tuesday trip sourdough bread ($32.06), pork broth ($25.92), Greek yogurt ($16.11), marinara ($15.98) and coconut milk ($13.10); with one Saturday trip pork broth ($32.42), pesto ($27.15), pork belly ($23.96), salmon fillets ($22.64) and marinara ($21.27).

The simulation is circular. The simulated person never changes a plan because of what is in the fridge, which is what a real second trip allows. So this result follows from the planner's rules, and it does not tell you what a real kitchen would do.

**Seed 1, the stored run, week by week** (`.comparison.working`). Two trips binned $0.00, $10.42, $11.59, $0.25, $5.59, $5.84, $10.06 and $0.25 in the eight weeks, $44.00 in all; the largest items were pork bones ($7.47), pork belly ($5.99), pesto ($4.79) and sourdough bread ($4.00). The first stocking trip cost $7.66, and the other 13 trips $268.62. The seed skipped 8 planned dishes and made 1 busy. Six meals were missed. A big salad on 2026-12-14 was short of lettuce, a gochujang tofu bowl on 2027-01-11 of firm tofu, and a big salad on 01-27 of a carb. Three more were unstocked because the person had come to dislike an ingredient: marinara (disliked on 2027-01-09) for a pasta marinara on 01-16 and eggs in tomato sauce on 01-17, and green onions (disliked on 01-26) for ramen on 01-31. At the end $46.04 of food was still in stock, $7.04 of it due within 7 days.

## What AI wrote

AI (Claude, through Claude Code) wrote the code, the Cypher in `queries/`, the estimated prices in `data/catalog.csv`, the dishes in `data/dishes.csv`, this README, and the plan in `PLAN.md`, from the author's spoken brief. AI also picked which Open Prices record stands for each of the 20 Whole Foods products, by the rule under "What is simulated or estimated". Other AI models reviewed sample queries during planning. Gemini 4 Neon reviewed the build; its findings were checked one by one, and the ones that held were fixed. The author directed and reviewed the work.

## Third-party tools

- [Relate](https://github.com/relatedb/relate) 1.5.0, the embedded graph database: the `relate` crate and the `relate` CLI (Apache-2.0).
- [agcli](https://crates.io/crates/agcli) 0.19, the JSON command-line framework (MIT), by the author.
- [Epicure MCP](https://github.com/KAIKAKU-AI/epicure-mcp) (MIT), for ingredient pairing scores, saved in `data/pairings.csv`.
- The Kroger Products API, Certification host (`api-ce.kroger.com`), registered for prices; the demo does not call it.
- [Open Prices](https://prices.openfoodfacts.org/) by Open Food Facts, for 20 Whole Foods prices, read from the dataset [`openfoodfacts/open-prices`](https://huggingface.co/datasets/openfoodfacts/open-prices) on Hugging Face (revision `ea70c02375b5377ee202044af9152d74f6cde00a`, 2026-12-08). `data/catalog.csv` contains information from Open Prices, which is made available under the [Open Database License](https://opendatacommons.org/licenses/odbl/1-0/) (ODbL); so do `data/pvsc.rl` and `docs/demo-output.json`, which are built from it. The products marked `open-prices:<id>` in those three files are offered under the same licence. The demo does not read the dataset.
- [DuckDB](https://duckdb.org/) (MIT), only for `scripts/check-open-prices.sql`.
- Rust crates: `serde`, `serde_json`, `csv`, `tokio`, `ureq`.

## Embed it in an app

`pvsc` is also a library. With `default-features = false` it needs no command line, no network and no tokio: the `cli` feature adds the binary, the demo and the simulation, and `fetch` adds the Epicure client. An app calls `pvsc::host` and nothing else. The crate is not on crates.io, so an app depends on this repository:

```toml
pvsc = { git = "https://github.com/matthiasdebernardini/pvsc", default-features = false }
```

- `Kitchen::open` opens or creates a `.rl` file; the built-in catalogue loads on the first open only.
- `put_ingredient` adds an ingredient the catalogue lacks.
- `mirror` makes the kitchen equal to the app's own list of lots, named by the app's ids, in one transaction (`put_lot` and `remove_lot` change one lot).
- `suggest` returns up to the number of meals asked for on a given day, as typed values, or an empty list when nothing makes one.
- `checkpoint` is for when the app goes to the background.

Nothing in `host` reads the clock: every day is an argument. Every call that changes the kitchen is one transaction. The module's documentation (`cargo doc --no-deps --open`) has a worked example.

## Develop

```bash
cargo test     # 194 tests; each runs on an in-memory store or a temporary .rl file
cargo clippy --all-targets -- -D warnings
duckdb -bail < scripts/check-open-prices.sql   # the 20 Open Prices rows of the catalogue against the dataset; needs a network
```

Nashville Automation · Matthias Debernardini
