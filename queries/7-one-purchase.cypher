// 7. One purchase, start to finish.
// Walk forward from one bought lot: the trip that bought it and the price
// paid; every meal that USED it, with servings and dollars; every leftover
// MADE_FROM it at any depth, and the meals those leftovers fed; the servings
// thrown away (one step per Binning); what is still in stock; and the
// planned meals holding it or its leftovers (PLANS_TO_USE). One row, its
// `steps` in order: what happened, by date (on one day the purchase first,
// then the meals by time, then any binning), then what is in stock now, then
// the planned meals that hold it, by date.
//
// A step: hop (0 the trip; 1 the lot's own uses and the leftovers made
// from it; 2 those leftovers' uses and the leftovers made from them ...),
// kind (bought, eaten, leftover, binned, in stock, held), id (the trip, the
// meal or the lot), date (for in stock, its use-by), time (a meal's, or for
// a leftover the meal's that left it), servings, dollars (the purchase's own
// dollars in it: a leftover inherits the share of the lot it took,
// multiplied down the chain, as in question 3), lot (the lot the step is
// about: for a leftover, the lot it was made from) and name. The
// leaves are eaten, binned and in stock: every dollar paid ends in exactly
// one of them, so `adds_up` checks their sum against the price paid before
// rounding. A leftover step and a held step are not leaves: a leftover's
// dollars go on to its own leaves, and a held serving is still in stock.
//
// Parameters:
//   $lot  a bought lot id, like "lot-7"
//
// relate query --database data/pvsc.rl --read-only --param 'lot="lot-7"' < queries/7-one-purchase.cypher
MATCH (t:Trip)-[b:BOUGHT]->(l:Lot {id: $lot})-[:IS]->(:Product)-[:OF]->(i:Ingredient)
MATCH (t)-[:AT]->(s:Store)
// Every lot the purchase reached, with its dollars in one serving of it.
CALL (l) {
  MATCH path = (l)<-[:MADE_FROM*0..]-(d:Lot)
  WITH d, relationships(path) AS hops, nodes(path) AS chain
  WITH d, size(hops) AS depth,
       reduce(share = 1.0, k IN range(0, size(hops) - 1) | share * hops[k].servings / chain[k].servings) AS share,
       CASE WHEN size(hops) > 0 THEN chain[size(hops) - 1].id END AS parent
  RETURN d, min(depth) AS depth, sum(share) * l.cost / d.servings AS per_serving, collect(DISTINCT parent) AS parents
}
WITH t, b, s, l, i, d, depth, per_serving, parents,
     head(COLLECT { MATCH (m:Meal)-[:LEFT]->(d) RETURN m.time }) AS made_at,
     COLLECT { MATCH (m:Meal)-[u:USED]->(d)
               OPTIONAL MATCH (m)-[:OF_DISH]->(dish:Dish)
               RETURN {hop: depth + 1, kind: 'eaten', id: m.id, date: toString(m.date), time: m.time,
                       servings: u.servings, dollars: per_serving * u.servings, lot: d.id,
                       name: coalesce(dish.name, CASE WHEN m.status = 'out' THEN 'out' ELSE 'pcsv meal' END)} } AS eaten,
     COLLECT { MATCH (bn:Binning)-[:BINNED]->(d)
               RETURN {hop: depth + 1, kind: 'binned', id: d.id, date: toString(bn.date),
                       servings: bn.servings, dollars: per_serving * bn.servings, lot: d.id, name: coalesce(d.name, i.name)} } AS binned,
     COLLECT { MATCH (m:Meal {status: 'planned'})-[p:PLANS_TO_USE]->(d)
               OPTIONAL MATCH (m)-[:OF_DISH]->(dish:Dish)
               RETURN {hop: depth + 1, kind: 'held', id: m.id, date: toString(m.date), time: m.time,
                       servings: p.servings, dollars: per_serving * p.servings, lot: d.id, name: dish.name} } AS held
WITH t, b, s, l, i,
     collect(CASE WHEN depth > 0 THEN
               {hop: depth, kind: 'leftover', id: d.id, date: toString(d.made), time: made_at, servings: d.servings,
                dollars: per_serving * d.servings, lot: parents[0], name: d.name} END) AS leftovers,
     collect(CASE WHEN d.servings_left > 0 THEN
               {hop: depth + 1, kind: 'in stock', id: d.id, date: toString(d.use_by), servings: d.servings_left,
                dollars: per_serving * d.servings_left, lot: d.id, name: coalesce(d.name, i.name)} END) AS stock,
     reduce(acc = [], x IN collect(eaten) | acc + x) AS eaten,
     reduce(acc = [], x IN collect(binned) | acc + x) AS binned,
     reduce(acc = [], x IN collect(held) | acc + x) AS held
WITH t, b, s, l, i, leftovers, eaten, binned, stock, held,
     reduce(sum = 0.0, x IN eaten + binned + stock | sum + x.dollars) AS leaves
// The story: what happened by date (0), then the stock now (1), then the holds by date (2).
UNWIND [{hop: 0, kind: 'bought', id: t.id, date: toString(t.date), servings: b.servings, dollars: b.price,
         lot: l.id, name: i.name + ' at ' + s.name}] + leftovers + eaten + binned + stock + held AS step
WITH t, b, l, i, s, leaves, eaten, binned, stock, held, step,
     CASE step.kind WHEN 'in stock' THEN 1 WHEN 'held' THEN 2 ELSE 0 END AS part,
     CASE step.kind WHEN 'bought' THEN 0 WHEN 'leftover' THEN 2 ELSE 1 END AS within,
     // The purchase comes before any meal of its day; a binning after them.
     CASE WHEN step.kind = 'bought' THEN -1
          ELSE CASE step.time WHEN 'breakfast' THEN 0 WHEN 'lunch' THEN 1 WHEN 'dinner' THEN 2 ELSE 3 END END AS t_order
ORDER BY part, step.date, t_order, within, step.hop, step.id
WITH t, b, l, i, s, leaves, eaten, binned, stock, held,
     collect({hop: step.hop, kind: step.kind, id: step.id, date: step.date, time: step.time, servings: round(step.servings, 3),
              dollars: round(step.dollars, 2), lot: step.lot, name: step.name}) AS steps
RETURN l.id AS lot, i.name AS bought, t.id AS trip, toString(t.date) AS bought_on, s.name AS store,
       b.servings AS servings, round(b.price, 2) AS paid,
       round(reduce(x = 0.0, e IN eaten | x + e.dollars), 2) AS eaten,
       round(reduce(x = 0.0, e IN binned | x + e.dollars), 2) AS binned,
       round(reduce(x = 0.0, e IN stock | x + e.dollars), 2) AS in_stock,
       round(reduce(x = 0.0, e IN held | x + e.dollars), 2) AS held,
       reduce(deepest = 0, x IN steps | CASE WHEN x.kind = 'leftover' AND x.hop > deepest THEN x.hop ELSE deepest END) AS deepest_leftover,
       abs(b.price - leaves) < 0.005 AS adds_up,
       steps
