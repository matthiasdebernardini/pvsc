//! The catalogue: ingredients with their PCSV slot and shelf life, and the
//! Kroger and Whole Foods products that sell them. It lives in
//! `data/catalog.csv`, one row per product, and loads into the graph as
//! `(Store)-[:SELLS]->(Product)-[:OF]->(Ingredient)`.

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

use crate::error::{Error, Result};
use crate::store::{Row, Store};

/// The catalogue file `pvsc pairings refresh` reads by default.
pub const DEFAULT_CATALOG: &str = "data/catalog.csv";

/// The committed catalogue, built into the binary.
pub const BUILT_IN: &str = include_str!("../data/catalog.csv");

/// PCSV slots, plus the seasoning that goes with the protein.
pub const SLOTS: &[&str] = &["protein", "carb", "sauce", "vegetable", "seasoning"];

/// Where a lot can be kept.
pub const LOCATIONS: &[&str] = &["Freezer", "Fridge", "Pantry", "Ferments"];

/// How a vegetable can be prepared, with the minutes each takes.
pub const PREPS: &[(&str, i64)] = &[
    ("fresh", 0),
    ("pickled", 0),
    ("sauteed", 8),
    ("roasted", 25),
];

/// What an ingredient comes from, for diet filters. `plant` when the CSV is blank.
pub const ANIMALS: &[&str] = &["plant", "meat", "fish", "egg", "dairy"];

/// The two stores and their tiers: Kroger is the low-cost default.
pub const STORES: &[(&str, &str)] = &[("Kroger", "low-cost"), ("Whole Foods", "premium")];

/// One store's product for an ingredient: its pack, its price and where the price came from.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Product {
    pub store: String,
    pub brand: String,
    pub tier: String,
    pub unit: String,
    /// Meal portions in one unit.
    pub servings: f64,
    /// Price of one unit, in US dollars.
    pub price: f64,
    pub on_sale: bool,
    pub price_source: String,
    pub price_date: String,
}

/// One catalogue ingredient: its PCSV slot, how it keeps, and the products that sell it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Ingredient {
    pub name: String,
    pub slot: String,
    pub animal: String,
    pub preps: Vec<String>,
    /// Hands-on minutes to cook it as part of a meal.
    pub minutes: i64,
    /// The location a new lot goes to unless told otherwise.
    pub home: String,
    /// Shelf life in days, by location. A location missing here is not a
    /// place this ingredient keeps.
    pub shelf: BTreeMap<String, i64>,
    /// The name Epicure knows it by.
    pub epicure: String,
    pub products: Vec<Product>,
}

impl Ingredient {
    fn product_id(&self, store: &str) -> String {
        format!("{}/{}", slug(store), self.name)
    }
}

/// The store's name as an id part: lowercase, spaces as dashes (`Whole Foods` -> `whole-foods`).
pub fn slug(store: &str) -> String {
    store.to_lowercase().replace(' ', "-")
}

/// Parse `data/catalog.csv`. Rows of one ingredient must agree on every
/// ingredient column.
pub fn parse(text: &str) -> Result<Vec<Ingredient>> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let headers = reader
        .headers()
        .map_err(|e| Error::Csv(e.to_string()))?
        .clone();
    let col = |name: &str| -> Result<usize> {
        headers
            .iter()
            .position(|h| h == name)
            .ok_or_else(|| Error::Csv(format!("catalogue has no column {name:?}")))
    };
    let cols: BTreeMap<&str, usize> = [
        "ingredient",
        "slot",
        "animal",
        "preps",
        "minutes",
        "home",
        "fridge_days",
        "freezer_days",
        "pantry_days",
        "ferments_days",
        "epicure",
        "store",
        "brand",
        "tier",
        "unit",
        "servings",
        "price",
        "on_sale",
        "price_source",
        "price_date",
    ]
    .into_iter()
    .map(|c| Ok((c, col(c)?)))
    .collect::<Result<_>>()?;

    let mut out: Vec<Ingredient> = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let line = index + 2;
        let record = record.map_err(|e| Error::Csv(e.to_string()))?;
        let get = |c: &str| record.get(cols[c]).unwrap_or("").trim().to_string();
        let bad = |c: &str, why: &str| {
            Error::Csv(format!(
                "line {line} ({}), column {c}: {why}",
                get("ingredient")
            ))
        };
        let int = |c: &str| -> Result<Option<i64>> {
            let v = get(c);
            if v.is_empty() {
                Ok(None)
            } else {
                v.parse()
                    .map(Some)
                    .map_err(|_| bad(c, "not a whole number"))
            }
        };
        let days = |c: &str| -> Result<Option<i64>> {
            match int(c)? {
                Some(d) if d <= 0 => Err(bad(c, "must be a whole number of days above zero")),
                d => Ok(d),
            }
        };
        let num = |c: &str| -> Result<f64> {
            match get(c).parse::<f64>() {
                Ok(v) if v.is_finite() && v > 0.0 => Ok(v),
                Ok(_) => Err(bad(c, "must be a finite number above zero")),
                Err(_) => Err(bad(c, "not a number")),
            }
        };

        let slot = get("slot");
        if !SLOTS.contains(&slot.as_str()) {
            return Err(bad("slot", &format!("must be one of {SLOTS:?}")));
        }
        let animal = match get("animal") {
            a if a.is_empty() => "plant".to_string(),
            a if ANIMALS.contains(&a.as_str()) => a,
            _ => {
                return Err(bad(
                    "animal",
                    &format!("must be blank or one of {ANIMALS:?}"),
                ));
            }
        };
        let preps: Vec<String> = get("preps")
            .split('|')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(p) = preps
            .iter()
            .find(|p| !PREPS.iter().any(|(name, _)| name == p))
        {
            return Err(bad("preps", &format!("unknown prep {p:?}")));
        }
        if (slot == "vegetable") == preps.is_empty() {
            return Err(bad(
                "preps",
                "vegetables need at least one prep, and only vegetables have preps",
            ));
        }
        let mut shelf = BTreeMap::new();
        for location in LOCATIONS {
            if let Some(days) = days(&format!("{}_days", location.to_lowercase()))? {
                shelf.insert(location.to_string(), days);
            }
        }
        let home = get("home");
        if !shelf.contains_key(&home) {
            return Err(bad(
                "home",
                "must be a location with a shelf life on this row",
            ));
        }
        let store = get("store");
        if !STORES.iter().any(|(s, _)| *s == store) {
            return Err(bad("store", "must be Kroger or Whole Foods"));
        }
        let product = Product {
            store,
            brand: get("brand"),
            tier: get("tier"),
            unit: get("unit"),
            servings: num("servings")?,
            price: num("price")?,
            on_sale: match get("on_sale").as_str() {
                "true" => true,
                "false" => false,
                _ => return Err(bad("on_sale", "must be true or false")),
            },
            price_source: get("price_source"),
            price_date: get("price_date"),
        };
        let ingredient = Ingredient {
            name: get("ingredient"),
            slot,
            animal,
            preps,
            minutes: int("minutes")?.ok_or_else(|| bad("minutes", "required"))?,
            home,
            shelf,
            epicure: get("epicure"),
            products: vec![],
        };
        match out.iter_mut().find(|i| i.name == ingredient.name) {
            Some(existing) => {
                let mut same = existing.clone();
                same.products = vec![];
                if same != ingredient {
                    return Err(bad(
                        "ingredient",
                        "ingredient columns differ from an earlier row of the same ingredient",
                    ));
                }
                if existing.products.iter().any(|p| p.store == product.store) {
                    return Err(bad("store", "a second product from the same store"));
                }
                existing.products.push(product);
            }
            None => out.push(Ingredient {
                products: vec![product],
                ..ingredient
            }),
        }
    }
    Ok(out)
}

/// Write the stores, ingredients and products into the graph. Safe to rerun:
/// it updates what is there.
pub fn load(store: &mut Store, ingredients: &[Ingredient]) -> Result<Json> {
    let stores: Vec<Json> = STORES
        .iter()
        .map(|(name, tier)| json!({"name": name, "tier": tier}))
        .collect();
    store.run(
        "UNWIND $stores AS s MERGE (st:Store {name: s.name}) SET st.tier = s.tier",
        json!({"stores": stores}),
    )?;

    let rows: Vec<Json> = ingredients
        .iter()
        .map(|i| {
            let mut props = json!({
                "slot": i.slot, "animal": i.animal, "preps": i.preps, "minutes": i.minutes,
                "home": i.home, "epicure": i.epicure,
            });
            for location in LOCATIONS {
                props[format!("{}_days", location.to_lowercase())] = json!(i.shelf.get(*location));
            }
            json!({"name": i.name, "props": props})
        })
        .collect();
    store.run(
        "UNWIND $rows AS r MERGE (i:Ingredient {name: r.name}) SET i += r.props",
        json!({"rows": rows}),
    )?;

    let products: Vec<Json> = ingredients
        .iter()
        .flat_map(|i| {
            i.products.iter().map(move |p| {
                json!({
                    "id": i.product_id(&p.store), "ingredient": i.name, "store": p.store,
                    "props": {
                        "brand": p.brand, "tier": p.tier, "unit": p.unit, "servings": p.servings,
                        "price": p.price, "on_sale": p.on_sale, "price_source": p.price_source,
                        "price_date": p.price_date,
                    },
                })
            })
        })
        .collect();
    store.run(
        "UNWIND $rows AS r
         MATCH (i:Ingredient {name: r.ingredient}), (s:Store {name: r.store})
         MERGE (p:Product {id: r.id})
         SET p += r.props
         MERGE (s)-[:SELLS]->(p)
         MERGE (p)-[:OF]->(i)",
        json!({"rows": products}),
    )?;
    Ok(json!({"stores": stores.len(), "ingredients": rows.len(), "products": products.len()}))
}

/// The catalogue as it is in the graph: each ingredient with its products,
/// optionally only one slot.
pub fn list(store: &mut Store, slot: Option<&str>) -> Result<Vec<Row>> {
    if let Some(s) = slot
        && !SLOTS.contains(&s)
    {
        return Err(Error::invalid(
            format!("unknown slot {s:?}"),
            format!("Use one of {}.", SLOTS.join(", ")),
        ));
    }
    store.rows(
        "MATCH (i:Ingredient)
         WHERE $slot IS NULL OR i.slot = $slot
         CALL (i) {
           MATCH (s:Store)-[:SELLS]->(p:Product)-[:OF]->(i)
           RETURN collect({store: s.name, brand: p.brand, unit: p.unit, price: p.price, on_sale: p.on_sale}) AS products
         }
         RETURN i.name AS ingredient, i.slot AS slot, i.home AS home, products
         ORDER BY slot, ingredient",
        json!({"slot": slot}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = include_str!("../data/catalog.csv");

    #[test]
    fn committed_catalogue_parses_and_covers_every_slot() {
        let ingredients = parse(CATALOG).unwrap();
        assert!(
            (40..=60).contains(&ingredients.len()),
            "{}",
            ingredients.len()
        );
        for slot in SLOTS {
            assert!(
                ingredients.iter().filter(|i| i.slot == *slot).count() >= 5,
                "{slot}"
            );
        }
        for i in &ingredients {
            assert_eq!(
                i.products.len(),
                2,
                "{} needs a Kroger and a Whole Foods product",
                i.name
            );
        }
        for name in [
            "pork bones",
            "kombu",
            "bread flour",
            "kimchi",
            "pickled beets",
        ] {
            assert!(ingredients.iter().any(|i| i.name == name), "{name}");
        }
    }

    #[test]
    fn rows_that_disagree_are_refused() {
        let text = "ingredient,slot,animal,preps,minutes,home,fridge_days,freezer_days,pantry_days,ferments_days,epicure,store,brand,tier,unit,servings,price,on_sale,price_source,price_date\n\
            rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,20,2.19,false,estimate,2026-12-06\n\
            rice,carb,,,15,Pantry,,,730,,rice,Whole Foods,W,premium,bag,20,3.99,false,estimate,2026-12-06\n";
        let err = parse(text).unwrap_err();
        assert!(err.to_string().contains("line 3"), "{err}");
    }

    #[test]
    fn bad_numbers_are_refused_naming_the_row() {
        let head = "ingredient,slot,animal,preps,minutes,home,fridge_days,freezer_days,pantry_days,ferments_days,epicure,store,brand,tier,unit,servings,price,on_sale,price_source,price_date\n";
        let good = "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,20,2.19,false,estimate,2026-12-06\n";
        assert!(parse(&format!("{head}{good}")).is_ok());
        for (bad, column) in [
            (
                "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,0,2.19,false,estimate,2026-12-06",
                "servings",
            ),
            (
                "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,-2,2.19,false,estimate,2026-12-06",
                "servings",
            ),
            (
                "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,20,-2.19,false,estimate,2026-12-06",
                "price",
            ),
            (
                "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,NaN,2.19,false,estimate,2026-12-06",
                "servings",
            ),
            (
                "rice,carb,,,20,Pantry,,,730,,rice,Kroger,K,value,bag,20,inf,false,estimate,2026-12-06",
                "price",
            ),
            (
                "rice,carb,,,20,Pantry,,,0,,rice,Kroger,K,value,bag,20,2.19,false,estimate,2026-12-06",
                "pantry_days",
            ),
            (
                "rice,carb,,,20,Pantry,-3,,730,,rice,Kroger,K,value,bag,20,2.19,false,estimate,2026-12-06",
                "fridge_days",
            ),
        ] {
            let err = parse(&format!("{head}{bad}\n")).unwrap_err().to_string();
            assert!(
                err.contains("line 2 (rice)") && err.contains(&format!("column {column}")),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn load_puts_products_under_stores() {
        let mut store = Store::open(":memory:").unwrap();
        let ingredients = parse(CATALOG).unwrap();
        let counts = load(&mut store, &ingredients).unwrap();
        assert_eq!(counts["products"], json!(ingredients.len() * 2));
        // Loading twice changes nothing.
        load(&mut store, &ingredients).unwrap();
        let n = store
            .scalar("MATCH (:Store {name: 'Kroger'})-[:SELLS]->(:Product)-[:OF]->(i:Ingredient) RETURN count(DISTINCT i)", Json::Null)
            .unwrap();
        assert_eq!(n, json!(ingredients.len()));
        let sauces = list(&mut store, Some("sauce")).unwrap();
        assert!(sauces.iter().all(|r| r["slot"] == "sauce"));
        assert_eq!(sauces[0]["products"].as_array().unwrap().len(), 2);
    }
}
