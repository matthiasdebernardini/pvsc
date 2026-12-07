// 6. Substitute.
// For one need of a planned meal, the lots in stock that could take its
// place. $ingredient names the need: a named ingredient of the dish ("rice"),
// an "any <slot>" need ("any sauce"), or a lot the meal holds for it, by id
// ("lot-47") or by its ingredient or leftover name ("coconut milk").
//
// A candidate is a lot in the need's slot that the meal does not already
// hold: in the kitchen on the meal's day and in date then, within the dish's
// minutes, not of an animal kind the diet leaves out nor disliked, in itself
// or anywhere down its MADE_FROM chain, and with servings enough for the
// need once the other planned meals' PLANS_TO_USE holds on it are taken off
// (`free`). Candidates rank by their strong PAIRS_WITH links to the dish's
// other ingredients (its named ones and the bought ingredients down the
// MADE_FROM chain of each lot it holds for its other needs): the sum of the
// scores, then the count of links, then due first. A leftover candidate pairs
// through the bought ingredients down its own MADE_FROM chain, and each
// distinct pair of ingredients counts once. `links` lists each link as a
// path: the candidate (a leftover, then the ingredient it pairs as), then
// the other ingredient (then the leftover the meal holds it in, if any).
// `held_by_other` says another planned meal holds part of the lot.
// When nothing in stock fits, one row with a null lot and `buy`: the
// ingredient of the slot, other than the need's own and what the meal holds
// for it, that pairs best with the rest of the dish (within
// the diet, the dislikes and the dish's minutes), at its cheapest product at
// $store, unless its lots in the kitchen on the meal's day have the servings
// free for the need already.
//
// Parameters:
//   $meal        a planned meal id, like "meal-113"
//   $ingredient  the need: an ingredient name, "any <slot>", or a lot id the meal holds
//   $servings    servings each person eats: the household, 1 by default
//   $excluded    the animal kinds the diet leaves out, [] for an omnivore
//   $store       "Kroger" or "Whole Foods", for the purchase when nothing fits
//
// relate query --database data/pvsc.rl --read-only --param 'meal="meal-113"' --param 'ingredient="coconut milk"' --param servings=1.0 --param 'excluded=[]' --param 'store="Kroger"' < queries/6-substitute.cypher
MATCH (m:Meal {id: $meal, status: 'planned'})-[:OF_DISH]->(d:Dish)-[n:NEEDS]->(x)
WITH m, d, n, x, CASE WHEN x:Slot THEN 'any ' + n.slot ELSE x.name END AS need
WHERE need = $ingredient
   OR EXISTS { MATCH (m)-[r:PLANS_TO_USE]->(h:Lot)-[:IS|OF|PROVIDES*1..2]->(hi:Ingredient)
               WHERE r.need = need AND (h.id = $ingredient OR hi.name = $ingredient OR h.name = $ingredient) }
// One need: a named one before an any-slot one.
WITH m, d, n, x, need ORDER BY x:Slot, need LIMIT 1
WITH m, d, n, x, need,
     n.servings * $servings
       + CASE WHEN x:Ingredient AND x.name IN coalesce(d.leftover_from, []) THEN d.leftover_servings ELSE 0.0 END AS wanted,
     [(m)-[r:PLANS_TO_USE]->(h:Lot) WHERE r.need = need | {lot: h.id, servings: r.servings}] AS replaces,
     [(d)-[:NEEDS]->(y:Ingredient) WHERE y <> x | {ingredient: y, via: null}]
       + [(m)-[r:PLANS_TO_USE]->(h:Lot)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(y:Ingredient) WHERE r.need <> need
          | {ingredient: y, via: CASE WHEN h.kind = 'leftover' THEN h.name END}] AS rest
// The dish's other ingredients, each once: as the dish names it, else in the first lot that holds it.
WITH m, d, n, x, need, wanted, replaces,
     reduce(acc = [], y IN rest | CASE WHEN y.ingredient IN [a IN acc | a.ingredient] THEN acc ELSE acc + [y] END) AS others
CALL (m, d, n, need, wanted, others) {
  MATCH (c:Lot)-[:IS|OF|PROVIDES*1..2]->(ci:Ingredient)
  WHERE coalesce(c.slot, ci.slot) = n.slot
    AND c.servings_left > 0 AND c.use_by >= m.date AND coalesce(c.bought, c.made) <= m.date
    AND coalesce(c.minutes, ci.minutes) <= d.minutes
    AND NOT EXISTS { MATCH (m)-[:PLANS_TO_USE]->(c) }
    AND NOT ci.animal IN $excluded
    AND NOT EXISTS { MATCH (c)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }
    AND NOT EXISTS { MATCH (c)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person) }
  WITH m, c, ci, others,
       [(o:Meal {status: 'planned'})-[r:PLANS_TO_USE]->(c) WHERE o <> m | {meal: o.id, servings: r.servings}] AS holds
  WITH m, c, ci, others, holds, c.servings_left - reduce(s = 0.0, h IN holds | s + h.servings) AS free
  WHERE free >= wanted - 0.000000001
  WITH c, ci, holds, free, others,
       COLLECT { MATCH (c)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(b:Ingredient) RETURN DISTINCT b } AS sources
  WITH c, ci, holds, free,
       COLLECT { UNWIND CASE WHEN size(sources) = 0 THEN [ci] ELSE sources END AS s
                 UNWIND others AS o
                 MATCH (s)-[p:PAIRS_WITH]-(t:Ingredient) WHERE t = o.ingredient
                 WITH s, o, p ORDER BY p.score DESC, s.name, o.ingredient.name
                 RETURN {path: CASE WHEN c.kind = 'leftover' THEN [c.name] ELSE [] END + [s.name, o.ingredient.name]
                               + CASE WHEN o.via IS NULL THEN [] ELSE [o.via] END,
                         score: p.score} } AS links
  WITH c, ci, holds, free, links, reduce(s = 0.0, k IN links | s + k.score) AS score
  ORDER BY score DESC, size(links) DESC, c.use_by, c.id
  RETURN collect({lot: c.id, name: coalesce(c.name, ci.name), ingredient: ci.name, kind: c.kind,
                  free_servings: free, use_by: toString(c.use_by), links: links, score: score,
                  link_count: size(links), held_by_other: size(holds) > 0, held_by: holds}) AS candidates
}
OPTIONAL CALL (m, d, n, x, need, wanted, others, candidates) {
  MATCH (b:Ingredient {slot: n.slot})<-[:OF]-(p:Product)<-[:SELLS]-(:Store {name: $store})
  WHERE size(candidates) = 0 AND b <> x
    AND NOT EXISTS { MATCH (m)-[r:PLANS_TO_USE]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(b) WHERE r.need = need }
    AND NOT b.animal IN $excluded AND b.minutes <= d.minutes
    AND NOT EXISTS { MATCH (:Person)-[:DISLIKES]->(b) }
  // What its lots have free for the meal, after the other planned meals' holds.
  WITH m, wanted, others, b, p,
       reduce(f = 0.0, s IN COLLECT { MATCH (b)<-[:OF]-(:Product)<-[:IS]-(s:Lot)
                                     WHERE s.servings_left > 0 AND s.use_by >= m.date AND s.bought <= m.date
                                       AND NOT EXISTS { MATCH (m)-[:PLANS_TO_USE]->(s) }
                                     RETURN s.servings_left - reduce(t = 0.0, h IN [(o:Meal {status: 'planned'})-[r:PLANS_TO_USE]->(s) WHERE o <> m | r.servings] | t + h) }
              | f + CASE WHEN s > 0.0 THEN s ELSE 0.0 END) AS free
  WHERE free < wanted - 0.000000001
  WITH b, p, COLLECT { UNWIND others AS o
                       MATCH (b)-[q:PAIRS_WITH]-(t:Ingredient) WHERE t = o.ingredient
                       WITH o, q ORDER BY q.score DESC, o.ingredient.name
                       RETURN {path: [b.name, o.ingredient.name] + CASE WHEN o.via IS NULL THEN [] ELSE [o.via] END, score: q.score} } AS links
  WITH b, p, links, reduce(s = 0.0, k IN links | s + k.score) AS score
  RETURN {ingredient: b.name, product: p.id, brand: p.brand, price: p.price, pack_servings: p.servings,
          links: links, score: score} AS buy
  ORDER BY score DESC, size(links) DESC, p.price, b.name
  LIMIT 1
}
UNWIND CASE WHEN size(candidates) = 0 THEN [null] ELSE candidates END AS c
RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, d.name AS dish, need, n.slot AS slot,
       wanted AS servings, replaces, c.lot AS lot, c.name AS name, c.ingredient AS ingredient, c.kind AS kind,
       c.free_servings AS free_servings, c.use_by AS use_by, c.links AS links, c.score AS score,
       c.link_count AS link_count, c.held_by_other AS held_by_other, c.held_by AS held_by, buy
ORDER BY score DESC, link_count DESC, use_by, lot
