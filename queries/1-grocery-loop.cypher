// 1. Follow the grocery loop.
// For each thing bought on a trip: the meals it fed, directly or through a
// chain of leftovers of any length (a leftover is MADE_FROM the lots it came
// from), how many of those meals came on or after the next trip, and what
// happened to the rest: binned, binned as a leftover, or still in stock.
// A path of unknown length: SQL would need a recursive query.
//
// Parameters:
//   $today  the day to judge "still in stock" from, "YYYY-MM-DD"
//
// relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' < queries/1-grocery-loop.cypher
MATCH (t:Trip)-[b:BOUGHT]->(l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
OPTIONAL MATCH (t)-[:NEXT]->(next:Trip)
OPTIONAL MATCH path = (l)<-[:MADE_FROM*0..]-(:Lot)<-[:USED]-(m:Meal)
WITH t, b, l, i, next, m,
     [x IN nodes(path) WHERE x:Lot AND x.kind = 'leftover' | x.name] AS via
// One row per meal, however many paths reach it: the leftovers on any of them.
WITH t, b, l, i, next, m, collect(via) AS vias
WITH t, b, l, i, next, m,
     reduce(acc = [], v IN vias | acc + [x IN coalesce(v, []) WHERE NOT x IN acc]) AS via
ORDER BY m.date, m.seq
WITH t, b, l, i, next,
     collect(DISTINCT CASE WHEN m IS NOT NULL THEN {meal: m.id, date: toString(m.date), time: m.time, via: via} END) AS fed,
     count(DISTINCT CASE WHEN m IS NOT NULL AND next IS NOT NULL AND m.date >= next.date THEN m END) AS after_next_trip
WITH t, b, l, i, next, fed, after_next_trip,
     COUNT { MATCH (l)<-[:MADE_FROM*1..]-(d:Lot) WHERE d.binned > 0 } AS leftovers_binned
RETURN t.id AS trip, toString(t.date) AS bought_on, i.name AS bought, l.id AS lot,
       b.servings AS servings, b.price AS price,
       size(fed) AS meals, fed, after_next_trip, toString(next.date) AS next_trip,
       coalesce(l.binned, 0.0) AS binned, l.servings_left AS left,
       CASE
         WHEN size(fed) = 0 AND coalesce(l.binned, 0.0) > 0 THEN 'binned, never eaten'
         WHEN size(fed) = 0 THEN 'not eaten yet'
         WHEN coalesce(l.binned, 0.0) > 0 OR leftovers_binned > 0 THEN 'eaten, part binned'
         WHEN l.servings_left > 0 AND l.use_by >= date($today) THEN 'eaten, some still in stock'
         ELSE 'eaten'
       END AS fate
ORDER BY bought_on, trip, bought
