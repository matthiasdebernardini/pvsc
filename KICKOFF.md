This repo is empty except for its setup. Read CLAUDE.md first.

Two sources are in `sources/`.

- `sources/monologue.*`: my spoken brief, what I want built. If it is missing, stop and tell me.
- `sources/video/`: the video the idea comes from, Ethan Chlebowski's "Why Grocery Shopping is bleeding you dry."
  - `breakdown.md`: read this first. It is a summary another agent made: the five ideas, the PCSV framework, the price table for the two stores, the week of meals and the two shopping trips.
  - `transcript_clean.md`: every word of the video, in paragraphs with their times. Where the breakdown and the transcript disagree, the transcript wins.
  - `screenshots/`: 26 frames. Open one only when you need to check a number or a diagram. The main ones are `07_central_market_vs_heb_prices.png`, `11_pcsv_five_questions.png`, `18_grocery_shopping_loop.png`, `20_one_trip_vs_two_trips_experiment.png` and `25_full_week_master_system.png`.

Do these in order.

1. Commit the files that are already here as the first commit.

2. Put my brief and the video transcript into echtpy as meetings. echtpy joins consecutive segments by one speaker into one turn, and each source has one speaker, so as it is each would become a single turn that no task can point into. For each, write a copy in `sources/` in the shape `echtpy meetings add` takes: `id`, `datetime`, `title` and `segments`, each segment with `start`, `end` and `text`, and no `speaker` key. For my brief: one segment per sentence or short run of sentences. For the video: one segment per timed paragraph of `transcript_clean.md`, starting at its time and ending where the next one starts. Do not change a word of the text. Name the speaker in the title. Add both, then show me `echtpy meetings`.

3. Make one echtpy task for each thing the sources ask for, with `echtpy tasks add --from SEGMENT_ID "title"`. From my brief: what I want built. From the video: each rule of the framework that the app must follow. Show me `echtpy tasks`.

4. Write PLAN.md: what the app does, the graph in Relate (the nodes, the links, and a question the graph answers that a table would not), which store mode and why, the demo path that runs with no model key, and the order of work with the task ids each step serves. Commit it, then stop and wait for my go.

When you build: one task at a time, the task id in every commit message, and `echtpy ingest` after every commit. If my brief and the video disagree, my brief wins: tell me where.
