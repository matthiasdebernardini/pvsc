//! The kitchen: lots of products kept in the freezer, fridge, pantry or
//! ferments, each with its buy date and use-by date.
//!
//! `(Lot)-[:IS]->(Product)` says what was bought, `(Lot)-[:IN]->(Location)`
//! where it is kept. The use-by date is the buy date plus the ingredient's
//! shelf life at that location.

use serde_json::{Value as Json, json};

use crate::catalog::{LOCATIONS, STORES, slug};
use crate::error::{Error, Result};
use crate::store::{Row, Store};

/// How many days ahead `soon` looks by default.
pub const SOON_DAYS: i64 = 3;

/// The columns every lot listing returns. Needs `$today`.
const LOT_VIEW: &str = "
    MATCH (l)-[:IS]->(p:Product)-[:OF]->(i:Ingredient), (l)-[:IN]->(loc:Location), (s:Store)-[:SELLS]->(p)
    RETURN l.id AS lot, i.name AS ingredient, i.slot AS slot, loc.name AS location, s.name AS store,
           l.qty AS qty, p.unit AS unit, l.servings_left AS servings_left,
           toString(l.bought) AS bought, toString(l.use_by) AS use_by,
           duration.inDays(date($today), l.use_by).days AS days_left";

/// What to put in the kitchen.
#[derive(Debug, Clone, Default)]
pub struct NewLot<'a> {
    pub ingredient: &'a str,
    /// Kroger or Whole Foods; the profile's store when absent.
    pub store: Option<&'a str>,
    /// Units of the product (its `unit`), 1 when absent.
    pub qty: Option<f64>,
    /// Where it is kept; the ingredient's home when absent.
    pub location: Option<&'a str>,
    /// The day it was bought, `YYYY-MM-DD`; today when absent.
    pub date: Option<&'a str>,
}

/// Match a location name in any case.
pub fn location_name(name: &str) -> Result<&'static str> {
    LOCATIONS.iter().copied().find(|l| l.eq_ignore_ascii_case(name)).ok_or_else(|| {
        Error::invalid(format!("unknown location {name:?}"), format!("Use one of {}.", LOCATIONS.join(", ")))
    })
}

/// Match a store name in any case, with or without the hyphen.
pub fn store_name(name: &str) -> Result<&'static str> {
    STORES
        .iter()
        .map(|(s, _)| *s)
        .find(|s| s.eq_ignore_ascii_case(name) || slug(s) == name.to_lowercase())
        .ok_or_else(|| Error::invalid(format!("unknown store {name:?}"), "Use Kroger or Whole Foods."))
}

/// Resolve a date argument: the given one, or today.
pub fn date_or_today(store: &mut Store, date: Option<&str>) -> Result<String> {
    match date {
        Some(d) => {
            let ok = store.scalar("RETURN toString(date($d))", json!({"d": d}));
            ok.ok().and_then(|v| v.as_str().map(str::to_string)).ok_or_else(|| {
                Error::invalid(format!("not a date: {d:?}"), "Give the date as YYYY-MM-DD.")
            })
        }
        None => store.today(),
    }
}

/// Put one lot in the kitchen and return it.
pub fn add(store: &mut Store, lot: NewLot) -> Result<Row> {
    let shop = match lot.store {
        Some(s) => store_name(s)?,
        None => store_name(&crate::profile::weights(store)?.store)?,
    };
    let qty = lot.qty.unwrap_or(1.0);
    if !(qty > 0.0 && qty.is_finite()) {
        return Err(Error::invalid(format!("quantity must be above zero, got {qty}"), "Pass --qty with a positive number."));
    }
    let date = date_or_today(store, lot.date)?;
    let found = store.rows(
        "MATCH (s:Store {name: $store})-[:SELLS]->(p:Product)-[:OF]->(i:Ingredient {name: $name})
         RETURN p.id AS product, i.home AS home,
                {Freezer: i.freezer_days, Fridge: i.fridge_days, Pantry: i.pantry_days, Ferments: i.ferments_days} AS shelf",
        json!({"store": shop, "name": lot.ingredient}),
    )?;
    let row = found.into_iter().next().ok_or_else(|| Error::not_found("ingredient", lot.ingredient))?;
    let location = match lot.location {
        Some(l) => location_name(l)?,
        None => location_name(row["home"].as_str().unwrap_or_default())?,
    };
    let days = row["shelf"][location].as_i64().ok_or_else(|| {
        let keeps: Vec<&str> =
            LOCATIONS.iter().copied().filter(|l| row["shelf"][*l].is_i64()).collect();
        Error::invalid(
            format!("{} does not keep in the {location}", lot.ingredient),
            format!("Put it in one of: {}.", keeps.join(", ")),
        )
    })?;
    let n = store.scalar("MATCH (l:Lot) RETURN count(l)", Json::Null)?.as_i64().unwrap_or(0);
    let id = format!("lot-{}", n + 1);
    store.run(
        "MATCH (p:Product {id: $product}), (loc:Location {name: $location})
         CREATE (l:Lot {id: $id, qty: $qty, servings_left: $qty * p.servings,
                        bought: date($date), use_by: date($date) + duration({days: $days})})
         CREATE (l)-[:IS]->(p), (l)-[:IN]->(loc)",
        json!({"product": row["product"], "location": location, "id": id, "qty": qty, "date": date, "days": days}),
    )?;
    lot_by_id(store, &id, &date)
}

fn lot_by_id(store: &mut Store, id: &str, today: &str) -> Result<Row> {
    let rows = store.rows(&format!("MATCH (l:Lot {{id: $id}}) {LOT_VIEW}"), json!({"id": id, "today": today}))?;
    rows.into_iter().next().ok_or_else(|| Error::not_found("lot", id))
}

/// Take servings out of a lot (1 when absent) and return what is left.
pub fn use_lot(store: &mut Store, id: &str, servings: Option<f64>) -> Result<Row> {
    let servings = servings.unwrap_or(1.0);
    if !(servings > 0.0 && servings.is_finite()) {
        return Err(Error::invalid(format!("servings must be above zero, got {servings}"), "Pass --servings with a positive number."));
    }
    let today = store.today()?;
    let lot = lot_by_id(store, id, &today)?;
    if lot["servings_left"].as_f64().unwrap_or(0.0) <= 0.0 {
        return Err(Error::invalid(format!("{id} is already used up"), "Pick another lot from `pvsc kitchen`."));
    }
    store.run(
        "MATCH (l:Lot {id: $id})
         SET l.servings_left = CASE WHEN l.servings_left > $n THEN l.servings_left - $n ELSE 0.0 END",
        json!({"id": id, "n": servings}),
    )?;
    lot_by_id(store, id, &today)
}

/// Every lot with something left, by location and then use-by date.
pub fn list(store: &mut Store, today: &str, location: Option<&str>) -> Result<Vec<Row>> {
    let location = location.map(location_name).transpose()?;
    store.rows(
        &format!(
            "MATCH (l:Lot)-[:IN]->(kept:Location)
             WHERE l.servings_left > 0 AND ($location IS NULL OR kept.name = $location)
             {LOT_VIEW}
             ORDER BY location, use_by, lot"
        ),
        json!({"today": today, "location": location}),
    )
}

/// What to eat soon: lots with something left whose use-by date is within
/// `days` of today (or already past), oldest use-by first.
pub fn soon(store: &mut Store, today: &str, days: i64) -> Result<Vec<Row>> {
    store.rows(
        &format!(
            "MATCH (l:Lot)
             WHERE l.servings_left > 0 AND l.use_by <= date($today) + duration({{days: $days}})
             {LOT_VIEW}
             ORDER BY use_by, lot"
        ),
        json!({"today": today, "days": days}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;

    fn kitchen() -> Store {
        let mut store = Store::open(":memory:").unwrap();
        let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
        catalog::load(&mut store, &ingredients).unwrap();
        store
    }

    fn add_on(store: &mut Store, ingredient: &str, location: Option<&str>, date: &str) -> Row {
        add(store, NewLot { ingredient, location, date: Some(date), ..Default::default() }).unwrap()
    }

    #[test]
    fn a_lot_goes_home_with_a_use_by_from_shelf_life() {
        let mut store = kitchen();
        let lot = add_on(&mut store, "chicken thighs", None, "2026-12-01");
        assert_eq!(lot["lot"], "lot-1");
        assert_eq!(lot["location"], "Fridge");
        assert_eq!(lot["store"], "Kroger");
        assert_eq!(lot["use_by"], "2026-12-03");
        assert_eq!(lot["servings_left"], json!(3.0));
        let frozen = add_on(&mut store, "chicken thighs", Some("freezer"), "2026-12-01");
        assert_eq!(frozen["location"], "Freezer");
        assert_eq!(frozen["use_by"], "2027-08-28");
    }

    #[test]
    fn a_location_the_ingredient_does_not_keep_in_is_refused() {
        let mut store = kitchen();
        let err = add(&mut store, NewLot { ingredient: "lettuce", location: Some("Freezer"), ..Default::default() }).unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(err.fix().contains("Fridge"), "{}", err.fix());
        let err = add(&mut store, NewLot { ingredient: "dragonfruit", ..Default::default() }).unwrap_err();
        assert_eq!(err.code(), "INGREDIENT_NOT_FOUND");
    }

    #[test]
    fn whole_foods_lots_use_the_premium_product() {
        let mut store = kitchen();
        let lot = add(&mut store, NewLot { ingredient: "rice", store: Some("whole-foods"), qty: Some(2.0), date: Some("2026-12-01"), ..Default::default() }).unwrap();
        assert_eq!(lot["store"], "Whole Foods");
        assert_eq!(lot["servings_left"], json!(40.0));
        crate::profile::set(&mut store, &crate::profile::Answers { tier: Some("premium"), ..Default::default() }).unwrap();
        let lot = add(&mut store, NewLot { ingredient: "eggs", ..Default::default() }).unwrap();
        assert_eq!(lot["store"], "Whole Foods", "a premium profile shops Whole Foods by default");
    }

    #[test]
    fn using_a_lot_lowers_what_is_left_and_empties_it() {
        let mut store = kitchen();
        add_on(&mut store, "eggs", None, "2026-12-01");
        assert_eq!(use_lot(&mut store, "lot-1", Some(2.0)).unwrap()["servings_left"], json!(4.0));
        assert_eq!(use_lot(&mut store, "lot-1", Some(10.0)).unwrap()["servings_left"], json!(0.0));
        assert_eq!(use_lot(&mut store, "lot-1", None).unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(use_lot(&mut store, "lot-9", None).unwrap_err().code(), "LOT_NOT_FOUND");
        assert!(list(&mut store, "2026-12-02", None).unwrap().is_empty());
    }

    #[test]
    fn soon_lists_the_oldest_use_by_first() {
        let mut store = kitchen();
        add_on(&mut store, "rice", None, "2026-12-01");
        add_on(&mut store, "lettuce", None, "2026-12-01"); // use by 12-08
        add_on(&mut store, "chicken thighs", None, "2026-12-01"); // use by 12-03
        add_on(&mut store, "kimchi", None, "2026-08-01"); // use by 11-29: past
        let rows = soon(&mut store, "2026-12-06", SOON_DAYS).unwrap();
        let names: Vec<&str> = rows.iter().map(|r| r["ingredient"].as_str().unwrap()).collect();
        assert_eq!(names, ["kimchi", "chicken thighs", "lettuce"]);
        assert_eq!(rows[0]["location"], "Ferments");
        assert_eq!(rows[0]["days_left"], json!(-7));
        let fridge = list(&mut store, "2026-12-06", Some("fridge")).unwrap();
        assert_eq!(fridge.len(), 2);
    }
}
