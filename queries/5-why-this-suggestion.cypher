// 5. Why this suggestion.
// The path behind one meal `pvsc suggest` offered: its lots in use-by
// order, what each leftover was made from (down its MADE_FROM chain to the
// bought ingredients), and from the lot due first the shortest walk over
// strong PAIRS_WITH links to each other ingredient of the meal, staying
// inside the meal. A null path means no chain of strong links joins them.
//
// Parameters:
//   $lots  the lot ids of one suggested meal, like ["lot-49","lot-41","lot-47","lot-52","lot-23"]
//
// relate query --database data/pvsc.rl --read-only --param 'lots=["lot-49","lot-41","lot-47","lot-52","lot-23"]' < queries/5-why-this-suggestion.cypher
MATCH (l:Lot)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
WHERE l.id IN $lots
WITH l, i ORDER BY l.use_by, l.id
WITH collect(l) AS lots, collect(i) AS ingredients
WITH lots, ingredients, [x IN ingredients | x.name] AS names
UNWIND range(0, size(lots) - 1) AS k
WITH lots[k] AS l, ingredients[k] AS i, ingredients[0] AS first, lots[0] AS due_first, names
OPTIONAL MATCH p = SHORTEST 1 (first) (()-[:PAIRS_WITH]-(n:Ingredient WHERE n.name IN names))+ (i)
RETURN l.id AS lot, coalesce(l.name, i.name) AS name, i.name AS ingredient, coalesce(l.slot, i.slot) AS slot,
       toString(l.use_by) AS use_by, l.kind AS kind,
       [(l)-[:MADE_FROM*1..]->(:Lot)-[:IS]->(:Product)-[:OF]->(b:Ingredient) | b.name] AS made_from,
       due_first.id AS due_first,
       CASE WHEN i = first THEN [first.name] ELSE [x IN nodes(p) | x.name] END AS path,
       CASE WHEN i = first THEN [] ELSE [r IN relationships(p) | r.score] END AS scores
ORDER BY use_by, lot
