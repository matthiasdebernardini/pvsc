//! The one face an app calls: a kitchen of lots the app names by its own
//! ids, and the meals `suggest` makes of them, as typed values with no
//! command-line wording. Nothing here reads the clock: every day is an
//! argument. Every write is one transaction.
//!
//! The five calls an app makes:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use pvsc::host::{Date, Ingredient, Kitchen, Lot, Prep, Slot};
//!
//! # fn main() -> pvsc::host::Result<()> {
//! // Open (or create) the store; the built-in catalogue loads on the first open only.
//! let mut kitchen = Kitchen::open(Path::new("kitchen.rl"))?;
//! // An ingredient the catalogue lacks.
//! kitchen.put_ingredient(&Ingredient {
//!     name: "kohlrabi".into(),
//!     slot: Slot::Vegetable,
//!     animal: Default::default(),
//!     minutes: 5,
//!     preps: vec![Prep::Fresh],
//! })?;
//! // Make the kitchen equal to the app's list, in one transaction
//! // (`put_lot` and `remove_lot` change one lot).
//! let today: Date = "2026-12-09".parse()?;
//! kitchen.mirror(&[Lot {
//!     id: "item-17".into(),
//!     ingredient: "kohlrabi".into(),
//!     slot: Slot::Vegetable,
//!     servings: 2.0,
//!     use_by: None,
//!     bought: today.clone(),
//!     cost_cents: Some(199),
//! }])?;
//! // Up to three meals; an empty list when nothing makes one.
//! let meals = kitchen.suggest(&today, 3)?;
//! // When the app goes to the background.
//! kitchen.checkpoint()?;
//! # drop(meals);
//! # Ok(())
//! # }
//! ```
//!
//! A lot here is `OF` its ingredient, with no store or product, and its id
//! is the app's own (pvsc keeps `host-<id>` inside). Without a use-by date,
//! one is estimated from the catalogue's shelf life where the ingredient is
//! kept by default, counted from the day it was bought; an ingredient with
//! no shelf life leaves the lot with no date, which never makes a meal due.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use relate::OpenOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::error::Error as LibraryError;
use crate::store::Store;

/// Relate's load pool, which decodes the snapshot and rebuilds the
/// adjacency on open, is sized to every core by default. Two is the number
/// of performance cores on an iPhone: the open uses them and leaves the
/// efficiency cores to the app, and a kitchen's store is a few hundred
/// kilobytes, which more threads would not load any faster.
const LOAD_THREADS: usize = 2;

/// The prefix of pvsc's own id for a lot the app names.
const LOT_PREFIX: &str = "host-";

/// Every way a call here can fail.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// Another open holds the store (pvsc's `STORE_LOCKED`): wait for it to
    /// close.
    Locked,
    /// The store file cannot be opened or read. It can be deleted and built
    /// again from the app's kitchen.
    Unreadable(String),
    /// A lot names an ingredient that is neither in the catalogue nor put
    /// in with `put_ingredient`.
    UnknownIngredient(String),
    /// An argument the kitchen cannot use.
    Invalid(String),
    /// Any other failure of the store.
    Store(String),
}

/// A result of this module: `Ok`, or one [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Locked => f.write_str("the store is open elsewhere"),
            Error::Unreadable(m) => write!(f, "the store cannot be read: {m}"),
            Error::UnknownIngredient(name) => write!(f, "no ingredient named {name:?}"),
            Error::Invalid(m) => f.write_str(m),
            Error::Store(m) => write!(f, "graph store: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<LibraryError> for Error {
    fn from(e: LibraryError) -> Self {
        match e {
            LibraryError::Relate(relate::Error::Locked(_)) => Error::Locked,
            LibraryError::Relate(relate::Error::Storage(m) | relate::Error::Io(m)) => {
                Error::Unreadable(m)
            }
            LibraryError::Io(e) => Error::Unreadable(e.to_string()),
            LibraryError::NotFound {
                kind: "ingredient",
                name,
            } => Error::UnknownIngredient(name),
            LibraryError::Invalid { message, .. } => Error::Invalid(message),
            other => Error::Store(other.to_string()),
        }
    }
}

/// A day, `YYYY-MM-DD`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Date(String);

impl Date {
    /// The day as `YYYY-MM-DD`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Date {
    type Err = Error;

    fn from_str(text: &str) -> Result<Date> {
        let number = |from: usize, to: usize| {
            text.get(from..to)
                .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|part| part.parse::<u32>().ok())
        };
        let shaped = text.len() == 10 && text.as_bytes()[4] == b'-' && text.as_bytes()[7] == b'-';
        let (Some(year), Some(month), Some(day)) = (number(0, 4), number(5, 7), number(8, 10))
        else {
            return Err(Error::Invalid(format!("not a YYYY-MM-DD date: {text:?}")));
        };
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        if !shaped || year == 0 || !(1..=days).contains(&day) {
            return Err(Error::Invalid(format!("not a YYYY-MM-DD date: {text:?}")));
        }
        Ok(Date(text.to_string()))
    }
}

impl TryFrom<String> for Date {
    type Error = Error;

    fn try_from(text: String) -> Result<Date> {
        text.parse()
    }
}

impl From<Date> for String {
    fn from(date: Date) -> String {
        date.0
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A PCSV slot a lot fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Slot {
    Protein,
    Carb,
    Sauce,
    Vegetable,
}

impl Slot {
    /// The slot's name in the graph.
    fn name(self) -> &'static str {
        match self {
            Slot::Protein => "protein",
            Slot::Carb => "carb",
            Slot::Sauce => "sauce",
            Slot::Vegetable => "vegetable",
        }
    }
}

/// How a vegetable is prepared (`catalog::PREPS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Prep {
    Fresh,
    Pickled,
    Sauteed,
    Roasted,
}

/// What an ingredient comes from, for a diet (`catalog::ANIMALS`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Animal {
    #[default]
    Plant,
    Meat,
    Fish,
    Egg,
    Dairy,
}

/// Where a lot's use-by date, and so its days left, comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// The app gave it.
    Given,
    /// pvsc estimated it from the catalogue's shelf life: not a fact.
    ShelfLife,
    /// There is none.
    Undated,
}

impl DateSource {
    /// The value kept on the lot in the graph.
    fn name(self) -> &'static str {
        match self {
            DateSource::Given => "given",
            DateSource::ShelfLife => "shelf_life",
            DateSource::Undated => "undated",
        }
    }
}

/// A lot in the kitchen, named by the app's own id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// The app builds it with a struct literal, which #[non_exhaustive] forbids
// from another crate.
// ast-grep-ignore: non-exhaustive-pub-struct
pub struct Lot {
    pub id: String,
    /// A catalogue ingredient, or one from `put_ingredient`.
    pub ingredient: String,
    pub slot: Slot,
    /// The servings it holds now.
    pub servings: f64,
    /// Absent: estimated from the catalogue's shelf life, else none.
    pub use_by: Option<Date>,
    pub bought: Date,
    /// What it cost, in US cents.
    pub cost_cents: Option<u32>,
}

/// An ingredient the catalogue lacks. It pairs with nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
// Built with a struct literal by the app, as `Lot` is.
// ast-grep-ignore: non-exhaustive-pub-struct
pub struct Ingredient {
    pub name: String,
    pub slot: Slot,
    pub animal: Animal,
    /// Hands-on minutes to cook it as part of a meal.
    pub minutes: u32,
    /// How a vegetable can be prepared: at least one for a vegetable, none
    /// for any other slot.
    pub preps: Vec<Prep>,
}

/// One suggested meal: its lots, the links that joined them and the numbers
/// it was ranked by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Meal {
    /// One lot per slot the meal fills, protein first, then carb,
    /// vegetable and sauce, as far as the kitchen fills them.
    pub lots: Vec<MealLot>,
    /// The strong pairing links between its ingredients.
    pub links: Vec<Link>,
    /// The dish (`data/dishes.csv`) its ingredients make, if one fits.
    pub dish: Option<String>,
    /// Days to the first use-by of its lots; none when no lot has a date.
    pub days_left: Option<i64>,
    /// The hands-on minutes of its longest part.
    pub minutes: i64,
    /// The mean score of the links over every pair of its lots.
    pub pairing: f64,
    /// The mean lift of its ingredients over the mean rating.
    pub liking: f64,
    /// What one serving costs, in US dollars.
    pub cost: f64,
    /// The score it was ranked by, higher first.
    pub score: f64,
}

/// One lot of a meal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MealLot {
    pub slot: Slot,
    /// The app's id of the lot.
    pub lot: String,
    pub ingredient: String,
    pub use_by: Option<Date>,
    /// Days from the day asked to the use-by; none without one.
    pub days_left: Option<i64>,
    pub date_source: DateSource,
    pub servings_left: f64,
    /// How much better than the mean the person likes the ingredient.
    pub lift: f64,
    /// How the vegetable is prepared; none for any other slot.
    pub prep: Option<Prep>,
}

/// A strong pairing link between two ingredients of a meal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Link {
    pub a: String,
    pub b: String,
    pub score: f64,
}

/// A kitchen kept in one Relate store. Only one open of a store at a time.
pub struct Kitchen {
    store: Store,
}

impl Kitchen {
    /// Open (or create) the store at `path`, a `.rl` file, and load the
    /// built-in catalogue, pairings and dishes when the store has none.
    pub fn open(path: &Path) -> Result<Kitchen> {
        let path = path
            .to_str()
            .ok_or_else(|| Error::Invalid(format!("not a UTF-8 path: {}", path.display())))?;
        let options = OpenOptions {
            load_threads: Some(LOAD_THREADS),
            ..OpenOptions::default()
        };
        let mut store = Store::open_with(path, options).map_err(opening)?;
        store
            .atomic(|s| {
                let loaded = s.scalar("MATCH (p:Product) RETURN count(p) > 0", Json::Null)?;
                if loaded != Json::Bool(true) {
                    crate::load_committed(s)?;
                }
                Ok(())
            })
            .map_err(opening)?;
        Ok(Kitchen { store })
    }

    /// Add an ingredient the catalogue lacks, or change one added before.
    pub fn put_ingredient(&mut self, ingredient: &Ingredient) -> Result<()> {
        if ingredient.name.trim().is_empty() {
            return Err(Error::Invalid("an ingredient needs a name".into()));
        }
        if (ingredient.slot == Slot::Vegetable) == ingredient.preps.is_empty() {
            return Err(Error::Invalid(format!(
                "{}: a vegetable needs at least one prep, and only a vegetable has preps",
                ingredient.name
            )));
        }
        let name = ingredient.name.as_str();
        Ok(self.store.atomic(|s| {
            let found = s.scalar(
                "MATCH (i:Ingredient {name: $name}) RETURN coalesce(i.host, false)",
                json!({"name": name}),
            )?;
            if found == Json::Bool(false) {
                return Err(LibraryError::invalid(
                    format!("{name} is in the catalogue"),
                    "Use the catalogue's ingredient.",
                ));
            }
            s.run(
                "MERGE (i:Ingredient {name: $name})
                 SET i.host = true, i.slot = $slot, i.animal = $animal, i.minutes = $minutes, i.preps = $preps",
                json!({"name": name, "slot": ingredient.slot.name(), "animal": ingredient.animal,
                       "minutes": ingredient.minutes, "preps": ingredient.preps}),
            )
        })?)
    }

    /// Add a lot, or change the lot with its id.
    pub fn put_lot(&mut self, lot: &Lot) -> Result<()> {
        Ok(self.store.atomic(|s| write_lot(s, lot))?)
    }

    /// Take the lot with this id out of the kitchen; nothing happens when
    /// there is none.
    pub fn remove_lot(&mut self, id: &str) -> Result<()> {
        Ok(self.store.atomic(|s| {
            s.run(
                "MATCH (l:Lot {host: $id}) DETACH DELETE l",
                json!({"id": id}),
            )
        })?)
    }

    /// Make the kitchen hold exactly `lots`: add the new, change the
    /// changed and remove the rest, in one transaction. When one lot fails,
    /// nothing changes.
    pub fn mirror(&mut self, lots: &[Lot]) -> Result<()> {
        let mut seen = HashSet::new();
        for lot in lots {
            if !seen.insert(lot.id.as_str()) {
                return Err(Error::Invalid(format!("lot {:?} is listed twice", lot.id)));
            }
        }
        let ids: Vec<&str> = seen.into_iter().collect();
        Ok(self.store.atomic(|s| {
            s.run(
                "MATCH (l:Lot) WHERE l.host IS NOT NULL AND NOT l.host IN $ids DETACH DELETE l",
                json!({"ids": ids}),
            )?;
            for lot in lots {
                write_lot(s, lot)?;
            }
            Ok(())
        })?)
    }

    /// Up to `limit` meals from the kitchen on `today`, best first, ranked
    /// as `suggest::suggest` ranks them. Empty when nothing makes a meal.
    pub fn suggest(&mut self, today: &Date, limit: u32) -> Result<Vec<Meal>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let answer = match crate::suggest::suggest(&mut self.store, today.as_str(), limit.into()) {
            Ok(answer) => answer,
            Err(LibraryError::NotFound { kind: "meal", .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let slots: Vec<Slot> = serde_json::from_value(answer["slots"].clone())
            .map_err(|e| Error::Store(e.to_string()))?;
        let found = self.store.rows(
            "MATCH (l:Lot) WHERE l.host IS NOT NULL RETURN l.id AS id, l.host AS host, l.dated AS dated",
            Json::Null,
        )?;
        let mut lots: HashMap<String, (String, DateSource)> = HashMap::new();
        for row in found {
            let source = serde_json::from_value(row["dated"].clone())
                .map_err(|e| Error::Store(e.to_string()))?;
            let id = row["id"].as_str().unwrap_or_default().to_string();
            let host = row["host"].as_str().unwrap_or_default().to_string();
            lots.insert(id, (host, source));
        }
        let mut meals = Vec::new();
        for meal in answer["meals"].as_array().into_iter().flatten() {
            meals.push(typed_meal(meal, &slots, &lots)?);
        }
        Ok(meals)
    }

    /// Write what is committed into the store file now: the app calls it
    /// when it goes to the background.
    pub fn checkpoint(&mut self) -> Result<()> {
        Ok(self.store.checkpoint()?)
    }

    /// Checkpoint and release the store.
    pub fn close(self) -> Result<()> {
        Ok(self.store.close()?)
    }
}

/// An error while opening: anything but a lock means the file cannot be
/// opened or read.
fn opening(e: LibraryError) -> Error {
    match Error::from(e) {
        Error::Locked => Error::Locked,
        Error::Unreadable(m)
        | Error::Store(m)
        | Error::Invalid(m)
        | Error::UnknownIngredient(m) => Error::Unreadable(m),
    }
}

/// Write one lot, inside the caller's transaction.
fn write_lot(store: &mut Store, lot: &Lot) -> crate::Result<()> {
    if lot.id.is_empty() {
        return Err(LibraryError::invalid(
            "a lot needs an id",
            "Give the lot an id.",
        ));
    }
    if !(lot.servings > 0.0 && lot.servings.is_finite()) {
        return Err(LibraryError::invalid(
            format!(
                "lot {:?}: servings must be above zero, got {}",
                lot.id, lot.servings
            ),
            "Give the servings it holds.",
        ));
    }
    let found = store.rows(
        "MATCH (i:Ingredient {name: $name})
         RETURN i.home AS home,
                {Freezer: i.freezer_days, Fridge: i.fridge_days, Pantry: i.pantry_days, Ferments: i.ferments_days} AS shelf",
        json!({"name": lot.ingredient}),
    )?;
    let row = found
        .into_iter()
        .next()
        .ok_or_else(|| LibraryError::not_found("ingredient", lot.ingredient.as_str()))?;
    // Where the catalogue keeps it by default, as `kitchen::add` counts it.
    let shelf_days = row["home"]
        .as_str()
        .and_then(|home| row["shelf"][home].as_i64());
    let source = match (&lot.use_by, shelf_days) {
        (Some(_), _) => DateSource::Given,
        (None, Some(_)) => DateSource::ShelfLife,
        (None, None) => DateSource::Undated,
    };
    let id = format!("{LOT_PREFIX}{}", lot.id);
    let cost = lot.cost_cents.map(|c| f64::from(c) / 100.0);
    store.run(
        "MERGE (l:Lot {id: $id})
         SET l.host = $host, l.kind = 'bought', l.slot = $slot, l.servings = $servings,
             l.servings_left = $servings, l.cost = $cost, l.bought = date($bought), l.dated = $dated,
             l.use_by = CASE WHEN $use_by IS NOT NULL THEN date($use_by)
                             WHEN $days IS NOT NULL THEN date($bought) + duration({days: $days}) END",
        json!({"id": id, "host": lot.id, "slot": lot.slot.name(), "servings": lot.servings,
               "cost": cost, "bought": lot.bought.as_str(), "dated": source.name(),
               "use_by": lot.use_by.as_ref().map(Date::as_str), "days": shelf_days}),
    )?;
    store.run(
        "MATCH (l:Lot {id: $id})-[r:OF]->() DELETE r",
        json!({"id": id}),
    )?;
    store.run(
        "MATCH (l:Lot {id: $id}), (i:Ingredient {name: $name}) CREATE (l)-[:OF]->(i)",
        json!({"id": id, "name": lot.ingredient}),
    )
}

/// One meal of `suggest::suggest`'s answer as a typed `Meal`, its lots named
/// by the app's ids (`lots`: pvsc's id to the app's and the date's source).
fn typed_meal(
    meal: &Json,
    slots: &[Slot],
    lots: &HashMap<String, (String, DateSource)>,
) -> Result<Meal> {
    let bad = |what: &str| Error::Store(format!("suggest answered a meal without {what}"));
    let mut picks = Vec::new();
    for &slot in slots {
        let pick = &meal[slot.name()];
        let id = pick["lot"].as_str().ok_or_else(|| bad("a lot"))?;
        let (lot, date_source) = lots
            .get(id)
            .cloned()
            .ok_or_else(|| Error::Store(format!("{id} is not a lot the app put in")))?;
        let use_by = match pick["use_by"].as_str() {
            Some(d) => Some(d.parse()?),
            None => None,
        };
        let prep = match &pick["prep"] {
            Json::Null => None,
            p => Some(serde_json::from_value(p.clone()).map_err(|e| Error::Store(e.to_string()))?),
        };
        picks.push(MealLot {
            slot,
            lot,
            ingredient: pick["ingredient"]
                .as_str()
                .ok_or_else(|| bad("an ingredient"))?
                .to_string(),
            use_by,
            days_left: pick["days_left"].as_i64(),
            date_source,
            servings_left: pick["servings_left"].as_f64().unwrap_or_default(),
            lift: pick["lift"].as_f64().unwrap_or_default(),
            prep,
        });
    }
    let mut links = Vec::new();
    for link in meal["why"]["links"].as_array().into_iter().flatten() {
        links.push(Link {
            a: link["a"].as_str().unwrap_or_default().to_string(),
            b: link["b"].as_str().unwrap_or_default().to_string(),
            score: link["score"].as_f64().unwrap_or_default(),
        });
    }
    Ok(Meal {
        lots: picks,
        links,
        dish: meal["dish"].as_str().map(str::to_string),
        days_left: meal["days_left"].as_i64(),
        minutes: meal["minutes"].as_i64().unwrap_or_default(),
        pairing: meal["pairing"].as_f64().unwrap_or_default(),
        liking: meal["liking"].as_f64().unwrap_or_default(),
        cost: meal["cost"].as_f64().unwrap_or_default(),
        score: meal["score"].as_f64().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const TODAY: &str = "2026-12-06";

    fn day(text: &str) -> Date {
        text.parse().unwrap()
    }

    fn in_memory() -> Kitchen {
        Kitchen::open(Path::new(":memory:")).unwrap()
    }

    /// A fresh, empty directory for one test's store.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pvsc-host-{name}-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        dir
    }

    fn lot(id: &str, ingredient: &str, slot: Slot, bought: &str) -> Lot {
        Lot {
            id: id.into(),
            ingredient: ingredient.into(),
            slot,
            servings: 3.0,
            use_by: None,
            bought: day(bought),
            cost_cents: None,
        }
    }

    fn dated(mut lot: Lot, use_by: &str) -> Lot {
        lot.use_by = Some(day(use_by));
        lot
    }

    fn made_up(name: &str, slot: Slot) -> Ingredient {
        Ingredient {
            name: name.into(),
            slot,
            animal: Animal::Plant,
            minutes: 10,
            preps: if slot == Slot::Vegetable {
                vec![Prep::Fresh]
            } else {
                vec![]
            },
        }
    }

    /// Every lot the app put in: its id, ingredient, servings, use-by and
    /// where the use-by came from.
    fn held(kitchen: &mut Kitchen) -> Json {
        json!(
            kitchen
                .store
                .rows(
                    "MATCH (l:Lot)-[:OF]->(i:Ingredient)
                     RETURN l.host AS id, i.name AS ingredient, l.servings_left AS servings,
                            toString(l.use_by) AS use_by, l.dated AS dated
                     ORDER BY id",
                    Json::Null,
                )
                .unwrap()
        )
    }

    /// The answer of `suggest::suggest` with every lot id left out.
    fn without_lots(json: &Json) -> Json {
        match json {
            Json::Object(map) => Json::Object(
                map.iter()
                    .filter(|(k, _)| *k != "lot")
                    .map(|(k, v)| (k.clone(), without_lots(v)))
                    .collect(),
            ),
            Json::Array(items) => Json::Array(items.iter().map(without_lots).collect()),
            other => other.clone(),
        }
    }

    fn ingredients(meal: &Meal) -> Vec<&str> {
        meal.lots.iter().map(|l| l.ingredient.as_str()).collect()
    }

    #[test]
    fn a_date_is_a_real_day() {
        assert_eq!(day("2028-02-29").as_str(), "2028-02-29");
        for bad in [
            "2026-02-29",
            "2026-13-01",
            "2026-1-01",
            "2026-12-6",
            "26-12-06",
            "today",
            "2026/12/06",
        ] {
            assert!(bad.parse::<Date>().is_err(), "{bad}");
        }
        assert_eq!(
            serde_json::from_value::<Date>(json!("2026-12-06")).unwrap(),
            day(TODAY)
        );
        assert!(serde_json::from_value::<Date>(json!("2026-12-32")).is_err());
    }

    #[test]
    fn the_catalogue_loads_once_and_the_lots_stay() {
        let dir = scratch("reopen");
        let path = dir.join("kitchen.rl");
        let mut kitchen = Kitchen::open(&path).unwrap();
        kitchen
            .put_lot(&lot("a", "rice", Slot::Carb, "2026-12-01"))
            .unwrap();
        // A change the catalogue would undo if it loaded again.
        kitchen
            .store
            .run(
                "MATCH (i:Ingredient {name: 'rice'}) SET i.minutes = 99",
                Json::Null,
            )
            .unwrap();
        let count = |k: &mut Kitchen| {
            k.store
                .scalar("MATCH (i:Ingredient) RETURN count(i)", Json::Null)
                .unwrap()
        };
        let ingredients = count(&mut kitchen);
        let before = held(&mut kitchen);
        kitchen.checkpoint().unwrap();
        kitchen.close().unwrap();

        let mut kitchen = Kitchen::open(&path).unwrap();
        assert_eq!(
            kitchen
                .store
                .scalar(
                    "MATCH (i:Ingredient {name: 'rice'}) RETURN i.minutes",
                    Json::Null
                )
                .unwrap(),
            json!(99),
            "the catalogue did not load again"
        );
        assert_eq!(count(&mut kitchen), ingredients);
        assert_eq!(held(&mut kitchen), before);
        assert_eq!(before[0]["id"], "a");
        kitchen.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lot_is_put_changed_and_removed() {
        let mut kitchen = in_memory();
        // Chicken thighs keep 2 days in the Fridge, their home.
        kitchen
            .put_lot(&lot("a", "chicken thighs", Slot::Protein, "2026-12-05"))
            .unwrap();
        assert_eq!(
            held(&mut kitchen),
            json!([{"id": "a", "ingredient": "chicken thighs", "servings": 3.0, "use_by": "2026-12-07", "dated": "shelf_life"}])
        );
        let mut changed = dated(
            lot("a", "firm tofu", Slot::Protein, "2026-12-05"),
            "2026-12-20",
        );
        changed.servings = 1.5;
        kitchen.put_lot(&changed).unwrap();
        assert_eq!(
            held(&mut kitchen),
            json!([{"id": "a", "ingredient": "firm tofu", "servings": 1.5, "use_by": "2026-12-20", "dated": "given"}]),
            "one lot, of its new ingredient only"
        );
        kitchen.remove_lot("a").unwrap();
        assert_eq!(held(&mut kitchen), json!([]));
        kitchen.remove_lot("a").unwrap();

        let err = kitchen
            .put_lot(&lot("b", "dragonfruit", Slot::Vegetable, TODAY))
            .unwrap_err();
        assert_eq!(err, Error::UnknownIngredient("dragonfruit".into()));
        let mut empty = lot("b", "rice", Slot::Carb, TODAY);
        empty.servings = 0.0;
        assert!(matches!(kitchen.put_lot(&empty), Err(Error::Invalid(_))));
        assert_eq!(held(&mut kitchen), json!([]));
    }

    #[test]
    fn mirror_changes_everything_in_one_transaction_or_nothing() {
        let mut kitchen = in_memory();
        kitchen
            .mirror(&[
                lot("a", "rice", Slot::Carb, "2026-12-01"),
                lot("b", "salsa", Slot::Sauce, "2026-12-01"),
            ])
            .unwrap();
        let mut b = dated(lot("b", "salsa", Slot::Sauce, "2026-12-01"), "2026-12-09");
        b.servings = 1.0;
        kitchen
            .mirror(&[
                b.clone(),
                lot("c", "lettuce", Slot::Vegetable, "2026-12-04"),
            ])
            .unwrap();
        let after = held(&mut kitchen);
        assert_eq!(
            after,
            json!([
                {"id": "b", "ingredient": "salsa", "servings": 1.0, "use_by": "2026-12-09", "dated": "given"},
                {"id": "c", "ingredient": "lettuce", "servings": 3.0, "use_by": "2026-12-11", "dated": "shelf_life"},
            ]),
            "a removed, b changed, c added"
        );

        // The last lot fails: the removal of c and the new d before it are undone.
        let err = kitchen
            .mirror(&[
                lot("b", "salsa", Slot::Sauce, "2026-12-02"),
                lot("d", "rice", Slot::Carb, TODAY),
                lot("e", "dragonfruit", Slot::Vegetable, TODAY),
            ])
            .unwrap_err();
        assert_eq!(err, Error::UnknownIngredient("dragonfruit".into()));
        assert_eq!(held(&mut kitchen), after);
        let twice = kitchen.mirror(&[b.clone(), b]).unwrap_err();
        assert!(matches!(twice, Error::Invalid(_)), "{twice}");
        assert_eq!(held(&mut kitchen), after);
    }

    #[test]
    fn an_ingredient_the_catalogue_lacks() {
        let mut kitchen = in_memory();
        kitchen
            .put_ingredient(&made_up("seitan", Slot::Protein))
            .unwrap();
        kitchen
            .put_ingredient(&made_up("kohlrabi", Slot::Vegetable))
            .unwrap();
        // Put again: it changes, it is not refused.
        let mut slower = made_up("seitan", Slot::Protein);
        slower.minutes = 12;
        kitchen.put_ingredient(&slower).unwrap();
        assert!(matches!(
            kitchen.put_ingredient(&made_up("rice", Slot::Carb)),
            Err(Error::Invalid(_))
        ));
        let mut bare = made_up("romanesco", Slot::Vegetable);
        bare.preps.clear();
        assert!(matches!(
            kitchen.put_ingredient(&bare),
            Err(Error::Invalid(_))
        ));

        // Both take part in a meal with catalogue lots, and the vegetable
        // has no shelf life, so its lot has no date.
        kitchen
            .mirror(&[
                lot("p", "seitan", Slot::Protein, "2026-12-05"),
                lot("c", "rice", Slot::Carb, "2026-12-01"),
                lot("s", "salsa", Slot::Sauce, "2026-12-01"),
                lot("v", "kohlrabi", Slot::Vegetable, "2026-12-05"),
            ])
            .unwrap();
        let meals = kitchen.suggest(&day(TODAY), 3).unwrap();
        assert_eq!(meals.len(), 1);
        assert_eq!(
            ingredients(&meals[0]),
            ["seitan", "rice", "kohlrabi", "salsa"]
        );
        assert_eq!(meals[0].minutes, 20, "the rice's minutes");
        let kohlrabi = &meals[0].lots[2];
        assert_eq!(
            (
                kohlrabi.lot.as_str(),
                kohlrabi.days_left,
                kohlrabi.date_source,
                kohlrabi.prep
            ),
            ("v", None, DateSource::Undated, Some(Prep::Fresh))
        );
        assert_eq!(meals[0].lots[3].date_source, DateSource::ShelfLife);
    }

    #[test]
    fn a_lot_of_the_app_pairs_and_ranks_like_a_bought_one() {
        let bought = [
            ("chicken thighs", "2026-12-05", Slot::Protein, 3.0, 249),
            ("firm tofu", "2026-12-04", Slot::Protein, 3.0, 229),
            ("rice", "2026-12-01", Slot::Carb, 20.0, 219),
            ("spaghetti", "2026-12-02", Slot::Carb, 4.0, 125),
            ("salsa", "2026-12-01", Slot::Sauce, 8.0, 229),
            ("lettuce", "2026-12-04", Slot::Vegetable, 4.0, 199),
            ("broccoli", "2026-12-04", Slot::Vegetable, 3.0, 179),
        ];
        let pairs: Vec<(&str, &str)> = bought.iter().map(|b| (b.0, b.1)).collect();
        let mut store = crate::testing::kitchen_with(&pairs);
        let expected = crate::suggest::suggest(&mut store, TODAY, 5).unwrap();

        let mut kitchen = in_memory();
        let mut lots = Vec::new();
        for (n, (ingredient, date, slot, servings, cents)) in bought.into_iter().enumerate() {
            let mut lot = lot(&format!("{}", n + 1), ingredient, slot, date);
            lot.servings = servings;
            lot.cost_cents = Some(cents);
            lots.push(lot);
        }
        kitchen.mirror(&lots).unwrap();
        let got = crate::suggest::suggest(&mut kitchen.store, TODAY, 5).unwrap();
        assert!(
            expected["meals"][0]["why"]["links"]
                .as_array()
                .is_some_and(|l| !l.is_empty()),
            "{expected:#}"
        );
        assert_eq!(without_lots(&got), without_lots(&expected));
    }

    #[test]
    fn suggest_is_the_library_ranking_typed() {
        let mut kitchen = in_memory();
        kitchen
            .mirror(&[
                lot("p1", "chicken thighs", Slot::Protein, "2026-12-05"),
                lot("p2", "chicken thighs", Slot::Protein, "2026-12-04"),
                lot("p3", "eggs", Slot::Protein, "2026-12-01"),
                lot("p4", "black beans", Slot::Protein, "2026-12-01"),
                lot("c1", "rice", Slot::Carb, "2026-12-01"),
                lot("c2", "spaghetti", Slot::Carb, "2026-12-02"),
                lot("s1", "salsa", Slot::Sauce, "2026-12-01"),
                dated(
                    lot("v1", "lettuce", Slot::Vegetable, "2026-12-04"),
                    "2026-12-07",
                ),
                lot("v2", "broccoli", Slot::Vegetable, "2026-12-04"),
            ])
            .unwrap();
        let meals = kitchen.suggest(&day(TODAY), 4).unwrap();
        let library = crate::suggest::suggest(&mut kitchen.store, TODAY, 4).unwrap();
        let slots = ["protein", "carb", "vegetable", "sauce"];
        let expected: Vec<Vec<(String, String)>> = library["meals"]
            .as_array()
            .unwrap()
            .iter()
            .map(|meal| {
                slots
                    .iter()
                    .map(|s| {
                        let id = meal[*s]["lot"].as_str().unwrap();
                        (
                            id.strip_prefix(LOT_PREFIX).unwrap().to_string(),
                            meal[*s]["ingredient"].as_str().unwrap().to_string(),
                        )
                    })
                    .collect()
            })
            .collect();
        let got: Vec<Vec<(String, String)>> = meals
            .iter()
            .map(|meal| {
                meal.lots
                    .iter()
                    .map(|l| (l.lot.clone(), l.ingredient.clone()))
                    .collect()
            })
            .collect();
        assert!(got.len() >= 3, "{got:?}");
        assert_eq!(got, expected);
        assert_eq!(
            meals[0].score,
            library["meals"][0]["score"].as_f64().unwrap()
        );
        // The typed answer goes through serde both ways.
        let text = serde_json::to_string(&meals).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Meal>>(&text).unwrap(), meals);
    }

    #[test]
    fn no_meal_is_an_empty_answer() {
        let mut kitchen = in_memory();
        assert_eq!(kitchen.suggest(&day(TODAY), 3).unwrap(), []);
        // A sauce alone is not a meal.
        kitchen
            .put_lot(&lot("s", "salsa", Slot::Sauce, "2026-12-01"))
            .unwrap();
        assert_eq!(kitchen.suggest(&day(TODAY), 3).unwrap(), []);
        // Nor is a lot past its use-by.
        kitchen
            .put_lot(&dated(
                lot("p", "eggs", Slot::Protein, "2026-11-01"),
                "2026-12-01",
            ))
            .unwrap();
        assert_eq!(kitchen.suggest(&day(TODAY), 3).unwrap(), []);
    }

    #[test]
    fn a_lot_with_no_date_never_makes_a_meal_due() {
        let mut kitchen = in_memory();
        kitchen
            .put_ingredient(&made_up("seitan", Slot::Protein))
            .unwrap();
        kitchen
            .put_ingredient(&made_up("tempeh", Slot::Protein))
            .unwrap();
        // The two differ only in their dates: tempeh is due in 30 days,
        // seitan has none.
        kitchen
            .mirror(&[
                lot("seitan", "seitan", Slot::Protein, "2026-12-01"),
                dated(
                    lot("tempeh", "tempeh", Slot::Protein, "2026-12-01"),
                    "2027-01-05",
                ),
            ])
            .unwrap();
        let meals = kitchen.suggest(&day(TODAY), 2).unwrap();
        let firsts: Vec<(&str, Option<i64>)> = meals
            .iter()
            .map(|m| (m.lots[0].lot.as_str(), m.days_left))
            .collect();
        assert_eq!(
            firsts,
            [("tempeh", Some(30)), ("seitan", None)],
            "the dated lot is the more urgent"
        );
        assert!(meals[0].score > meals[1].score);

        // Beside a dated lot, an undated one leaves the meal's days to it.
        kitchen
            .put_lot(&dated(
                lot("rice", "rice", Slot::Carb, "2026-12-01"),
                "2026-12-16",
            ))
            .unwrap();
        kitchen.remove_lot("tempeh").unwrap();
        let library = crate::suggest::suggest(&mut kitchen.store, TODAY, 1).unwrap();
        assert_eq!(
            library["meals"][0]["why"]["due_first"]["lot"], "host-rice",
            "{library:#}"
        );
        let meal = &kitchen.suggest(&day(TODAY), 1).unwrap()[0];
        assert_eq!(ingredients(meal), ["seitan", "rice"]);
        assert_eq!(meal.days_left, Some(10));
    }

    #[test]
    fn only_the_ingredients_due_first_enter_the_ranking() {
        let mut kitchen = in_memory();
        let mut lots = Vec::new();
        // 18 proteins: 17 due in 1 to 17 days, one with no date.
        for n in 1..=18 {
            let name = format!("protein {n:02}");
            kitchen
                .put_ingredient(&made_up(&name, Slot::Protein))
                .unwrap();
            let lot = lot(&name, &name, Slot::Protein, "2026-12-01");
            lots.push(if n <= 17 {
                dated(lot, &format!("2026-12-{:02}", 6 + n))
            } else {
                lot
            });
        }
        kitchen.mirror(&lots).unwrap();
        let meals = kitchen.suggest(&day(TODAY), 30).unwrap();
        let mut mains: Vec<&str> = meals.iter().map(|m| m.lots[0].lot.as_str()).collect();
        mains.sort();
        let expected: Vec<String> = (1..=16).map(|n| format!("protein {n:02}")).collect();
        assert_eq!(mains, expected, "one meal per protein, the 16 due first");
    }

    #[test]
    fn the_same_day_gives_the_same_answer_and_another_moves_the_days() {
        let mut kitchen = in_memory();
        kitchen
            .mirror(&[
                lot("p", "firm tofu", Slot::Protein, "2026-12-04"),
                lot("c", "rice", Slot::Carb, "2026-12-01"),
                lot("s", "salsa", Slot::Sauce, "2026-12-01"),
                lot("v", "broccoli", Slot::Vegetable, "2026-12-04"),
            ])
            .unwrap();
        let first = kitchen.suggest(&day(TODAY), 3).unwrap();
        assert_eq!(kitchen.suggest(&day(TODAY), 3).unwrap(), first);
        let later = kitchen.suggest(&day("2026-12-08"), 3).unwrap();
        let days = |meals: &[Meal]| -> Vec<Option<i64>> {
            meals[0].lots.iter().map(|l| l.days_left).collect()
        };
        let moved: Vec<Option<i64>> = days(&first).into_iter().map(|d| d.map(|d| d - 2)).collect();
        assert_eq!(days(&later), moved);
        assert_eq!(later[0].days_left, first[0].days_left.map(|d| d - 2));
    }

    #[test]
    fn a_second_open_is_locked_and_a_damaged_file_is_unreadable() {
        let dir = scratch("locked");
        let path = dir.join("kitchen.rl");
        let kitchen = Kitchen::open(&path).unwrap();
        assert_eq!(Kitchen::open(&path).err(), Some(Error::Locked));
        kitchen.close().unwrap();
        Kitchen::open(&path).unwrap().close().unwrap();

        let damaged = dir.join("damaged.rl");
        std::fs::write(&damaged, b"not a relate store, only some bytes").unwrap();
        let err = Kitchen::open(&damaged).err();
        assert!(matches!(err, Some(Error::Unreadable(_))), "{err:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
