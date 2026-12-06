// 2. Use it up.
// For each lot due within $days days of $today: what in stock goes with it
// through strong pairing links (PAIRS_WITH exists only for strong pairs),
// the PCSV slots still missing for a meal, and the one purchase at $store
// that fills the most important missing slot, best paired with the lot,
// then cheapest. `completes` is true when stock already makes a full
// protein, carb, vegetable and sauce meal, or that one purchase does.
// Disliked ingredients are skipped.
//
// Parameters:
//   $today  "YYYY-MM-DD"
//   $days   how many days ahead counts as due, 2 in the app
//   $store  "Kroger" or "Whole Foods"
//
// relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' --param days=2 --param 'store="Kroger"' < queries/2-use-it-up.cypher
MATCH (l:Lot)-[:IS|OF|PROVIDES*1..2]->(e:Ingredient)
WHERE l.servings_left > 0 AND l.use_by >= date($today)
  AND l.use_by <= date($today) + duration({days: $days})
WITH l, e, coalesce(l.slot, e.slot) AS slot
OPTIONAL CALL (l, e, slot) {
  MATCH (e)-[r:PAIRS_WITH]-(o:Ingredient)<-[:IS|OF|PROVIDES*1..2]-(s:Lot)
  WHERE s <> l AND s.servings_left > 0 AND s.use_by >= date($today)
    AND coalesce(s.slot, o.slot) <> slot AND o.slot <> 'seasoning'
    AND NOT EXISTS { MATCH (:Person)-[:DISLIKES]->(o) }
  WITH o, coalesce(s.slot, o.slot) AS oslot, r.score AS score, min(s.use_by) AS due
  ORDER BY score DESC, o.name
  RETURN collect({ingredient: o.name, slot: oslot, score: score, use_by: toString(due)}) AS with_stock
}
WITH l, e, slot, with_stock,
     [x IN ['protein', 'carb', 'vegetable', 'sauce']
      WHERE x <> slot AND NOT x IN [w IN with_stock | w.slot]] AS missing
OPTIONAL CALL (e, missing) {
  MATCH (e)-[r:PAIRS_WITH]-(b:Ingredient)<-[:OF]-(p:Product)<-[:SELLS]-(:Store {name: $store})
  WHERE size(missing) > 0 AND b.slot = missing[0]
    AND NOT EXISTS { MATCH (:Person)-[:DISLIKES]->(b) }
  RETURN {ingredient: b.name, slot: b.slot, score: r.score, product: p.brand, price: p.price} AS buy
  ORDER BY r.score DESC, p.price, b.name
  LIMIT 1
}
RETURN l.id AS lot, coalesce(l.name, e.name) AS use_up, slot, toString(l.use_by) AS use_by,
       l.servings_left AS servings_left, with_stock, missing, buy,
       size(missing) = 0 OR (buy IS NOT NULL AND size(missing) = 1) AS completes
ORDER BY use_by, lot
