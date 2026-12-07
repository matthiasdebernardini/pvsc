// 1. Follow the grocery loop.
// For each thing bought on a trip, on or before $today: the meals it fed,
// directly or through a chain of leftovers of any length (a leftover is
// MADE_FROM the lots it came from), how many of those meals came on or after
// the next trip, and what happened to the rest, in the lot itself or in any
// leftover down its chain: binned, still in stock (named), or past its
// use-by and not binned.
// A path of unknown length: SQL would need a recursive query.
//
// fate, first that holds:
//   never eaten: 'never eaten, some binned' (some or all of the lot itself
//   binned), 'binned as a leftover' (a leftover made from it binned),
//   'expired, not binned', 'not eaten yet';
//   eaten: 'eaten, part binned', 'eaten, rest expired, not binned',
//   'eaten, some still in stock', 'eaten'.
//
// Parameters:
//   $today  the day to judge "still in stock" from, "YYYY-MM-DD"
//
// relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' < queries/1-grocery-loop.cypher
MATCH (t:Trip)-[b:BOUGHT]->(l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
WHERE l.bought <= date($today)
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
// What is left of it, in the lot itself or down its leftover chain.
WITH t, b, l, i, next, fed, after_next_trip,
     COUNT { MATCH (l)<-[:MADE_FROM*1..]-(d:Lot) WHERE d.binned > 0 RETURN DISTINCT d } AS leftovers_binned,
     COLLECT { MATCH (l)<-[:MADE_FROM*0..]-(d:Lot)
               WHERE d.servings_left > 0 AND d.use_by >= date($today)
               RETURN DISTINCT {lot: d.id, name: coalesce(d.name, i.name), servings_left: d.servings_left, use_by: toString(d.use_by)} } AS in_stock,
     COLLECT { MATCH (l)<-[:MADE_FROM*0..]-(d:Lot)
               WHERE d.servings_left > 0 AND d.use_by < date($today)
               RETURN DISTINCT {lot: d.id, name: coalesce(d.name, i.name), servings_left: d.servings_left, use_by: toString(d.use_by)} } AS expired
WITH t, b, l, i, next, fed, after_next_trip, leftovers_binned, in_stock, expired,
     coalesce(l.binned, 0.0) > 0 OR leftovers_binned > 0 AS some_binned
RETURN t.id AS trip, toString(t.date) AS bought_on, i.name AS bought, l.id AS lot,
       b.servings AS servings, b.price AS price,
       size(fed) AS meals, fed, after_next_trip, toString(next.date) AS next_trip,
       coalesce(l.binned, 0.0) AS binned, leftovers_binned, l.servings_left AS left, in_stock, expired,
       CASE
         WHEN size(fed) = 0 AND coalesce(l.binned, 0.0) > 0 THEN 'never eaten, some binned'
         WHEN size(fed) = 0 AND leftovers_binned > 0 THEN 'binned as a leftover'
         WHEN size(fed) = 0 AND size(expired) > 0 THEN 'expired, not binned'
         WHEN size(fed) = 0 THEN 'not eaten yet'
         WHEN some_binned THEN 'eaten, part binned'
         WHEN size(expired) > 0 THEN 'eaten, rest expired, not binned'
         WHEN size(in_stock) > 0 THEN 'eaten, some still in stock'
         ELSE 'eaten'
       END AS fate
// Lot ids in number order: lot-9 before lot-10.
ORDER BY bought_on, size(lot), lot
