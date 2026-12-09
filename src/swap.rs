//! Substitutions as graph paths: what in stock could take the place of one
//! need of a planned meal, and the swap itself.
//!
//! The candidates are the graph question in `queries/6-substitute.cypher`,
//! run as it is: lots of the need's slot in the kitchen and in date on the
//! meal's day, within the dish's minutes, allowed by the diet and the
//! dislikes down their `MADE_FROM` chain, with servings free of the other
//! planned meals' `PLANS_TO_USE` holds, ranked by their strong `PAIRS_WITH`
//! links to the rest of the dish, then due first. When nothing fits, the
//! answer names one purchase instead.
//!
//! A swap is kept in the graph as `(Meal)-[:SWAP {need, slot}]->(Lot)`, so
//! the one allocation (`shop::reserve`, rewritten after every write) gives
//! the need that lot while it can serve the meal, and `ate --meal` takes it
//! for the need.

use serde_json::{Value as Json, json};

use crate::demo::SUBSTITUTE;
use crate::error::{Error, Result};
use crate::store::Store;
use crate::{plan, profile, shop};

/// The question's parameters from the profile: the household's servings,
/// the diet's excluded animal kinds and the store for a purchase, the one the
/// trip for the planned meal's date shops at (the premium store in a premium
/// week).
pub fn params(store: &mut Store, meal: &str, need: &str) -> Result<Json> {
    let w = profile::weights(store)?;
    let row = plan::planned(store, meal)?;
    let date = row["date"].as_str().unwrap_or_default().to_string();
    let shop = shop::trip_store(store, &date, &[row], None, &w)?;
    Ok(
        json!({"meal": meal, "ingredient": need, "servings": w.servings, "excluded": w.excluded, "store": shop}),
    )
}

/// The ranked lots that could take the place of `need` (an ingredient, an
/// `any <slot>` need, or a lot the meal holds for it) in the planned `meal`:
/// the meal and its need, the lots it holds for that need now (`replaces`),
/// the `candidates` best first, and `buy` when none fits.
pub fn candidates(store: &mut Store, meal: &str, need: &str) -> Result<Json> {
    let params = params(store, meal, need)?;
    let rows = store.rows(SUBSTITUTE.cypher, params.clone())?;
    let Some(first) = rows.first() else {
        let needs = store.rows(
            "MATCH (:Meal {id: $id})-[:OF_DISH]->(:Dish)-[n:NEEDS]->(x)
             RETURN CASE WHEN x:Slot THEN 'any ' + n.slot ELSE x.name END AS need ORDER BY need",
            json!({"id": meal}),
        )?;
        let names: Vec<&str> = needs.iter().filter_map(|r| r["need"].as_str()).collect();
        return Err(Error::invalid(
            format!("{need:?} is not a need of {meal}, nor a lot it holds"),
            if names.is_empty() {
                format!("{meal} has no dish: a meal out needs nothing")
            } else {
                format!(
                    "Name one of its needs ({}) or a lot `pvsc plan` shows it holds.",
                    names.join(", ")
                )
            },
        ));
    };
    let fields = [
        "lot",
        "name",
        "ingredient",
        "kind",
        "free_servings",
        "use_by",
        "links",
        "score",
        "link_count",
        "held_by_other",
        "held_by",
    ];
    let candidates: Vec<Json> = rows
        .iter()
        .filter(|r| r["lot"].is_string())
        .enumerate()
        .map(|(k, r)| {
            let mut c = json!({"rank": k + 1});
            for f in fields {
                c[f] = r[f].clone();
            }
            c
        })
        .collect();
    let message = match (candidates.first(), first["buy"].is_object()) {
        (Some(top), _) => format!(
            "{} lot(s) in stock could take the place of {} in {}; {} ({}) pairs best with the rest of the dish.",
            candidates.len(),
            first["need"].as_str().unwrap_or(need),
            first["dish"].as_str().unwrap_or(meal),
            top["name"].as_str().unwrap_or_default(),
            top["lot"].as_str().unwrap_or_default(),
        ),
        (None, true) => format!(
            "Nothing in stock fits; {} is the best-paired {} without the servings free in stock.",
            first["buy"]["ingredient"].as_str().unwrap_or_default(),
            first["slot"].as_str().unwrap_or_default(),
        ),
        (None, false) => "Nothing in stock fits, and nothing to buy fits the diet, the dislikes and the dish's minutes.".to_string(),
    };
    Ok(json!({
        "meal": first["meal"], "date": first["date"], "time": first["time"], "dish": first["dish"],
        "need": first["need"], "slot": first["slot"], "servings": first["servings"], "replaces": first["replaces"],
        "candidates": candidates,
        "buy": first["buy"],
        "message": message,
        "question": {"title": SUBSTITUTE.title, "file": SUBSTITUTE.file, "params": params},
    }))
}

/// What the meal holds, per need: `{need, lot, servings}`.
fn holds(store: &mut Store, meal: &str) -> Result<Json> {
    let rows = store.rows(
        "MATCH (:Meal {id: $id})-[r:PLANS_TO_USE]->(l:Lot)
         RETURN r.need AS need, l.id AS lot, r.servings AS servings ORDER BY need, lot",
        json!({"id": meal}),
    )?;
    Ok(json!(rows))
}

/// Put the lot `lot` in the place of `need` in the planned `meal`: the lot
/// must be one of `candidates`. The swap is kept as `(Meal)-[:SWAP]->(Lot)`
/// (replacing an earlier swap of the same need) and the reservations are
/// rewritten. Answers the swap, what the meal held before and after, and
/// what it did to the PCSV list of the trip on `date`.
pub fn swap(store: &mut Store, meal: &str, need: &str, lot: &str, date: &str) -> Result<Json> {
    let found = candidates(store, meal, need)?;
    let Some(chosen) = found["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["lot"] == lot)
        .cloned()
    else {
        return Err(Error::invalid(
            format!(
                "{lot} cannot take the place of {} in {meal}",
                found["need"].as_str().unwrap_or(need)
            ),
            format!(
                "Pick a lot from `pvsc swap {meal} {need:?}`: in stock and in date on the meal's day, free of other meals' holds, within the diet and the dislikes."
            ),
        ));
    };
    let need = found["need"].as_str().unwrap_or(need).to_string();
    let before_list = shop::planned_list(store, date, None)?;
    let before = holds(store, meal)?;
    store.run(
        "MATCH (:Meal {id: $id})-[s:SWAP {need: $need}]->(:Lot) DELETE s",
        json!({"id": meal, "need": need}),
    )?;
    store.run(
        "MATCH (m:Meal {id: $id}), (l:Lot {id: $lot}) CREATE (m)-[:SWAP {need: $need, slot: $slot}]->(l)",
        json!({"id": meal, "lot": lot, "need": need, "slot": found["slot"]}),
    )?;
    shop::reserve(store, date)?;
    let after = holds(store, meal)?;
    let held: f64 = after
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["need"] == need.as_str() && h["lot"] == lot)
        .map(|h| h["servings"].as_f64().unwrap_or(0.0))
        .sum();
    if held + 1e-9 < found["servings"].as_f64().unwrap_or(0.0) {
        return Err(Error::invalid(
            format!("the allocation gave {lot} only {held} serving(s) for {need} in {meal}"),
            "Pick another candidate from `pvsc swap`.",
        ));
    }
    let after_list = shop::planned_list(store, date, None)?;
    let mut answer = shop::list_change(&before_list, &after_list);
    answer["swap"] = json!({
        "meal": meal, "date": found["date"], "dish": found["dish"], "need": need, "slot": found["slot"],
        "servings": found["servings"], "from": found["replaces"], "to": chosen,
    });
    answer["reserved_before"] = before;
    answer["reserved_after"] = after;
    answer["trip"] = after_list["trip"].clone();
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitchen::{self, NewLot};
    use crate::meals::{self, Leftover, Shortfall};
    use crate::testing::kitchen_with;

    fn add(store: &mut Store, ingredient: &str, date: &str, qty: f64) -> String {
        let lots = kitchen::add(
            store,
            NewLot {
                ingredient,
                date: Some(date),
                qty: Some(qty),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(lots.len(), 1, "one pack or less: one lot");
        lots[0]["lot"].as_str().unwrap().to_string()
    }

    fn lots(answer: &Json) -> Vec<String> {
        answer["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["lot"].as_str().unwrap().to_string())
            .collect()
    }

    /// A rice bowl on 2027-01-05 (any protein, rice, any sauce, any
    /// vegetable) with rice, soy sauce and bok choy, and the proteins given.
    fn rice_bowl(proteins: &[&str]) -> (Store, String) {
        let mut store = kitchen_with(&[
            ("rice", "2027-01-04"),
            ("soy sauce", "2027-01-04"),
            ("bok choy", "2027-01-04"),
        ]);
        for p in proteins {
            add(&mut store, p, "2027-01-04", 1.0);
        }
        let meal = plan::add(&mut store, "rice bowl", "2027-01-05", Some("dinner")).unwrap();
        shop::reserve(&mut store, "2027-01-04").unwrap();
        (store, meal["meal"].as_str().unwrap().to_string())
    }

    /// The lot the meal holds for its any-protein need.
    fn protein_of(store: &mut Store, meal: &str) -> Json {
        store
            .scalar("MATCH (:Meal {id: $m})-[:PLANS_TO_USE {need: 'any protein'}]->(l:Lot) RETURN collect(l.id)", json!({"m": meal}))
            .unwrap()
    }

    /// Make the meal hold `lot` for its protein: a swap unless it already does.
    fn hold(store: &mut Store, meal: &str, lot: &str) {
        if protein_of(store, meal) != json!([lot]) {
            swap(store, meal, "any protein", lot, "2027-01-04").unwrap();
        }
        assert_eq!(protein_of(store, meal), json!([lot]));
    }

    #[test]
    fn candidates_rank_by_their_pairing_links_to_the_rest_of_the_dish() {
        let (mut store, meal) = rice_bowl(&[
            "chicken thighs",
            "firm tofu",
            "eggs",
            "canned chickpeas",
            "salmon fillets",
        ]);
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert_eq!(found["need"], "any protein");
        let held = found["replaces"][0]["lot"].as_str().unwrap().to_string();
        let cands = found["candidates"].as_array().unwrap();
        assert!(cands.len() >= 3, "{found}");
        assert!(
            !lots(&found).contains(&held),
            "the lot it holds is not its own substitute"
        );
        // The rank is the sum of the strong links to rice, soy sauce and bok
        // choy, then their count, as the graph holds them.
        let mut scores = Vec::new();
        for c in cands {
            let sum = store
                .scalar(
                    "MATCH (:Ingredient {name: $a})-[p:PAIRS_WITH]-(o:Ingredient)
                     WHERE o.name IN ['rice', 'soy sauce', 'bok choy'] RETURN coalesce(sum(p.score), 0.0)",
                    json!({"a": c["ingredient"]}),
                )
                .unwrap()
                .as_f64()
                .unwrap();
            assert!((sum - c["score"].as_f64().unwrap()).abs() < 1e-9, "{c}");
            assert_eq!(
                c["links"].as_array().unwrap().len() as i64,
                c["link_count"].as_i64().unwrap()
            );
            for l in c["links"].as_array().unwrap() {
                assert_eq!(
                    l["path"][0], c["ingredient"],
                    "a link starts at the candidate: {l}"
                );
            }
            scores.push(sum);
        }
        assert!(
            scores.windows(2).all(|w| w[0] >= w[1]),
            "best paired first: {scores:?}"
        );
        assert!(
            scores[0] > *scores.last().unwrap(),
            "the links tell the candidates apart: {scores:?}"
        );
        assert!(found["buy"].is_null(), "stock fits, so nothing to buy");
    }

    #[test]
    fn a_lot_held_by_another_meal_is_left_out_unless_it_has_servings_to_spare() {
        // Two rice bowls; one serving of chickpeas and three of tofu.
        let (mut store, a) = rice_bowl(&[]);
        add(&mut store, "rice", "2027-01-04", 1.0);
        add(&mut store, "bok choy", "2027-01-04", 1.0);
        let chickpeas = add(&mut store, "canned chickpeas", "2027-01-04", 0.5);
        let tofu = add(&mut store, "firm tofu", "2027-01-04", 1.0);
        let b = plan::add(&mut store, "rice bowl", "2027-01-05", Some("lunch")).unwrap()["meal"]
            .as_str()
            .unwrap()
            .to_string();
        shop::reserve(&mut store, "2027-01-04").unwrap();
        // The dinner holds the only serving of chickpeas; the lunch tofu.
        hold(&mut store, &a, &chickpeas);
        assert_eq!(protein_of(&mut store, &b), json!([tofu]));
        let for_lunch = candidates(&mut store, &b, "any protein").unwrap();
        assert!(
            !lots(&for_lunch).contains(&chickpeas),
            "the dinner holds all of the chickpeas: {for_lunch}"
        );
        assert!(
            for_lunch["candidates"].as_array().unwrap().is_empty() && for_lunch["buy"].is_object(),
            "{for_lunch}"
        );
        // Tofu has two servings beyond the one the lunch holds: the dinner
        // could take them, and the answer says who holds the rest.
        let for_dinner = candidates(&mut store, &a, "any protein").unwrap();
        let c = for_dinner["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["lot"] == tofu.as_str())
            .expect("tofu has servings to spare");
        assert_eq!(c["held_by_other"], true, "{c}");
        assert_eq!(c["held_by"], json!([{"meal": b, "servings": 1.0}]));
        assert_eq!(c["free_servings"], json!(2.0));
    }

    #[test]
    fn diet_and_dislikes_reach_down_a_leftover_chain() {
        // A leftover of a leftover: chicken and rice, then that again.
        let (mut store, meal) = rice_bowl(&["firm tofu"]);
        let chicken = add(&mut store, "chicken thighs", "2027-01-01", 1.0);
        let rice = add(&mut store, "rice", "2027-01-01", 1.0);
        let first = meals::ate(
            &mut store,
            &[chicken.clone(), rice.clone()],
            "2027-01-02",
            Some("dinner"),
            None,
            Some(&Leftover {
                name: "chicken rice",
                servings: 2.0,
                slot: Some("protein"),
                ..Default::default()
            }),
        )
        .unwrap();
        let first_lot = first["leftover"]["lot"].as_str().unwrap().to_string();
        let second = meals::ate(
            &mut store,
            std::slice::from_ref(&first_lot),
            "2027-01-03",
            Some("lunch"),
            None,
            Some(&Leftover {
                name: "chicken rice soup",
                servings: 1.0,
                slot: Some("protein"),
                ..Default::default()
            }),
        )
        .unwrap();
        let soup = second["leftover"]["lot"].as_str().unwrap().to_string();
        shop::reserve(&mut store, "2027-01-04").unwrap();
        let tofu = store.scalar("MATCH (l:Lot)-[:IS]->(:Product)-[:OF]->(:Ingredient {name: 'firm tofu'}) RETURN l.id", Json::Null).unwrap();
        hold(&mut store, &meal, tofu.as_str().unwrap());
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert!(
            lots(&found).contains(&soup),
            "the soup is a candidate at first: {found}"
        );

        // A vegetarian diet leaves out the chicken two leftovers down.
        let diet = |s: &mut Store, d: &str| {
            profile::set(
                s,
                &profile::Answers {
                    diet: Some(d),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        diet(&mut store, "vegetarian");
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert!(
            !lots(&found).contains(&soup) && !lots(&found).contains(&chicken),
            "{found}"
        );
        assert_eq!(
            found["question"]["params"]["excluded"],
            json!(["meat", "fish"])
        );

        // Back to omnivore, but disliking chicken thighs does the same.
        diet(&mut store, "omnivore");
        assert!(lots(&candidates(&mut store, &meal, "any protein").unwrap()).contains(&soup));
        crate::learning::dislike(&mut store, "chicken thighs").unwrap();
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert!(
            !lots(&found).contains(&soup) && !lots(&found).contains(&chicken),
            "{found}"
        );
    }

    #[test]
    fn swap_moves_the_reservation_and_it_holds_through_later_writes() {
        let (mut store, meal) = rice_bowl(&["chicken thighs", "firm tofu", "eggs"]);
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        let old = found["replaces"][0]["lot"].as_str().unwrap().to_string();
        // The candidate due last, so only the swap keeps it in the meal.
        let last = found["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .max_by_key(|c| c["use_by"].as_str().unwrap().to_string())
            .unwrap();
        assert!(last["use_by"].as_str().unwrap() > "2027-01-06", "{last}");
        let top = last["lot"].as_str().unwrap().to_string();
        assert_ne!(old, top);
        // Name the need by the lot it holds.
        let swapped = swap(&mut store, &meal, &old, &top, "2027-01-04").unwrap();
        assert_eq!(swapped["swap"]["need"], "any protein");
        assert_eq!(swapped["swap"]["from"][0]["lot"], old.as_str());
        assert_eq!(swapped["swap"]["to"]["lot"], top.as_str());
        assert!(
            swapped["dropped"].is_array()
                && swapped["added"].is_array()
                && swapped["freed"].is_array()
        );
        let protein = |s: &mut Store| {
            s.scalar("MATCH (:Meal {id: $m})-[r:PLANS_TO_USE {need: 'any protein'}]->(l:Lot) RETURN collect(l.id)", json!({"m": meal})).unwrap()
        };
        assert_eq!(protein(&mut store), json!([top]));
        // Another write rewrites every reservation: the swap stays.
        // Ground beef is due first: unswapped, the need would take it.
        add(&mut store, "ground beef", "2027-01-04", 1.0);
        shop::reserve(&mut store, "2027-01-04").unwrap();
        assert_eq!(protein(&mut store), json!([top]));
        // A lot that is not a candidate is refused, and changes nothing.
        let err = swap(
            &mut store,
            &meal,
            "any protein",
            &old.replace("lot-", "lot-9"),
            "2027-01-04",
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        // The meal is eaten from what it holds, the swapped lot included.
        let held: Vec<String> = store
            .rows("MATCH (:Meal {id: $m})-[:PLANS_TO_USE]->(l:Lot) RETURN DISTINCT l.id AS lot ORDER BY lot", json!({"m": meal}))
            .unwrap()
            .iter()
            .map(|r| r["lot"].as_str().unwrap().to_string())
            .collect();
        let eaten = meals::ate_planned(
            &mut store,
            &meal,
            &held,
            "2027-01-05",
            None,
            None,
            None,
            Shortfall::Refuse,
        )
        .unwrap();
        assert!(eaten["used"].to_string().contains(&top), "{eaten:?}");
    }

    #[test]
    fn nothing_in_stock_fits_so_it_names_a_purchase() {
        let (mut store, meal) = rice_bowl(&["firm tofu"]);
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert!(
            found["candidates"].as_array().unwrap().is_empty(),
            "{found}"
        );
        let buy = &found["buy"];
        assert!(
            buy["ingredient"].is_string() && buy["price"].is_number(),
            "{found}"
        );
        let in_stock = store
            .scalar(
                "MATCH (:Ingredient {name: $i})<-[:OF]-(:Product)<-[:IS]-(l:Lot) WHERE l.servings_left > 0 RETURN count(l)",
                json!({"i": buy["ingredient"]}),
            )
            .unwrap();
        assert_eq!(in_stock, json!(0), "the purchase is not in stock");
    }

    #[test]
    fn a_purchase_in_a_premium_week_is_priced_at_the_premium_store() {
        let sold_at = |store: &mut Store, found: &Json| {
            store
                .scalar(
                    "MATCH (s:Store)-[:SELLS]->(:Product {id: $p}) RETURN s.name",
                    json!({"p": found["buy"]["product"]}),
                )
                .unwrap()
        };
        let (mut store, meal) = rice_bowl(&["firm tofu"]);
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert_eq!(sold_at(&mut store, &found), json!("Kroger"), "{found}");
        store
            .run(
                "MATCH (w:Week {start: date('2027-01-04')}) SET w.mode = 'premium'",
                Json::Null,
            )
            .unwrap();
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert_eq!(found["question"]["params"]["store"], "Whole Foods");
        assert_eq!(sold_at(&mut store, &found), json!("Whole Foods"), "{found}");
    }

    #[test]
    fn the_query_file_runs_on_a_read_only_store() {
        let dir = std::env::temp_dir().join(format!("pvsc-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("t.rl");
        let path = path.to_str().unwrap();
        let mut store = Store::open(path).unwrap();
        crate::demo::load_committed(&mut store).unwrap();
        for p in [
            "rice",
            "soy sauce",
            "bok choy",
            "chicken thighs",
            "firm tofu",
        ] {
            add(&mut store, p, "2027-01-04", 1.0);
        }
        let meal =
            plan::add(&mut store, "rice bowl", "2027-01-05", Some("dinner")).unwrap()["meal"]
                .as_str()
                .unwrap()
                .to_string();
        shop::reserve(&mut store, "2027-01-04").unwrap();
        store.close().unwrap();
        let before = std::fs::read(path).unwrap();
        let mut store = Store::open_read_only(path).unwrap();
        let found = candidates(&mut store, &meal, "any protein").unwrap();
        assert_eq!(found["candidates"].as_array().unwrap().len(), 1, "{found}");
        store.close().unwrap();
        assert!(
            std::fs::read(path).unwrap() == before,
            "the read changed the store"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
