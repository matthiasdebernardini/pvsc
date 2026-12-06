# PVSC plan

Task ids are echtpy tasks (`echtpy tasks` lists them with the sentence each came from). Every commit names the task it serves.

## What the app does

`pvsc` is a CLI (Command Line Interface) that keeps a kitchen in a Relate graph and plans eating and shopping with Ethan Chlebowski's PCSV (Protein, Carbohydrate, Sauce, Vegetable) framework.

- **Kitchen.** What is in the freezer, the fridge, the pantry and the ferments, each lot with its buy date, use-by date and servings left. Leftovers are lots of their own, made from the lots they came from. Food thrown away is recorded as binned. Every command's answer starts with what expires in the next two days, so the lettuce is not forgotten. (task_42d319c6, task_2fec96fc, task_816bbef9)
- **Next meal.** From what is in stock, a meal that fills the five slots (protein, seasoning, carb, sauce, vegetable and how it is prepared), takes 20 minutes or less, uses the oldest stock first, does not repeat the last sauces unless one is about to spoil, avoids what I dislike, and leans to what I have rated well. The few suggestions differ from each other, and each says why: the path from the expiring lot through the pairing links. As stock runs out the suggestions get simpler. (task_df23955b, task_66349fde, task_7a66c7fb, task_3130aaa7, task_d5f38de5, task_84879ba5)
- **Two trips a week.** Trip 1 is the PCSV trip: a short list of a couple of proteins, carbs and sauces and a few vegetables, at the low-cost store, picking what is on sale, built around what is left over. Trip 2 is the weekend trip: it asks what is on this weekend, what must be used up, and what one meal to look forward to (a fancy one, like ramen from scratch, fits here), and it buys overlap ingredients that carry to the next trip, never one recipe alone. Each list is the smallest that covers the planned meals: fewest lines, then lowest cost, whole packs, after using what is in stock first. With nothing to buy it says so. Cancelling a planned meal shows what drops off the list. (task_b1717bef, task_faf4d2a7, task_0038e4ad, task_5c4ef0b7, task_4cd0b658, task_7db395b5, task_6f72c4b4, task_cab2ef35, task_2da7ada2)
- **Profile.** The eight self-assessment questions from the video set the trade-offs: budget, time, variety, waste, store tier, meals a day. (task_f0e79b73, task_12ec7dde)
- **Stores.** Kroger is the low-cost default; Whole Foods is the premium tier. Every list shows what the premium version would cost. (task_c055f58d, task_d826fe0b)
- **Spending log.** Every purchase, every meal cooked, every meal eaten out, with its cost, from today. (task_c445fc77)
- **Dishes and plans.** A small committed set of dishes (`data/dishes.csv`, written by AI): each names the slots and servings it needs, its minutes and effort. Ramen from scratch is one. A planned meal is a dish on a date. PCSV suggestions stay free-form; a dish only names a meal and lets lists cover real plans. (task_2da7ada2, task_faf4d2a7)
- **Learning.** I rate meals and mark ingredients I dislike or am bored of. A rating moves an ingredient's score only a little until several meals back it. Suggestions weigh those. (task_fbfa6651)
- **Simulation.** Start from an empty kitchen ("airdropped"), run the clock forward day by day at 1 to 3 meals a day, and vary the weeks: eating out every day, cooking at home, economical, premium brands. The split of home meals follows the video: about 80% low effort, about one eat-out, the rest higher effort, unless the week's mode says otherwise. To test the video's two-trip claim, it runs the same weeks from the same seed once with one trip and once with two, and compares waste in dollars over finished weeks. The simulator eats what the planner suggests and makes up its ratings, so its findings follow from its rules; the README says so. (task_70cc9e44, task_73370291, task_81812200, task_354eaeca, task_6f72c4b4)
- **For agents.** The CLI is built on agcli 0.19: every command answers one JSON envelope with `next_actions`, errors carry a code and a fix, and `pvsc` with no arguments describes every command, so an agent can call it as a tool. The CLI is a thin layer over a library crate, so the same logic can later sit behind an MCP (Model Context Protocol) server. (task_6f992d1f, task_fa59349d)

## The graph in Relate

Nodes:

| Label | Holds |
|---|---|
| `Ingredient` | name, PCSV slot (protein, carb, sauce, vegetable, seasoning), shelf life by location, minutes, allowed preps |
| `Product` | a store's item for an ingredient: brand, tier, price, pack size in servings, on sale |
| `Store` | Kroger, Whole Foods; tier |
| `Location` | Freezer, Fridge, Pantry, Ferments |
| `Lot` | food in the kitchen: servings when new and left, the dollars it held when new (`cost`), bought or made on, use by, binned servings and the date of the last binning. `kind` is `bought` or `leftover`; a leftover also has its name, the slot it counts as, and 5 minutes to reheat |
| `Trip` | id `trip-<date>-<store>`, date, kind (pcsv or weekend, set by the shopping lists), total |
| `Dish` | name, effort (low: 20 minutes or less; high: a weekend project), minutes, and the leftover one batch makes (name, slot, servings) |
| `Slot` | one per PCSV slot and seasoning: what a dish's need for "any protein" links to |
| `Meal` | date, sequence, time of day, status (planned, eaten, out, cancelled), `out` (a meal out, planned or eaten), effort, minutes, cost |
| `Week` | start date (a Monday), mode: `home` (the video's split: one meal out, about 80% of home meals low effort rounded up, the rest high effort), `economical` (the same with no meal out), `premium` (as home, shopping premium), `out` (every meal out) |
| `Person` | the profile: answers to the eight questions |

Links:

- `(Product)-[:OF]->(Ingredient)`, `(Store)-[:SELLS]->(Product)`
- `(Trip)-[:AT]->(Store)`, `(Trip)-[:BOUGHT {servings, price}]->(Lot)`, `(Lot)-[:IS]->(Product)` for bought lots, `(Lot)-[:IN]->(Location)`
- `(Meal)-[:USED {servings, slot, prep}]->(Lot)`, `(Meal)-[:LEFT]->(Lot)` for a leftover, `(Lot)-[:MADE_FROM]->(Lot)` for what a leftover came from, `(Lot)-[:PROVIDES {slot}]->(Ingredient)` for what a leftover counts as
- Money follows servings. A serving of a lot costs `cost / servings`: for a bought lot the price paid on its trip, for a leftover what its `MADE_FROM` servings cost. A meal's cost is the price of every serving it `USED`; a meal out carries the cost given. So what the trips paid is always what was eaten, binned or is still in stock (a test checks it).
- A leftover takes up to its servings from each lot it is made from, after the meal's own servings: one serving of a leftover is one serving of each source, as a meal is. It keeps 4 days in the fridge and 60 in the freezer, nowhere else. It `PROVIDES` a source ingredient in its slot, else the most important source; `suggest` pairs it as that ingredient and leaves it out when anything up its `MADE_FROM` chain breaks the diet.
- `(Dish)-[:NEEDS {slot, servings}]->(Ingredient)` for a named ingredient, `-[:NEEDS {slot, servings}]->(Slot)` for any ingredient of that slot (tacos take any protein); servings are per person. A dish fits a set of ingredients when every `NEEDS` reaches one of them or a slot one of them fills; `suggest` names the fitting dish within the profile's minutes that names the most of them, then the more important slots, then by name.
- `(Meal)-[:OF_DISH]->(Dish)` for a planned or eaten dish; a planned meal out has `out: true` and no dish. Eating a planned meal (`ate --meal`) turns that `Meal` eaten (or out) with a fresh sequence, so the rotation sees it last; a dish with a leftover (ramen: pork broth) keeps it unless `--leftover` says otherwise. Cancelling sets `cancelled`, so the plan keeps its history and the time is free again.
- `plan week` fills the week's empty meal times from the profile (meals a day: 1 dinner, 2 lunch and dinner, 3 all; busy days; diet and dislikes) and the week's mode. Meals already there count toward the split. The meal out goes on a busy day, else Friday dinner; high-effort dishes on days with time to cook, the weekend first, dinner first; dishes rotate, least planned first.
- `(Trip)-[:NEXT]->(Trip)`: every trip to the one after it in date order, across weeks too, so the grocery loop can ask whether a meal came after the next trip. `(Week)-[:HAS]->(Trip|Meal)`: every meal and every trip is in the week of its date, the week made in mode `home` when missing.
- `shop pcsv` (trip 1) covers the planned meals from the trip's date up to the next shop day in the profile (a week when it names none). Stock comes first: leftovers included, a lot only while in date on the meal's day, due first used first, named needs before any-ingredient needs. The rest is bought in whole packs at `--store`, else Whole Foods in a `premium` week, else the profile's store: fewest lines, then lowest cost, then fewest packs, by an exact search per slot (lines, cost and packs add up across slots), bounded at 200,000 nodes a slot and saying whether it finished. An any-ingredient need takes one that fits the diet, dislikes, bored-of and the dish's minutes; ties go to on-sale, then to strong pairing links with the plan's ingredients. With nothing planned it buys one pack each toward 2 proteins, 2 carbs, 3 vegetables and 2 sauces, less what is in stock until the next trip, strongly paired first, then on sale, then cheapest, within the profile's minutes. `--buy` buys the lines on that date's trip and marks it `kind: 'pcsv'`. `plan cancel --show-list` answers the list before and after, what dropped off or came on, the dollars saved and the stock the meal would have used.
- `shop weekend` (trip 2) answers the three questions, then builds trip 1's list over the planned meals from the trip's date to the first shop day after Sunday, so it never shops for the fun dish alone. What is on: each busy weekend day (`--busy=sat,sun`, else the profile's busy days) keeps no high-effort meal; each becomes the least-planned everyday dish. The one meal to look forward to: `--fun=<dish>` is planned on a free weekend day unless it already is (a free time first, dinner first, else in place of a planned home meal, high effort first); without `--fun`, the first high-effort meal already planned on a free day. These plan changes are written whether or not `--buy` is given, and a rerun changes nothing more. What must be used up: the lots due before the next trip, with the planned meals that take them and the servings nobody takes. A line is `overlap` only when it feeds the fun dish and a planned meal after it; `fun_only` names the rest of the fun dish's lines, and a warning (with `plan week` for the next Monday) comes when nothing at home is planned after it. `--buy` marks the trip `kind: 'weekend'`.
- `(Ingredient)-[:PAIRS_WITH {score, label, source}]->(Ingredient)`: only the strong links. `data/pairings.csv` keeps every Epicure score, but Epicure scores every cross-slot pair (1,284, median 0.16), and a complete matrix makes "what links to what" meaningless. A link is loaded when it is among the 3 best for either ingredient against the other's slot (ties by name). Measured on 2026-12-06: 480 of the 1,284 scored pairs load, and every ingredient keeps a link to each other slot. `suggest` scores a pair with no link as 0, so a link means "strong" and nothing else; the raw score stays in the CSV.
- `(Person)-[:RATED {score}]->(Meal)`, `(Person)-[:DISLIKES]->(Ingredient)`, `(Person)-[:BORED_OF {until}]->(Ingredient)`
- Learning (`pvsc rate <meal> <1-5>`, `dislike <ingredient> [--undo]`, `bored <ingredient> --days=<n>`, `likes`). Only a meal eaten at home or out is rated; a new rating replaces the old. Liking per ingredient: each rated meal counts once for each ingredient it used, a leftover crediting the bought ingredients down its `MADE_FROM` chain; `(sum of ratings + 3 x mean) / (meals + 3)`, so one meal moves it a little; `lift` is liking minus the person's mean, with the meals behind it. `suggest` adds the variety weight times the meal's mean lift to its score. A disliked ingredient is never suggested (nor a leftover made from it) and never bought, even for a dish that names it (the need goes to `unmet`). `bored --days=n` skips it from the date through `until` (n days, that day included) in `suggest`, the seasoning, and the lists' any-ingredient needs, from stock on each meal's date and from the shelf on the trip's date; a dish that names it still gets it. The lists' any-ingredient needs take a liked ingredient (lift above 0) or a line already on the list when one fits, then the usual fewest lines and lowest cost; liked also breaks ties and comes after strong links in the slot targets. A rating or dislike makes the `Person` node, but `profile` stays unsaved until `profile set`.
- Simulation (`pvsc simulate --start=<Monday> [--weeks=4] [--seed=1] [--trips=1|2] [--modes=economical,home,out,premium]`) loads the catalogue, pairings and dishes into a store with no lots, meals or trips (anything else is refused) and runs day by day. Each day: bin every lot past its use-by; plan each week in its mode (`plan week`) on its Monday or earlier when a trip's list reaches into it; shop on the first day (the kitchen is empty) and each shop day, `shop weekend` on Saturday or Sunday, `shop pcsv` otherwise, with `--buy`; eat each planned meal in time order: a meal out at a plausible price (breakfast $9, lunch $15, dinner $24, give or take 30%), a dish from the lots due first that fill its needs (an any-ingredient need leaves to the last what a later planned dish names, as the lists do), else the planned meal is cancelled and the first suggestion is eaten, else the meal is eaten out; rate each meal at 3 + 2 x the mean hidden taste (-1 to 1 per ingredient, fixed by the seed) plus up to half a point of noise. Leftovers: a high-effort dish keeps its own (ramen: pork broth), else one serving per person from its protein and carb lots; an economical week also keeps one from any lot due within 2 days, food that would spoil. Neither takes the vegetables and sauces the lists bought for later meals: an earlier rule that took a serving of every lot left the next planned dishes short. `--trips=1` saves only the profile's first shop day, so its list covers the week; `--trips=2` the first two. The profile is the saved one or the defaults, saved. One seed gives one run (a test runs two weeks twice and compares). The answer gives each week's trips (lines, total, premium total), groceries, eat-out, cooked and binned dollars, meals by status, and how each was eaten (`as_planned`, `from_suggest`, `out`, `out_instead`). Measured on 2026-12-06, 4 weeks from 2026-12-07, seed 42: two trips bought 8 times and binned $24.95; one trip bought 5 times, binned $36.34 and fell back to `suggest` 8 times, mostly for named ingredients bought Tuesday that spoiled before the weekend.

The questions a table would not answer easily, all run by the demo with their Cypher beside the answers:

1. **Follow the grocery loop.** For each thing bought on a trip: which meals it fed, through which leftovers, whether a meal came after the next trip, and what was never eaten. A path of unknown length, `(Trip)-[:BOUGHT]->(Lot)((:Lot)<-[:USED]-(:Meal)-[:LEFT]->(:Lot))*(:Lot)<-[:USED]-(Meal)`; SQL needs a recursive query.
2. **Use it up.** For each lot due in two days: what in stock goes with it, through strong pairing links, and the one purchase that would make it a meal.
3. **Follow the dollar.** Each trip's spend carried through lots, meals and leftover chains to eaten or binned, and the cost of each meal including what it inherited.
4. **Cancel a meal.** Drop one planned meal and show which purchases leave the list and which lots now need using sooner.
5. **Why this suggestion.** `suggest` returns the path behind each meal.

Waste per week and liking per ingredient are plain aggregates; the README says so rather than calling them graph questions.

How the demo asks them (built 2026-12-06): each question's Cypher is one file in `queries/` with its parameters at the top; the binary includes the files, so the demo and `relate query --read-only < queries/<file>` run the same text. The questions are asked on the Monday after the four simulated weeks (2027-01-04), after the demo plans that week in the cycle's next mode, so the kitchen holds stock and a plan. Use it up names the purchase that fills the first missing slot (protein, carb, vegetable, sauce), best paired then cheapest, and says whether it completes the meal. Follow the dollar carries a trip's dollars down each leftover chain by the share each `MADE_FROM` took, so eaten + binned + in stock = paid per trip. Cancel a meal takes the first planned dish in the next trip's window whose cancel drops a purchase; the Cypher shows the stock the meal holds, and the list before and after comes from `shop::cancel_with_list` inside a Relate transaction that is rolled back (`Store::rolled_back`), so the committed store keeps the meal planned. Why this suggestion runs `suggest` and walks the shortest strong-link path from its lot due first to each other ingredient, inside the meal. Measured on 2026-12-06: the store is 536,576 bytes; two runs give the same nodes, links and properties and the same `docs/demo-output.json`, while the `.rl` bytes differ in 186 places (Relate's own bookkeeping).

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
2. Starts an empty kitchen and a profile, then simulates four weeks, one per mode, with a fixed random seed so every run gives the same store; then the same weeks with one trip instead of two, for the comparison.
3. Answers, as JSON, each week: both trips with their lists and totals, the premium price beside each, every meal in PCSV slots, what was eaten out, what was binned and its cost.
4. Runs the graph questions above and returns their answers, with the Cypher beside them.
5. Writes `data/pvsc.rl`.

Then the everyday commands: `pvsc kitchen`, `pvsc soon`, `pvsc suggest`, `pvsc shop pcsv|weekend` (`--buy`), `pvsc ate` (with `--leftover`, `--meal`, or `--out --cost`), `pvsc dishes`, `pvsc plan` (`add`, `cancel`, `week`), `pvsc bin`, `pvsc trip`, `pvsc rate`, `pvsc log`. Every command that opens the store puts `expiring` (lots due within 2 days or past and not binned) in its `result`: agcli 0.19's envelope has no field of its own for it. Output is JSON; the README shows `jq` one-liners for reading it.

Kroger prices: `pvsc prices refresh` reads Kroger's Products API (client id and secret from `KROGER_CLIENT_ID` and `KROGER_CLIENT_SECRET`, host from `KROGER_API_HOST`) and updates the catalogue's Kroger prices. Our app is on Kroger's Certification (test) host, `api-ce.kroger.com`, where few products carry a price, so the catalogue marks each price with its source and date and keeps the estimate where Kroger gives none. The demo uses the committed catalogue, so judges need no Kroger key. Whole Foods publishes no API (only third-party scrapers), so its prices are hand-made estimates, labelled as such.

The Epicure MCP (https://github.com/KAIKAKU-AI/epicure-mcp, MIT, public, no key) scores ingredient pairs. `pvsc pairings refresh` calls its `pairing_score` over HTTP for every cross-slot pair of catalogue ingredients and rewrites `data/pairings.csv`; the demo reads the saved file and loads only the strong links. An agent can also call Epicure directly for pairings beyond the catalogue.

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

## Decisions after the reviews (2026-12-06)

GPT 6.2 Astra, Gemini 4 Neon and Fable reviewed the explainer page's six sample queries. Taken from them: strong pairing links only; leftovers as their own lots with `MADE_FROM`; servings on every use and binned food recorded; a `Dish` node and planned meals, so the shopping list covers real plans; sauce rotation yields to food about to spoil; varied suggestions that explain themselves; the use-it-up, follow-the-dollar and cancel-a-meal questions; waste in dollars from a matched one-trip run; an expiring line on every answer; honest wording on which queries are plain aggregates. Cut first if time runs short: `prices refresh`.

## Order of work

One task per commit, its task id in the message, `echtpy ingest` after each commit. Each step leaves a `cargo test` check that runs on a `:memory:` store.

| # | Step | Tasks |
|---|---|---|
| 1 | Crate skeleton: `pvsc` library, agcli CLI over it, open/close a Relate store, schema and constraints (done, a311159) | task_fa59349d, task_6f992d1f |
| 2 | Catalogue and the saved Epicure pairings (done, 8bcf464) | task_c055f58d, task_d826fe0b, task_83deba87 |
| 3 | Kitchen: lots, locations, use-by; `kitchen` and `soon` (done, 62db6e3) | task_42d319c6, task_2fec96fc, task_816bbef9 |
| 4 | Profile from the eight questions; trade-off weights (done, 5116169) | task_f0e79b73, task_12ec7dde |
| 5 | `suggest`: the PCSV pattern, rotation, oldest first, simpler as stock runs out (done, f8f1e4a) | task_df23955b, task_66349fde, task_7a66c7fb, task_3130aaa7, task_d5f38de5, task_84879ba5 |
| 6 | Strong pairing links only; rotation yields to food about to spoil; varied suggestions with their path (done) | task_83deba87, task_d5f38de5, task_df23955b |
| 7 | Leftovers as lots with `MADE_FROM` and `PROVIDES`; `bin`; spending log (trip totals, meal cost, eat-outs); the expiring line on every answer (done) | task_cab2ef35, task_c445fc77, task_2fec96fc |
| 8 | Dishes and planned meals: `data/dishes.csv`, `plan add`, `plan cancel`, meals a day and the 80% split (done) | task_2da7ada2, task_354eaeca, task_b1717bef |
| 9 | Trip 1, the PCSV list: covers planned meals to the next trip from stock first, fewest lines then cost, whole packs, on sale, premium total beside, empty when covered; slot targets when nothing is planned; `--buy`; `plan cancel --show-list` (done) | task_faf4d2a7, task_0038e4ad, task_5c4ef0b7, task_d826fe0b, task_cab2ef35 |
| 10 | Trip 2, the weekend list: the three questions, one fun dish, overlap only when a purchase serves the fun dish and a later planned meal (done) | task_4cd0b658, task_7db395b5, task_2da7ada2, task_6f72c4b4 |
| 11 | Ratings, dislikes, bored-of; shrunk liking feeds `suggest` (done) | task_fbfa6651 |
| 12 | Simulator: empty kitchen, clock, 1 to 3 meals a day, week modes, the matched one-trip run (done) | task_70cc9e44, task_73370291, task_81812200, task_354eaeca, task_6f72c4b4 |
| 13 | `pvsc demo`, the graph questions, the committed `data/pvsc.rl`, README (store mode and why, what AI wrote, third-party tools, what is simulated or estimated); `docs/demo-output.json` for regenerating the explainer page later (done) | all of the above |
| 14 | `pvsc prices refresh` from the Kroger API (Certification host for now); cut first | task_c055f58d |
| 15 | Reviews: GPT Astra (Codex) and Gemini 4 Neon (agy, plan mode) on the build; one Claude review of the final diff | task_1634fb3e |

Not code, and for you to approve when it comes: the public GitHub repo with the topic `relate`, and the video of up to two minutes. Deadline: Friday 2026-12-11, 18:00 Pacific.
