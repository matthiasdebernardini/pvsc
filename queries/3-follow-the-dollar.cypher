// 3. Follow the dollar.
// Each trip's spend carried through its lots, down every chain of leftovers
// (a leftover is MADE_FROM servings of the lots it came from, and inherits
// their dollars), to what was eaten, what was binned and what is still in
// stock. A lot's dollars reach a leftover in the share it gave:
// MADE_FROM.servings / source servings, multiplied along the chain. So for
// every trip, eaten + binned + in_stock = paid. `meals` is every meal the
// trip's dollars reached, with the meal's whole cost (what it inherited
// included) and the part that came from this trip. Each figure is rounded to
// cents on its own, so the rounded ones can miss `paid` by a cent;
// `adds_up` checks the sum before rounding.
//
// Parameters: none.
//
// relate query --database data/pvsc.rl --read-only < queries/3-follow-the-dollar.cypher
MATCH (t:Trip)-[:AT]->(s:Store)
CALL (t) {
  MATCH (t)-[:BOUGHT]->(l:Lot)
  MATCH path = (l)<-[:MADE_FROM*0..]-(d:Lot)
  WITH l, d, relationships(path) AS hops, nodes(path) AS chain
  WITH l, d,
       reduce(share = 1.0, k IN range(0, size(hops) - 1) | share * hops[k].servings / chain[k].servings)
         * l.cost / d.servings AS per_serving
  OPTIONAL CALL (d) {
    MATCH (:Meal)-[u:USED]->(d)
    RETURN sum(u.servings) AS used
  }
  RETURN sum(per_serving * coalesce(used, 0.0)) AS eaten,
         sum(CASE WHEN d <> l THEN per_serving * coalesce(used, 0.0) ELSE 0.0 END) AS eaten_as_leftovers,
         sum(per_serving * coalesce(d.binned, 0.0)) AS binned,
         sum(per_serving * d.servings_left) AS in_stock
}
CALL (t) {
  MATCH (t)-[:BOUGHT]->(l:Lot)
  MATCH path = (l)<-[:MADE_FROM*0..]-(d:Lot)<-[u:USED]-(m:Meal)
  WITH m, d, l, u, relationships(path) AS all_hops, nodes(path) AS chain
  WITH m, l, u, d, all_hops[0..size(all_hops) - 1] AS hops, chain
  WITH m, d <> l AS through_leftover,
       u.servings * reduce(share = 1.0, k IN range(0, size(hops) - 1) | share * hops[k].servings / chain[k].servings)
         * l.cost / d.servings AS dollars
  WITH m, sum(dollars) AS from_trip, max(through_leftover) AS through_leftover
  OPTIONAL MATCH (m)-[:OF_DISH]->(dish:Dish)
  WITH m, dish, from_trip, through_leftover ORDER BY m.date, m.seq
  RETURN collect({meal: m.id, date: toString(m.date), time: m.time, dish: dish.name,
                  cost: round(m.cost, 2), from_this_trip: round(from_trip, 2),
                  through_leftover: through_leftover}) AS meals
}
RETURN t.id AS trip, toString(t.date) AS date, t.kind AS kind, s.name AS store,
       round(t.total, 2) AS paid, round(eaten, 2) AS eaten, round(eaten_as_leftovers, 2) AS eaten_as_leftovers,
       round(binned, 2) AS binned, round(in_stock, 2) AS in_stock,
       abs(t.total - (eaten + binned + in_stock)) < 0.005 AS adds_up,
       size(meals) AS meals_fed, meals
ORDER BY date, trip
