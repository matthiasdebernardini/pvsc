//! The kitchen: lots kept in the freezer, fridge, pantry or ferments, each
//! with its date, use-by date, servings and what it cost.
//!
//! A lot is `bought` or a `leftover`. A bought lot `IS` a store's product and
//! came on a trip: `(Trip)-[:BOUGHT {servings, price}]->(Lot)`, and
//! `(Trip)-[:AT]->(Store)`. A leftover `PROVIDES` one ingredient in the slot it
//! counts as and is `MADE_FROM` other lots (see `meals`). Every lot is `IN` a
//! location; its use-by date is its date plus the shelf life there. Food
//! thrown away is `binned`: servings and date on the lot.

use serde_json::{Value as Json, json};

use crate::catalog::{LOCATIONS, STORES, slug};
use crate::error::{Error, Result};
use crate::store::{Row, Store};

/// How many days ahead `soon` looks by default.
pub const SOON_DAYS: i64 = 3;

/// Every answer lists the lots due within this many days (or past).
pub const EXPIRING_DAYS: i64 = 2;

/// The ingredient behind any lot: through its product for a bought lot,
/// directly for a leftover. Binds `i` for a bound `l`.
pub const LOT_INGREDIENT: &str = "(l)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)";

/// The columns every lot listing returns. Needs `$today`.
const LOT_VIEW: &str = "
    MATCH (l)-[:IN]->(loc:Location), (l)-[:IS|OF|PROVIDES*1..2]->(i:Ingredient)
    OPTIONAL MATCH (l)-[:IS]->(p:Product)<-[:SELLS]-(s:Store)
    OPTIONAL MATCH (t:Trip)-[:BOUGHT]->(l)
    RETURN l.id AS lot, l.kind AS kind, coalesce(l.name, i.name) AS name, i.name AS ingredient,
           coalesce(l.slot, i.slot) AS slot, loc.name AS location, s.name AS store, t.id AS trip,
           l.qty AS qty, p.unit AS unit, l.servings AS servings, l.servings_left AS servings_left, round(l.cost, 2) AS cost,
           toString(l.bought) AS bought, toString(l.made) AS made, toString(l.use_by) AS use_by,
           duration.inDays(date($today), l.use_by).days AS days_left,
           l.binned AS binned, toString(l.binned_on) AS binned_on";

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
    /// The trip it came on; its store and date then hold. Absent: the trip
    /// of that date and store, made if missing.
    pub trip: Option<&'a str>,
}

/// Round to whole cents.
pub fn cents(dollars: f64) -> f64 {
    (dollars * 100.0).round() / 100.0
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

/// The trip a purchase belongs to: the named one, or the one of this date
/// and store (`trip-<date>-<store>`), which may not exist yet. Writes
/// nothing. Returns its id, store and date.
fn trip_for(store: &mut Store, lot: &NewLot) -> Result<(String, &'static str, String)> {
    if let Some(id) = lot.trip {
        if lot.store.is_some() || lot.date.is_some() {
            return Err(Error::invalid(
                "--trip sets the store and the date; do not pass --store or --date with it",
                "Drop --store and --date, or drop --trip.",
            ));
        }
        let found = store.rows(
            "MATCH (t:Trip {id: $id})-[:AT]->(s:Store) RETURN s.name AS store, toString(t.date) AS date",
            json!({"id": id}),
        )?;
        let row = found.into_iter().next().ok_or_else(|| Error::not_found("trip", id))?;
        let shop = store_name(row["store"].as_str().unwrap_or_default())?;
        return Ok((id.to_string(), shop, row["date"].as_str().unwrap_or_default().to_string()));
    }
    let shop = match lot.store {
        Some(s) => store_name(s)?,
        None => store_name(&crate::profile::weights(store)?.store)?,
    };
    let date = date_or_today(store, lot.date)?;
    Ok((format!("trip-{date}-{}", slug(shop)), shop, date))
}

/// Make the trip if it is missing, in the week of its date (made, in the
/// default mode, if missing), and then link every trip to the one after it,
/// in date order, with `NEXT`.
fn ensure_trip(store: &mut Store, id: &str, shop: &str, date: &str) -> Result<()> {
    let made = store.scalar(
        "MATCH (s:Store {name: $store})
         OPTIONAL MATCH (old:Trip {id: $id})
         WITH s, old WHERE old IS NULL
         CREATE (t:Trip {id: $id, date: date($date), total: 0.0})-[:AT]->(s)
         MERGE (w:Week {start: date.truncate('week', date($date))})
         ON CREATE SET w.mode = $mode
         MERGE (w)-[:HAS]->(t)
         RETURN count(t)",
        json!({"id": id, "store": shop, "date": date, "mode": crate::plan::DEFAULT_MODE}),
    )?;
    if made.as_i64().unwrap_or(0) == 0 {
        return Ok(());
    }
    store.run("MATCH (:Trip)-[r:NEXT]->(:Trip) DELETE r", Json::Null)?;
    store.run(
        "MATCH (t:Trip) WITH t ORDER BY t.date, t.id
         WITH collect(t) AS trips
         UNWIND range(0, size(trips) - 2) AS n
         WITH trips[n] AS a, trips[n + 1] AS b
         CREATE (a)-[:NEXT]->(b)",
        Json::Null,
    )
}

/// Put one bought lot in the kitchen and return it. The purchase is recorded
/// on its trip with the servings and the price paid, and the trip's total
/// grows by that price.
pub fn add(store: &mut Store, lot: NewLot) -> Result<Row> {
    let qty = lot.qty.unwrap_or(1.0);
    if !(qty > 0.0 && qty.is_finite()) {
        return Err(Error::invalid(format!("quantity must be above zero, got {qty}"), "Pass --qty with a positive number."));
    }
    let (trip, shop, date) = trip_for(store, &lot)?;
    let found = store.rows(
        "MATCH (s:Store {name: $store})-[:SELLS]->(p:Product)-[:OF]->(i:Ingredient {name: $name})
         RETURN p.id AS product, p.price AS price, p.servings AS servings, i.home AS home,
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
    ensure_trip(store, &trip, shop, &date)?;
    let price = cents(qty * row["price"].as_f64().unwrap_or(0.0));
    let servings = qty * row["servings"].as_f64().unwrap_or(0.0);
    let id = next_lot_id(store)?;
    store.run(
        "MATCH (p:Product {id: $product}), (loc:Location {name: $location}), (t:Trip {id: $trip})
         CREATE (l:Lot {id: $id, kind: 'bought', qty: $qty, servings: $servings, servings_left: $servings, cost: $price,
                        bought: date($date), use_by: date($date) + duration({days: $days})})
         CREATE (l)-[:IS]->(p), (l)-[:IN]->(loc), (t)-[:BOUGHT {servings: $servings, price: $price}]->(l)
         SET t.total = t.total + $price",
        json!({"product": row["product"], "location": location, "trip": trip, "id": id, "qty": qty,
               "servings": servings, "price": price, "date": date, "days": days}),
    )?;
    lot_by_id(store, &id, &date)
}

/// The id for the next lot, bought or leftover.
pub fn next_lot_id(store: &mut Store) -> Result<String> {
    let n = store.scalar("MATCH (l:Lot) RETURN count(l)", Json::Null)?.as_i64().unwrap_or(0);
    Ok(format!("lot-{}", n + 1))
}

/// One trip with its store, total and purchases.
pub fn trip(store: &mut Store, id: &str) -> Result<Row> {
    let rows = store.rows(
        "MATCH (t:Trip {id: $id})-[:AT]->(s:Store)
         OPTIONAL MATCH (t)-[b:BOUGHT]->(l:Lot)-[:IS]->(:Product)-[:OF]->(i:Ingredient)
         OPTIONAL MATCH (prev:Trip)-[:NEXT]->(t)
         OPTIONAL MATCH (t)-[:NEXT]->(after:Trip)
         WITH t, s, prev, after, b, l, i ORDER BY l.id
         RETURN t.id AS trip, toString(t.date) AS date, s.name AS store, t.total AS total,
                prev.id AS previous, after.id AS next,
                [x IN collect({lot: l.id, ingredient: i.name, servings: b.servings, price: b.price}) WHERE x.lot IS NOT NULL] AS bought",
        json!({"id": id}),
    )?;
    rows.into_iter().next().ok_or_else(|| Error::not_found("trip", id))
}

/// One lot in the shape every listing returns.
pub fn lot_by_id(store: &mut Store, id: &str, today: &str) -> Result<Row> {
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

/// The lots due within `EXPIRING_DAYS` of today or past, with something
/// left: the short line every answer starts with.
pub fn expiring(store: &mut Store, today: &str) -> Result<Vec<Row>> {
    store.rows(
        &format!(
            "MATCH (l:Lot)-[:IN]->(loc:Location), {LOT_INGREDIENT}
             WHERE l.servings_left > 0 AND l.use_by <= date($today) + duration({{days: $days}})
             RETURN l.id AS lot, coalesce(l.name, i.name) AS name, loc.name AS location,
                    l.servings_left AS servings_left, toString(l.use_by) AS use_by,
                    duration.inDays(date($today), l.use_by).days AS days_left
             ORDER BY use_by, lot"
        ),
        json!({"today": today, "days": EXPIRING_DAYS}),
    )
}

/// Throw food away: take `servings` (all that is left when absent) out of a
/// lot and record them as binned on `date`. The lot keeps the binned
/// servings and the date of the last binning; the answer adds the dollars
/// thrown away.
pub fn bin(store: &mut Store, id: &str, servings: Option<f64>, date: &str) -> Result<Row> {
    if let Some(n) = servings
        && !(n > 0.0 && n.is_finite())
    {
        return Err(Error::invalid(format!("servings must be above zero, got {n}"), "Pass --servings with a positive number, or leave it out to bin all."));
    }
    let lot = lot_by_id(store, id, date)?;
    let left = lot["servings_left"].as_f64().unwrap_or(0.0);
    if left <= 0.0 {
        return Err(Error::invalid(format!("{id} has nothing left to bin"), "Pick a lot with servings left from `pvsc soon`."));
    }
    let n = servings.unwrap_or(left).min(left);
    let dollars = store.scalar(
        "MATCH (l:Lot {id: $id})
         SET l.binned = coalesce(l.binned, 0.0) + $n, l.binned_on = date($date), l.servings_left = l.servings_left - $n
         RETURN $n * l.cost / l.servings",
        json!({"id": id, "n": n, "date": date}),
    )?;
    let mut row = lot_by_id(store, id, date)?;
    row.insert("binned_now".into(), json!(n));
    row.insert("dollars".into(), json!(cents(dollars.as_f64().unwrap_or(0.0))));
    Ok(row)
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

    #[test]
    fn purchases_go_on_trips_with_totals_linked_in_date_order() {
        let mut store = kitchen();
        let lot = add(&mut store, NewLot { ingredient: "chicken thighs", qty: Some(2.0), date: Some("2026-12-05"), ..Default::default() }).unwrap();
        assert_eq!(lot["trip"], "trip-2026-12-05-kroger");
        assert_eq!(lot["kind"], "bought");
        assert_eq!(lot["cost"], json!(4.98));
        add_on(&mut store, "rice", None, "2026-12-05");
        add(&mut store, NewLot { ingredient: "eggs", trip: Some("trip-2026-12-05-kroger"), ..Default::default() }).unwrap();
        // Added out of order: the chain still follows the dates.
        add_on(&mut store, "lettuce", None, "2026-12-08");
        add_on(&mut store, "salsa", None, "2026-12-01");
        add(&mut store, NewLot { ingredient: "rice", store: Some("Whole Foods"), date: Some("2026-12-05"), ..Default::default() }).unwrap();

        let t = trip(&mut store, "trip-2026-12-05-kroger").unwrap();
        assert_eq!(t["store"], "Kroger");
        assert_eq!(t["total"].as_f64().unwrap(), 4.98 + 2.19 + 3.29);
        assert_eq!(t["bought"].as_array().unwrap().len(), 3);
        assert_eq!(t["bought"][0], json!({"lot": "lot-1", "ingredient": "chicken thighs", "servings": 6.0, "price": 4.98}));
        assert_eq!(t["previous"], "trip-2026-12-01-kroger");
        assert_eq!(t["next"], "trip-2026-12-05-whole-foods");
        let chain = store
            .scalar("MATCH p = (:Trip {id: 'trip-2026-12-01-kroger'})-[:NEXT*]->(:Trip {id: 'trip-2026-12-08-kroger'}) RETURN length(p)", Json::Null)
            .unwrap();
        assert_eq!(chain, json!(3));
        assert_eq!(store.scalar("MATCH (:Trip)-[r:NEXT]->() RETURN count(r)", Json::Null).unwrap(), json!(3));
        let weeks = store
            .rows("MATCH (w:Week)-[:HAS]->(t:Trip) WITH w, count(t) AS trips RETURN toString(w.start) AS week, w.mode AS mode, trips ORDER BY week", Json::Null)
            .unwrap();
        assert_eq!(
            json!(weeks),
            json!([{"week": "2026-11-30", "mode": "home", "trips": 3}, {"week": "2026-12-07", "mode": "home", "trips": 1}]),
            "every trip joins the week of its date"
        );

        let err = add(&mut store, NewLot { ingredient: "eggs", trip: Some("trip-9"), ..Default::default() }).unwrap_err();
        assert_eq!(err.code(), "TRIP_NOT_FOUND");
        let err = add(&mut store, NewLot { ingredient: "eggs", trip: Some("trip-2026-12-01-kroger"), store: Some("Kroger"), ..Default::default() }).unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
        // A refused lot makes no trip.
        add(&mut store, NewLot { ingredient: "lettuce", location: Some("Freezer"), date: Some("2026-12-20"), ..Default::default() }).unwrap_err();
        assert_eq!(store.scalar("MATCH (t:Trip) RETURN count(t)", Json::Null).unwrap(), json!(4));
    }

    #[test]
    fn binning_records_servings_date_and_dollars() {
        let mut store = kitchen();
        add_on(&mut store, "lettuce", None, "2026-11-20"); // 4 servings for $1.99, use by 11-27
        assert_eq!(soon(&mut store, "2026-12-06", 0).unwrap().len(), 1, "expired and not binned: still listed");
        assert_eq!(expiring(&mut store, "2026-12-06").unwrap()[0]["days_left"], json!(-9));
        let lot = bin(&mut store, "lot-1", Some(1.0), "2026-11-28").unwrap();
        assert_eq!(lot["servings_left"], json!(3.0));
        assert_eq!(lot["binned"], json!(1.0));
        assert_eq!(lot["dollars"], json!(0.5));
        let lot = bin(&mut store, "lot-1", None, "2026-11-29").unwrap();
        assert_eq!(lot["binned"], json!(4.0), "the rest");
        assert_eq!(lot["binned_on"], "2026-11-29");
        assert_eq!(lot["dollars"], json!(1.49));
        assert!(soon(&mut store, "2026-12-06", 0).unwrap().is_empty());
        assert!(expiring(&mut store, "2026-12-06").unwrap().is_empty());
        assert_eq!(bin(&mut store, "lot-1", None, "2026-11-29").unwrap_err().code(), "INVALID_INPUT");
        assert_eq!(bin(&mut store, "lot-9", None, "2026-11-29").unwrap_err().code(), "LOT_NOT_FOUND");
        add_on(&mut store, "rice", None, "2026-11-20");
        assert_eq!(bin(&mut store, "lot-2", Some(-1.0), "2026-11-29").unwrap_err().code(), "INVALID_INPUT");
    }

    #[test]
    fn expiring_is_two_days_ahead() {
        let mut store = kitchen();
        add_on(&mut store, "chicken thighs", None, "2026-12-05"); // use by 12-07
        add_on(&mut store, "lettuce", None, "2026-12-05"); // use by 12-12
        let rows = expiring(&mut store, "2026-12-06").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(json!(rows[0]), json!({"lot": "lot-1", "name": "chicken thighs", "location": "Fridge", "servings_left": 3.0, "use_by": "2026-12-07", "days_left": 1}));
    }
}
