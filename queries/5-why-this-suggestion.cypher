// 5. Why this suggestion.
// The path behind one meal `pvsc suggest` offered: its lots in use-by
// order, what each leftover was made from (the bought ingredients down its
// MADE_FROM chain), and the shortest walk over strong PAIRS_WITH links from
// the lot due first to each other lot, staying inside the meal. A lot pairs
// as the bought ingredients down its MADE_FROM chain (a bought lot as its
// own ingredient), at both ends of the walk and at every step of it, so a
// leftover joins the meal through what it was made from. `path` names the
// ingredients walked, `scores` each link's score and `hops` the links; a
// lot that shares a bought ingredient with the lot due first has a path of
// that one ingredient and no hops. A null path means no chain of strong
// links joins them.
//
// Parameters:
//   $lots  the lot ids of one suggested meal, like ["lot-44","lot-53","lot-48","lot-55","lot-6"]
//
// relate query --database data/pvsc.rl --read-only --param 'lots=["lot-44","lot-53","lot-48","lot-55","lot-6"]' < queries/5-why-this-suggestion.cypher
MATCH (l:Lot)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
WHERE l.id IN $lots
WITH l, i, COLLECT { MATCH (l)-[:MADE_FROM*0..]->(:Lot)-[:IS]->(:Product)-[:OF]->(b:Ingredient) RETURN DISTINCT b } AS sources
WITH l, i, CASE WHEN size(sources) = 0 THEN [i] ELSE sources END AS sources
ORDER BY l.use_by, l.id
WITH collect({lot: l, ingredient: i, sources: sources}) AS lots
WITH lots, reduce(acc = [], x IN lots | acc + [s IN x.sources WHERE NOT s IN acc]) AS all
WITH lots, [s IN all | s.name] AS names, lots[0] AS first
UNWIND lots AS x
WITH x, first, names, [s IN x.sources WHERE s IN first.sources] AS shared
OPTIONAL CALL (x, first, names, shared) {
  UNWIND first.sources AS a
  UNWIND x.sources AS b
  WITH a, b WHERE size(shared) = 0
  MATCH p = SHORTEST 1 (a) (()-[:PAIRS_WITH]-(n:Ingredient WHERE n.name IN names))+ (b)
  WITH p, reduce(s = 0.0, r IN relationships(p) | s + r.score) AS total
  RETURN p ORDER BY length(p), total DESC, [n IN nodes(p) | n.name] LIMIT 1
}
WITH x.lot AS l, x.ingredient AS i, first.lot AS due_first, shared, p
RETURN l.id AS lot, coalesce(l.name, i.name) AS name, i.name AS ingredient, coalesce(l.slot, i.slot) AS slot,
       toString(l.use_by) AS use_by, l.kind AS kind,
       COLLECT { MATCH (l)-[:MADE_FROM*1..]->(:Lot)-[:IS]->(:Product)-[:OF]->(b:Ingredient) RETURN DISTINCT b.name } AS made_from,
       due_first.id AS due_first,
       CASE WHEN size(shared) > 0 THEN [shared[0].name] WHEN p IS NULL THEN null ELSE [n IN nodes(p) | n.name] END AS path,
       CASE WHEN size(shared) > 0 THEN [] WHEN p IS NULL THEN null ELSE [r IN relationships(p) | r.score] END AS scores,
       CASE WHEN size(shared) > 0 THEN 0 WHEN p IS NULL THEN null ELSE length(p) END AS hops
ORDER BY use_by, lot
