//! Dishes: a small committed set of named meals (`data/dishes.csv`, written by
//! AI for this project). Each dish has an effort (low: an everyday meal of 20
//! minutes or less; high: a weekend project like ramen from scratch), its
//! minutes, and what one batch leaves over, made from which of its named
//! ingredients (ramen's pork broth: the pork bones and the kombu).
//!
//! `(Dish)-[:NEEDS {slot, servings}]->(Ingredient)` names an ingredient the
//! dish needs, servings per person. A need that any ingredient of a slot
//! fills (any protein for tacos) links to that slot's `Slot` node instead:
//! `(Dish)-[:NEEDS {slot, servings}]->(Slot)`. So "does this dish fit these
//! ingredients" is one pattern: every `NEEDS` reaches a chosen ingredient or
//! a slot one of them fills.

use serde_json::{Value as Json, json};

use crate::catalog::SLOTS;
use crate::error::{Error, Result};
use crate::store::{Row, Store};

/// The committed dishes, built into the binary.
pub const BUILT_IN: &str = include_str!("../data/dishes.csv");

/// The effort levels a dish can have.
pub const EFFORTS: &[&str] = &["low", "high"];

/// One need of a dish: servings per person from a slot, of a named ingredient or of any.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Need {
    pub slot: String,
    /// `None`: any ingredient of the slot.
    pub ingredient: Option<String>,
    /// Servings per person.
    pub servings: f64,
}

/// What one batch of a dish leaves besides the meal.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct DishLeftover {
    pub name: String,
    pub slot: String,
    /// Servings of the leftover: it takes that many of each source.
    pub servings: f64,
    /// The named ingredients of the dish it is made from.
    pub from: Vec<String>,
}

/// A dish the planner can put on a day: its effort, its minutes, its needs and its leftover.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Dish {
    pub name: String,
    pub effort: String,
    pub minutes: i64,
    pub leftover: Option<DishLeftover>,
    pub needs: Vec<Need>,
}

/// Parse `data/dishes.csv`: one row per need; `#` lines are comments.
pub fn parse(text: &str) -> Result<Vec<Dish>> {
    let mut reader = csv::ReaderBuilder::new()
        .comment(Some(b'#'))
        .from_reader(text.as_bytes());
    let headers = reader
        .headers()
        .map_err(|e| Error::Csv(e.to_string()))?
        .clone();
    let columns = [
        "dish",
        "effort",
        "minutes",
        "leftover",
        "leftover_slot",
        "leftover_servings",
        "leftover_from",
        "slot",
        "ingredient",
        "servings",
    ];
    let cols: Vec<usize> = columns
        .iter()
        .map(|c| {
            headers
                .iter()
                .position(|h| h == *c)
                .ok_or_else(|| Error::Csv(format!("dishes have no column {c:?}")))
        })
        .collect::<Result<_>>()?;
    let mut out: Vec<Dish> = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| Error::Csv(e.to_string()))?;
        let line = record.position().map(|p| p.line()).unwrap_or(0);
        let get = |c: &str| {
            record
                .get(cols[columns.iter().position(|x| *x == c).unwrap_or(0)])
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let bad = |c: &str, why: &str| Error::Csv(format!("dishes line {line}, column {c}: {why}"));
        let num = |c: &str| -> Result<f64> {
            get(c)
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| bad(c, "must be a finite number above zero"))
        };
        let effort = get("effort");
        if !EFFORTS.contains(&effort.as_str()) {
            return Err(bad("effort", "must be low or high"));
        }
        let minutes = get("minutes")
            .parse::<i64>()
            .ok()
            .filter(|m| *m > 0)
            .ok_or_else(|| bad("minutes", "must be a whole number above zero"))?;
        let leftover = match get("leftover") {
            name if name.is_empty() => None,
            name => {
                let slot = get("leftover_slot");
                if !crate::meals::LEFTOVER_SLOTS.contains(&slot.as_str()) {
                    return Err(bad(
                        "leftover_slot",
                        "must be protein, carb, vegetable or sauce",
                    ));
                }
                let from: Vec<String> = get("leftover_from")
                    .split(';')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect();
                if from.is_empty() {
                    return Err(bad(
                        "leftover_from",
                        "name the ingredients the leftover is made from, separated by ';'",
                    ));
                }
                Some(DishLeftover {
                    name,
                    slot,
                    servings: num("leftover_servings")?,
                    from,
                })
            }
        };
        if leftover.is_none() && !get("leftover_from").is_empty() {
            return Err(bad(
                "leftover_from",
                "a dish with no leftover has nothing to make it from",
            ));
        }
        let slot = get("slot");
        if !SLOTS.contains(&slot.as_str()) {
            return Err(bad("slot", &format!("must be one of {SLOTS:?}")));
        }
        let ingredient = Some(get("ingredient")).filter(|i| !i.is_empty());
        let need = Need {
            slot,
            ingredient,
            servings: num("servings")?,
        };
        let dish = Dish {
            name: get("dish"),
            effort,
            minutes,
            leftover,
            needs: vec![],
        };
        if dish.name.is_empty() {
            return Err(bad("dish", "required"));
        }
        match out.iter_mut().find(|d| d.name == dish.name) {
            Some(existing) => {
                if (Dish {
                    needs: vec![],
                    ..existing.clone()
                }) != dish
                {
                    return Err(bad(
                        "dish",
                        "dish columns differ from an earlier row of the same dish",
                    ));
                }
                existing.needs.push(need);
            }
            None => out.push(Dish {
                needs: vec![need],
                ..dish
            }),
        }
    }
    for d in &out {
        let named = |x: &String| d.needs.iter().any(|n| n.ingredient.as_ref() == Some(x));
        if let Some(missing) = d.leftover.iter().flat_map(|l| &l.from).find(|x| !named(x)) {
            return Err(Error::Csv(format!(
                "dish {:?}: its leftover is made from {missing:?}, which the dish does not name",
                d.name
            )));
        }
    }
    Ok(out)
}

/// Write the dishes and their needs into the graph. Safe to rerun: a dish's
/// needs are replaced. A named ingredient must be in the catalogue, in the
/// slot the need says.
pub fn load(store: &mut Store, dishes: &[Dish]) -> Result<Json> {
    let needs: Vec<Json> = dishes
        .iter()
        .flat_map(|d| d.needs.iter().map(move |n| json!({"dish": d.name, "slot": n.slot, "ingredient": n.ingredient, "servings": n.servings})))
        .collect();
    let wrong = store.rows(
        "UNWIND $needs AS n
         WITH n WHERE n.ingredient IS NOT NULL
         OPTIONAL MATCH (i:Ingredient {name: n.ingredient})
         WITH n, i WHERE i IS NULL OR i.slot <> n.slot
         RETURN n.dish AS dish, n.ingredient AS ingredient, i.slot AS slot",
        json!({"needs": needs}),
    )?;
    if let Some(w) = wrong.first() {
        return Err(Error::Csv(match &w["slot"] {
            Json::Null => format!(
                "dish {} needs {}, which is not in the catalogue",
                w["dish"], w["ingredient"]
            ),
            slot => format!(
                "dish {} needs {} in the wrong slot: the catalogue says {slot}",
                w["dish"], w["ingredient"]
            ),
        }));
    }
    let rows: Vec<Json> = dishes
        .iter()
        .map(|d| {
            let (leftover, leftover_slot, leftover_servings, leftover_from) = match &d.leftover {
                Some(l) => (json!(l.name), json!(l.slot), json!(l.servings), json!(l.from)),
                None => (Json::Null, Json::Null, Json::Null, Json::Null),
            };
            json!({"name": d.name, "props": {"effort": d.effort, "minutes": d.minutes, "leftover": leftover,
                   "leftover_slot": leftover_slot, "leftover_servings": leftover_servings, "leftover_from": leftover_from}})
        })
        .collect();
    store.run(
        "UNWIND $rows AS r
         MERGE (d:Dish {name: r.name})
         SET d += r.props
         WITH d
         OPTIONAL MATCH (d)-[old:NEEDS]->()
         DELETE old",
        json!({"rows": rows}),
    )?;
    store.run(
        "UNWIND $needs AS n
         WITH n WHERE n.ingredient IS NOT NULL
         MATCH (d:Dish {name: n.dish}), (i:Ingredient {name: n.ingredient})
         CREATE (d)-[:NEEDS {slot: n.slot, servings: n.servings}]->(i)",
        json!({"needs": needs}),
    )?;
    store.run(
        "UNWIND $needs AS n
         WITH n WHERE n.ingredient IS NULL
         MATCH (d:Dish {name: n.dish}), (s:Slot {name: n.slot})
         CREATE (d)-[:NEEDS {slot: n.slot, servings: n.servings}]->(s)",
        json!({"needs": needs}),
    )?;
    Ok(json!({"dishes": dishes.len(), "needs": needs.len()}))
}

/// The columns a dish answers. Binds `d`.
const DISH_VIEW: &str = "
    CALL (d) {
      MATCH (d)-[r:NEEDS]->(x)
      WITH r, x ORDER BY r.slot, x.name
      RETURN collect({slot: r.slot, ingredient: CASE WHEN x:Slot THEN null ELSE x.name END, servings: r.servings}) AS needs
    }
    RETURN d.name AS dish, d.effort AS effort, d.minutes AS minutes,
           CASE WHEN d.leftover IS NULL THEN null
                ELSE {name: d.leftover, slot: d.leftover_slot, servings: d.leftover_servings, from: d.leftover_from} END AS leftover,
           needs";

/// Every dish, optionally of one effort, low effort first.
pub fn list(store: &mut Store, effort: Option<&str>) -> Result<Vec<Row>> {
    if let Some(e) = effort
        && !EFFORTS.contains(&e)
    {
        return Err(Error::invalid(
            format!("unknown effort {e:?}"),
            "Use low or high.",
        ));
    }
    store.rows(
        &format!("MATCH (d:Dish) WHERE $effort IS NULL OR d.effort = $effort {DISH_VIEW} ORDER BY effort DESC, minutes, dish"),
        json!({"effort": effort}),
    )
}

/// One dish by name.
pub fn get(store: &mut Store, name: &str) -> Result<Row> {
    let rows = store.rows(
        &format!("MATCH (d:Dish {{name: $name}}) {DISH_VIEW}"),
        json!({"name": name}),
    )?;
    rows.into_iter()
        .next()
        .ok_or_else(|| Error::not_found("dish", name))
}

/// The dish these ingredients make, if one fits: every need of the dish is a
/// named ingredient among `names` or a slot among `slots`, within `max`
/// minutes. Pass only bought ingredients: a leftover already is a dish, so
/// it names none (`suggest` leaves leftovers out). The dish that names the most of them wins, then the one naming
/// the more important slots (protein, carb, vegetable, sauce), then by name.
pub fn fitting(
    store: &mut Store,
    names: &[String],
    slots: &[&str],
    max: i64,
) -> Result<Option<Row>> {
    let rows = store.rows(
        "MATCH (d:Dish) WHERE d.minutes <= $max
         WITH d, [(d)-[r:NEEDS]->(x) | {slot: r.slot, name: x.name, any: x:Slot}] AS needs
         WHERE size(needs) > 0
           AND all(n IN needs WHERE (n.any AND n.slot IN $slots) OR (NOT n.any AND n.name IN $names))
         WITH d, [n IN needs WHERE NOT n.any] AS named
         RETURN d.name AS dish, d.effort AS effort, d.minutes AS minutes, [n IN named | n.name] AS named,
                reduce(t = 0, n IN named | t + CASE n.slot WHEN 'protein' THEN 8 WHEN 'carb' THEN 4
                                                       WHEN 'vegetable' THEN 2 WHEN 'sauce' THEN 1 ELSE 0 END) AS weight
         ORDER BY size(named) DESC, weight DESC, dish LIMIT 1",
        json!({"names": names, "slots": slots, "max": max}),
    )?;
    Ok(rows.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::kitchen_with;

    const DISHES: &str = include_str!("../data/dishes.csv");

    #[test]
    fn the_committed_dishes_parse_and_hold_the_rules() {
        let dishes = parse(DISHES).unwrap();
        assert!((14..=24).contains(&dishes.len()), "{}", dishes.len());
        let low: Vec<&Dish> = dishes.iter().filter(|d| d.effort == "low").collect();
        assert!(
            low.iter().all(|d| d.minutes <= 20),
            "everyday dishes take 20 minutes or less"
        );
        assert!(
            (3..=6).contains(&(dishes.len() - low.len())),
            "three to six weekend dishes"
        );
        for d in &low {
            for slot in ["protein", "carb"] {
                assert!(
                    d.needs.iter().any(|n| n.slot == slot),
                    "{} needs a {slot}",
                    d.name
                );
            }
        }
        let ramen = dishes
            .iter()
            .find(|d| d.name == "ramen from scratch")
            .unwrap();
        assert_eq!(ramen.effort, "high");
        assert!(ramen.minutes >= 180);
        let broth = DishLeftover {
            name: "pork broth".into(),
            slot: "sauce".into(),
            servings: 4.0,
            from: vec!["pork bones".into(), "kombu".into()],
        };
        assert_eq!(ramen.leftover, Some(broth));
        for name in [
            "pork bones",
            "kombu",
            "bread flour",
            "soy sauce",
            "eggs",
            "green onions",
        ] {
            assert!(
                ramen
                    .needs
                    .iter()
                    .any(|n| n.ingredient.as_deref() == Some(name)),
                "{name}"
            );
        }
        let tacos = dishes.iter().find(|d| d.name == "tacos").unwrap();
        assert_eq!(
            tacos.needs[0],
            Need {
                slot: "protein".into(),
                ingredient: None,
                servings: 1.0
            }
        );
    }

    #[test]
    fn bad_rows_are_refused() {
        let head = "dish,effort,minutes,leftover,leftover_slot,leftover_servings,leftover_from,slot,ingredient,servings\n";
        let err = parse(&format!(
            "{head}a,low,10,,,,,protein,,1\na,high,10,,,,,carb,rice,1\n"
        ))
        .unwrap_err();
        assert!(err.to_string().contains("line 3"), "{err}");
        assert!(parse(&format!("{head}a,medium,10,,,,,protein,,1\n")).is_err());
        assert!(parse(&format!("{head}a,low,10,,,,,dessert,,1\n")).is_err());
        assert!(parse(&format!("{head}a,low,10,,,,,protein,,0\n")).is_err());
        assert!(
            parse(&format!(
                "{head}a,low,10,soup,seasoning,2,rice,carb,rice,1\n"
            ))
            .is_err()
        );
        // A leftover names what it is made from, and the dish names each.
        assert!(
            parse(&format!("{head}a,low,10,soup,sauce,2,,carb,rice,1\n"))
                .unwrap_err()
                .to_string()
                .contains("leftover_from")
        );
        assert!(
            parse(&format!("{head}a,low,10,soup,sauce,2,eggs,carb,rice,1\n"))
                .unwrap_err()
                .to_string()
                .contains("does not name")
        );
        assert!(parse(&format!("{head}a,low,10,,,,rice,carb,rice,1\n")).is_err());
        assert!(parse(&format!("{head}a,low,10,soup,sauce,2,rice,carb,rice,1\n")).is_ok());
        let mut store = kitchen_with(&[]);
        let unknown = parse(&format!("{head}a,low,10,,,,,protein,dragonfruit,1\n")).unwrap();
        assert!(
            load(&mut store, &unknown)
                .unwrap_err()
                .to_string()
                .contains("not in the catalogue")
        );
        let wrong = parse(&format!("{head}a,low,10,,,,,sauce,rice,1\n")).unwrap();
        assert!(
            load(&mut store, &wrong)
                .unwrap_err()
                .to_string()
                .contains("wrong slot")
        );
    }

    #[test]
    fn servings_and_minutes_must_be_finite_and_above_zero() {
        let head = "dish,effort,minutes,leftover,leftover_slot,leftover_servings,leftover_from,slot,ingredient,servings\n";
        let refused = |row: &str, column: &str| {
            let err = parse(&format!("{head}a,low,10,,,,,carb,rice,1\n{row}\n"))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("line 3") && err.contains(column),
                "{row}: {err}"
            );
        };
        for servings in ["inf", "NaN", "-1", "0"] {
            refused(&format!("b,low,10,,,,,carb,rice,{servings}"), "servings");
        }
        for minutes in ["0", "-5", "inf", "1.5"] {
            refused(&format!("b,low,{minutes},,,,,carb,rice,1"), "minutes");
        }
        for leftover in ["inf", "NaN", "0", "-2"] {
            refused(
                &format!("b,low,10,soup,sauce,{leftover},rice,carb,rice,1"),
                "leftover_servings",
            );
        }
    }

    #[test]
    fn dishes_load_with_named_and_any_slot_needs() {
        let mut store = kitchen_with(&[]);
        let dishes = parse(DISHES).unwrap();
        // kitchen_with loaded them once; again changes nothing.
        load(&mut store, &dishes).unwrap();
        let n = store
            .scalar("MATCH (:Dish)-[r:NEEDS]->() RETURN count(r)", Json::Null)
            .unwrap();
        assert_eq!(
            n,
            json!(dishes.iter().map(|d| d.needs.len()).sum::<usize>())
        );
        let tacos = get(&mut store, "tacos").unwrap();
        assert_eq!(tacos["effort"], "low");
        assert_eq!(tacos["leftover"], Json::Null);
        let needs = tacos["needs"].as_array().unwrap();
        assert!(needs.contains(&json!({"slot": "protein", "ingredient": null, "servings": 1.0})));
        assert!(
            needs.contains(
                &json!({"slot": "carb", "ingredient": "flour tortillas", "servings": 1.0})
            )
        );
        let ramen = get(&mut store, "ramen from scratch").unwrap();
        assert_eq!(
            ramen["leftover"],
            json!({"name": "pork broth", "slot": "sauce", "servings": 4.0, "from": ["pork bones", "kombu"]})
        );
        let high = list(&mut store, Some("high")).unwrap();
        assert_eq!(
            high.len(),
            dishes.iter().filter(|d| d.effort == "high").count()
        );
        assert_eq!(list(&mut store, None).unwrap()[0]["effort"], "low");
        assert_eq!(
            get(&mut store, "lasagne").unwrap_err().code(),
            "DISH_NOT_FOUND"
        );
        assert_eq!(
            list(&mut store, Some("medium")).unwrap_err().code(),
            "INVALID_INPUT"
        );
    }

    #[test]
    fn the_dish_that_fits_names_the_most() {
        let mut store = kitchen_with(&[]);
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let all = ["protein", "carb", "sauce", "vegetable"];
        let fit = fitting(
            &mut store,
            &names(&["chicken thighs", "flour tortillas", "salsa", "lettuce"]),
            &all,
            20,
        )
        .unwrap()
        .unwrap();
        assert_eq!(fit["dish"], "tacos");
        let fit = fitting(
            &mut store,
            &names(&["black beans", "flour tortillas", "salsa", "lettuce"]),
            &all,
            20,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            fit["dish"], "bean quesadilla",
            "it names three of them, tacos two"
        );
        let fit = fitting(
            &mut store,
            &names(&["chicken thighs", "rice", "salsa", "lettuce"]),
            &all,
            20,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            fit["dish"], "rice bowl",
            "it names the carb; a big salad names only the vegetable"
        );
        // Without a vegetable no dish that needs one fits.
        assert_eq!(
            fitting(
                &mut store,
                &names(&["chicken thighs", "rice", "salsa"]),
                &all[..3],
                20
            )
            .unwrap(),
            None
        );
        // Ramen fits only when its minutes are allowed.
        let ramen = names(&[
            "pork bones",
            "eggs",
            "kombu",
            "bread flour",
            "soy sauce",
            "green onions",
        ]);
        let five = ["protein", "carb", "sauce", "vegetable", "seasoning"];
        assert_eq!(fitting(&mut store, &ramen, &five, 20).unwrap(), None);
        assert_eq!(
            fitting(&mut store, &ramen, &five, 240).unwrap().unwrap()["dish"],
            "ramen from scratch"
        );
    }
}
