// 4. Cancel a meal.
// What one planned meal holds: for each need of its dish (a named
// ingredient, or any ingredient of a slot), the lots the meal reserves for it
// (PLANS_TO_USE, the app's one allocation of stock over every planned meal),
// with the servings each holds. For each lot, the other planned meals that
// could use it once it is in the kitchen and before its use-by: a dish that
// needs the lot's ingredient by name in the lot's slot (a bought lot only),
// or any ingredient of the lot's slot within the dish's minutes. A lot the
// diet leaves out or one disliked, in itself or down its MADE_FROM chain,
// has none. Each such meal says whether it already reserves the lot and how
// many servings its need is still `short` beyond what it holds. A lot due
// within a week of the meal that no other planned meal is short of in time
// (`use_sooner`) needs another use once this meal is cancelled; a lot that
// keeps longer waits for a later plan.
// The demo cancels the meal inside a transaction it rolls back, and answers
// the PCSV list before and after beside these rows: the purchases that drop
// off, any that come on, and the dollars saved.
//
// Parameters:
//   $meal      a planned meal id, like "meal-115"
//   $servings  servings each person eats: the household, 1 by default
//   $excluded  the animal kinds the diet leaves out, [] for an omnivore
//
// relate query --database data/pvsc.rl --read-only --param 'meal="meal-115"' --param servings=1.0 --param 'excluded=[]' < queries/4-cancel-a-meal.cypher
MATCH (m:Meal {id: $meal, status: 'planned'})-[:OF_DISH]->(d:Dish)-[n:NEEDS]->(x)
WITH m, d, n, CASE WHEN x:Slot THEN 'any ' + n.slot ELSE x.name END AS need
OPTIONAL CALL (m, need) {
  MATCH (m)-[r:PLANS_TO_USE]->(l:Lot)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
  WHERE r.need = need
  WITH m, r, l, i, coalesce(l.slot, i.slot) AS slot,
       NOT i.animal IN $excluded
         AND NOT EXISTS { MATCH (l)-[:MADE_FROM*]->(:Lot)-[:IS]->(:Product)-[:OF]->(a:Ingredient) WHERE a.animal IN $excluded }
         AND NOT EXISTS { MATCH (l)-[:MADE_FROM*0..]->(:Lot)-[:IS|OF|PROVIDES*1..2]->(:Ingredient)<-[:DISLIKES]-(:Person) } AS fits
  WITH m, r, l, i, slot,
       COLLECT { MATCH (o:Meal {status: 'planned'})-[:OF_DISH]->(od:Dish)-[on:NEEDS]->(y)
                 WHERE fits AND o <> m AND o.date >= coalesce(l.bought, l.made) AND o.date <= l.use_by
                   AND on.slot = slot
                   AND ((y:Slot AND coalesce(l.minutes, i.minutes) <= od.minutes) OR (y = i AND l.kind = 'bought'))
                 WITH o, od, CASE WHEN y:Slot THEN 'any ' + on.slot ELSE y.name END AS wants,
                      on.servings * $servings
                        + CASE WHEN y:Ingredient AND y.name IN coalesce(od.leftover_from, []) THEN od.leftover_servings ELSE 0.0 END AS wanted
                 WITH DISTINCT o, od, wants, wanted,
                      CASE o.time WHEN 'breakfast' THEN 0 WHEN 'lunch' THEN 1 ELSE 2 END AS t
                 WITH o, od, wants, t,
                      wanted - reduce(s = 0.0, h IN [(o)-[q:PLANS_TO_USE]->(:Lot) WHERE q.need = wants | q.servings] | s + h) AS short
                 ORDER BY o.date, t, o.id
                 RETURN {meal: o.id, date: toString(o.date), time: o.time, dish: od.name, need: wants,
                         reserves: EXISTS { MATCH (o)-[:PLANS_TO_USE]->(l) },
                         short: CASE WHEN short > 0.000000001 THEN round(short, 3) ELSE 0.0 END} } AS others
  ORDER BY l.use_by, l.id
  RETURN collect({lot: l.id, ingredient: coalesce(l.name, i.name), slot: slot, use_by: toString(l.use_by),
                  servings: r.servings, servings_left: l.servings_left,
                  other_planned_meals: others,
                  use_sooner: size([o IN others WHERE o.short > 0]) = 0 AND l.use_by < m.date + duration({days: 7})}) AS holds,
         sum(r.servings) AS held
}
RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, d.name AS dish, n.slot AS slot, need,
       n.servings AS servings_per_person, toFloat(coalesce(held, 0)) AS held, holds
ORDER BY slot, need
