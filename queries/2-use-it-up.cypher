// 2. Use it up.
// For each lot in the kitchen on $today and due within $days days: what in
// stock goes with it through strong pairing links (PAIRS_WITH exists only
// for strong pairs), the PCSV slots still missing for a meal, and the one
// purchase at $store that fills the most important missing slot, best paired
// with the lot, then cheapest. A leftover pairs through every bought
// ingredient down its MADE_FROM chain (`pairs_as`), and each stock lot shows
// the link it pairs by (`via`). `completes` is true when stock already makes
// a full protein, carb, vegetable and sauce meal, or that one purchase does.
// Stock counts only when it holds the household's servings, fits the diet,
// takes $max minutes or less and is not disliked; the purchase fits the diet
// and the minutes too. Seasoning is not a slot a meal misses, so stock of it
// is not listed. A due lot the diet leaves out, or made from something
// disliked, in itself or down its MADE_FROM chain, is not offered at all.
//
// Parameters:
//   $today     "YYYY-MM-DD"
//   $days      how many days ahead counts as due, 2 in the app
//   $store     "Kroger" or "Whole Foods"
//   $servings  servings a meal takes from a lot: the household, 1 by default
//   $excluded  the animal kinds the diet leaves out, [] for an omnivore,
//              ["meat","fish"] for a vegetarian
//   $max       the longest stock or a purchase may take to cook, in minutes,
//              20 by default
//
// relate query --database data/pvsc.rl --read-only --param 'today="2027-01-04"' --param days=2 --param 'store="Kroger"' --param servings=1.0 --param 'excluded=[]' --param max=20 < queries/2-use-it-up.cypher
MATCH (l:Lot)-[:IS|OF|PROVIDES*1..2]->(e:Ingredient)
WHERE l.servings_left > 0 AND l.use_by >= date($today)
  AND l.use_by <= date($today) + duration({days: $days})
  AND coalesce(l.bought, l.made) <= date($today)
  AND NOT EXISTS { MATCH (l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person) }
  AND NOT e.animal IN $excluded
  AND NOT EXISTS { MATCH (l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }
WITH l, e, coalesce(l.slot, e.slot) AS slot,
     COLLECT { MATCH (l)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(src:Ingredient) RETURN DISTINCT src } AS sources
OPTIONAL CALL (l, slot, sources) {
  MATCH (s:Lot)-[:IS|OF|PROVIDES*1..2]->(o:Ingredient)
  WHERE s <> l AND s.servings_left >= $servings AND s.use_by >= date($today)
    AND coalesce(s.bought, s.made) <= date($today)
    AND coalesce(s.slot, o.slot) <> slot AND coalesce(s.slot, o.slot) <> 'seasoning'
    AND coalesce(s.minutes, o.minutes) <= $max
    AND NOT o.animal IN $excluded
    AND NOT EXISTS { MATCH (s)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }
    AND NOT EXISTS { MATCH (s)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person) }
  UNWIND [(s)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(src:Ingredient) | src] AS theirs
  UNWIND sources AS ours
  MATCH (ours)-[r:PAIRS_WITH]-(theirs)
  WITH s, o, ours, theirs, r ORDER BY r.score DESC, ours.name, theirs.name
  WITH s, o, collect({score: r.score, via: [ours.name, theirs.name]})[0] AS best
  ORDER BY best.score DESC, s.use_by, s.id
  RETURN collect(DISTINCT {lot: s.id, name: coalesce(s.name, o.name), slot: coalesce(s.slot, o.slot), score: best.score,
                  via: best.via, use_by: toString(s.use_by), servings_left: s.servings_left}) AS with_stock
}
WITH l, e, slot, sources, with_stock,
     [x IN ['protein', 'carb', 'vegetable', 'sauce']
      WHERE x <> slot AND NOT x IN [w IN with_stock | w.slot]] AS missing
OPTIONAL CALL (sources, missing) {
  UNWIND sources AS ours
  MATCH (ours)-[r:PAIRS_WITH]-(b:Ingredient)<-[:OF]-(p:Product)<-[:SELLS]-(:Store {name: $store})
  WHERE size(missing) > 0 AND b.slot = missing[0]
    AND NOT b.animal IN $excluded AND b.minutes <= $max
    AND NOT EXISTS { MATCH (:Person)-[:DISLIKES]->(b) }
  RETURN {ingredient: b.name, slot: b.slot, score: r.score, via: ours.name, product: p.brand, price: p.price} AS buy
  ORDER BY r.score DESC, p.price, b.name
  LIMIT 1
}
RETURN l.id AS lot, coalesce(l.name, e.name) AS use_up, slot, toString(l.use_by) AS use_by,
       l.servings_left AS servings_left, [x IN sources | x.name] AS pairs_as, with_stock, missing, buy,
       size(missing) = 0 OR (buy IS NOT NULL AND size(missing) = 1) AS completes
ORDER BY use_by, lot
