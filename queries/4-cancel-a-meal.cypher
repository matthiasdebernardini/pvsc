// 4. Cancel a meal.
// What one planned meal holds: for each need of its dish (a named
// ingredient, or any ingredient of a slot), the lots in stock and in date on
// the meal's day that could fill it, and how many other planned meals need
// that ingredient by name before the lot's use-by. A lot due within a week
// of the meal that no other planned meal names (`use_sooner`) needs another
// use once this meal is cancelled.
// The demo cancels the meal inside a transaction it rolls back, and answers
// the PCSV list before and after beside these rows: the purchases that drop
// off, any that come on, and the dollars saved.
//
// Parameters:
//   $meal  a planned meal id, like "meal-121"
//
// relate query --database data/pvsc.rl --read-only --param 'meal="meal-121"' < queries/4-cancel-a-meal.cypher
MATCH (m:Meal {id: $meal, status: 'planned'})-[:OF_DISH]->(d:Dish)-[n:NEEDS]->(x)
OPTIONAL CALL (m, n, x) {
  MATCH (l:Lot)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
  WHERE l.servings_left > 0 AND l.use_by >= m.date
    AND CASE WHEN x:Slot THEN coalesce(l.slot, i.slot) = n.slot ELSE i = x END
  WITH l, i,
       COUNT { MATCH (o:Meal {status: 'planned'})-[:OF_DISH]->(:Dish)-[:NEEDS]->(i)
               WHERE o <> m AND o.date <= l.use_by } AS other_meals
  ORDER BY l.use_by, l.id
  RETURN collect({lot: l.id, ingredient: coalesce(l.name, i.name), use_by: toString(l.use_by),
                  servings_left: l.servings_left, other_planned_meals: other_meals,
                  use_sooner: other_meals = 0 AND l.use_by < m.date + duration({days: 7})}) AS stock
}
RETURN m.id AS meal, toString(m.date) AS date, m.time AS time, d.name AS dish, n.slot AS slot,
       CASE WHEN x:Slot THEN 'any ' + n.slot ELSE x.name END AS need,
       n.servings AS servings_per_person, stock
ORDER BY slot, need
