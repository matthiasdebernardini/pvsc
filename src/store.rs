//! Open and close the Relate store, run Cypher with JSON parameters, and keep
//! the schema (constraints and fixed nodes) in place.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use relate::{Connection, Database, OpenMode, OpenOptions, Value};
use serde_json::{Map, Value as Json};

use crate::error::{Error, Result};

/// The store judges inspect: one `.rl` bundle in the repo.
pub const DEFAULT_DB: &str = "data/pvsc.rl";

/// One result row, keyed by column name.
pub type Row = Map<String, Json>;

/// Uniqueness constraints: one statement each, safe to run on every open.
/// `open` also makes the fixed nodes: the four `Location`s and a `Slot` per
/// PCSV slot (a dish's need for any ingredient of a slot links to it).
const SCHEMA: &[&str] = &[
    "CREATE CONSTRAINT ingredient_name IF NOT EXISTS FOR (n:Ingredient) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT product_id IF NOT EXISTS FOR (n:Product) REQUIRE n.id IS UNIQUE",
    "CREATE CONSTRAINT store_name IF NOT EXISTS FOR (n:Store) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT location_name IF NOT EXISTS FOR (n:Location) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT lot_id IF NOT EXISTS FOR (n:Lot) REQUIRE n.id IS UNIQUE",
    "CREATE CONSTRAINT person_name IF NOT EXISTS FOR (n:Person) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT meal_id IF NOT EXISTS FOR (n:Meal) REQUIRE n.id IS UNIQUE",
    "CREATE CONSTRAINT trip_id IF NOT EXISTS FOR (n:Trip) REQUIRE n.id IS UNIQUE",
    "CREATE CONSTRAINT dish_name IF NOT EXISTS FOR (n:Dish) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT slot_name IF NOT EXISTS FOR (n:Slot) REQUIRE n.name IS UNIQUE",
    "CREATE CONSTRAINT week_start IF NOT EXISTS FOR (n:Week) REQUIRE n.start IS UNIQUE",
];

/// An open store. The CLI opens it for one command and closes it after, so
/// the single-file bundle is never read beside a writer.
pub struct Store {
    // Declared before `db` so the connection drops first.
    conn: Connection,
    db: Database,
    path: String,
}

impl Store {
    /// Open (or create) the store at `path` — a `.rl` file, a directory, or
    /// `:memory:` — and make sure the schema is in place.
    pub fn open(path: &str) -> Result<Store> {
        Store::open_with(path, OpenOptions::default())
    }

    /// `open` with Relate's open options, such as a cap on its load threads.
    pub fn open_with(path: &str, options: OpenOptions) -> Result<Store> {
        if path != ":memory:"
            && let Some(parent) = Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::open_with(path, options)?;
        let conn = db.connect()?;
        let mut store = Store {
            conn,
            db,
            path: path.to_string(),
        };
        for statement in SCHEMA {
            store.conn.query(statement)?;
        }
        store.run(
            "UNWIND $names AS name MERGE (:Location {name: name})",
            serde_json::json!({"names": crate::catalog::LOCATIONS}),
        )?;
        store.run(
            "UNWIND $names AS name MERGE (:Slot {name: name})",
            serde_json::json!({"names": crate::catalog::SLOTS}),
        )?;
        Ok(store)
    }

    /// Open the store at `path` read-only: every write is refused and the
    /// file is left exactly as it was. A missing store is not created. On
    /// `:memory:` there is nothing to keep, so this is a fresh store as
    /// `open` makes it.
    pub fn open_read_only(path: &str) -> Result<Store> {
        if path == ":memory:" {
            return Store::open(path);
        }
        if !Path::new(path).exists() {
            return Err(Error::not_found("store", path));
        }
        let db = Database::open_with(path, OpenOptions::with_mode(OpenMode::ReadOnly))?;
        let conn = db.connect()?;
        Ok(Store {
            conn,
            db,
            path: path.to_string(),
        })
    }

    /// Start a transaction: what follows is written by `commit` or dropped
    /// by `rollback`. Transactions do not nest.
    pub fn begin(&mut self) -> Result<()> {
        Ok(self.conn.begin()?)
    }

    /// Write what the transaction did.
    pub fn commit(&mut self) -> Result<()> {
        self.conn.commit()?;
        Ok(())
    }

    /// Drop what the transaction did.
    pub fn rollback(&mut self) -> Result<()> {
        Ok(self.conn.rollback()?)
    }

    /// Checkpoint what this session wrote and release the store.
    pub fn close(self) -> Result<()> {
        let Store { conn, db, .. } = self;
        drop(conn);
        db.checkpoint_if_pending()?;
        Ok(())
    }

    /// Write what is committed into the store file now, and keep it open.
    pub fn checkpoint(&self) -> Result<()> {
        Ok(self.db.checkpoint()?)
    }

    /// The path the store was opened from (`:memory:` for a store in memory).
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Run one statement with parameters given as a JSON object, and return
    /// its rows as JSON objects.
    pub fn rows(&mut self, cypher: &str, params: Json) -> Result<Vec<Row>> {
        let result = self.conn.query_with_params(cypher, to_params(params)?)?;
        let columns = result.header.columns.clone();
        Ok(result
            .rows
            .iter()
            .map(|row| {
                columns
                    .iter()
                    .cloned()
                    .zip(row.iter().map(to_json))
                    .collect()
            })
            .collect())
    }

    /// Run one statement and ignore its rows.
    pub fn run(&mut self, cypher: &str, params: Json) -> Result<()> {
        self.conn.query_with_params(cypher, to_params(params)?)?;
        Ok(())
    }

    /// Run `f` inside a transaction and roll it back, whatever `f` answers:
    /// a "what if" that leaves the store as it was.
    pub fn rolled_back<T>(&mut self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        self.begin()?;
        let out = f(self);
        self.rollback()?;
        out
    }

    /// Run `f` inside a transaction: commit when it answers Ok, roll back
    /// when it fails, so a failed command leaves the store as it was.
    pub fn atomic<T>(&mut self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        self.begin()?;
        match f(self) {
            Ok(value) => {
                self.commit()?;
                Ok(value)
            }
            Err(e) => {
                self.rollback()?;
                Err(e)
            }
        }
    }

    /// The first row's first column, or `Null` when there is no row.
    pub fn scalar(&mut self, cypher: &str, params: Json) -> Result<Json> {
        let rows = self.rows(cypher, params)?;
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next())
            .map(|(_, v)| v)
            .unwrap_or(Json::Null))
    }

    /// Today's date from the engine's clock, as `YYYY-MM-DD`.
    pub fn today(&mut self) -> Result<String> {
        Ok(self
            .scalar("RETURN toString(date()) AS d", Json::Null)?
            .as_str()
            .unwrap_or_default()
            .to_string())
    }

    /// Node counts per label and the constraint names: a quick look inside.
    pub fn status(&mut self) -> Result<Json> {
        let labels = self.rows(
            "MATCH (n) UNWIND labels(n) AS label RETURN label, count(*) AS nodes ORDER BY label",
            Json::Null,
        )?;
        let constraints = self.rows(
            "SHOW CONSTRAINTS YIELD name RETURN name ORDER BY name",
            Json::Null,
        )?;
        Ok(serde_json::json!({
            "path": self.path,
            "labels": labels,
            "constraints": constraints.into_iter().filter_map(|r| r.get("name").cloned()).collect::<Vec<_>>(),
        }))
    }
}

fn to_params(params: Json) -> Result<BTreeMap<String, Value>> {
    match params {
        Json::Null => Ok(BTreeMap::new()),
        Json::Object(map) => Ok(map.into_iter().map(|(k, v)| (k, to_value(v))).collect()),
        other => Err(Error::invalid(
            format!("query parameters must be a JSON object, got {other}"),
            "Pass parameters as json!({...}).",
        )),
    }
}

fn to_value(json: Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(s) => Value::String(s.into()),
        Json::Array(items) => Value::List(Arc::new(items.into_iter().map(to_value).collect())),
        Json::Object(map) => Value::Map(Arc::new(
            map.into_iter().map(|(k, v)| (k, to_value(v))).collect(),
        )),
    }
}

fn to_json(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(Json::Number)
            .unwrap_or(Json::Null),
        Value::String(s) => Json::String(s.to_string()),
        Value::List(items) => Json::Array(items.iter().map(to_json).collect()),
        Value::Map(map) => Json::Object(map.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
        other => Json::String(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn open_memory_store_has_schema() {
        let mut store = Store::open(":memory:").unwrap();
        let status = store.status().unwrap();
        let names = status["constraints"].as_array().unwrap();
        assert_eq!(names.len(), SCHEMA.len());
        assert!(names.contains(&json!("ingredient_name")));
        store.close().unwrap();
    }

    #[test]
    fn ingredient_names_are_unique() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .run("CREATE (:Ingredient {name: $n})", json!({"n": "rice"}))
            .unwrap();
        let err = store
            .run("CREATE (:Ingredient {name: $n})", json!({"n": "rice"}))
            .unwrap_err();
        assert_eq!(err.code(), "STORE_ERROR");
    }

    #[test]
    fn json_parameters_round_trip() {
        let mut store = Store::open(":memory:").unwrap();
        let row = store
            .rows(
                "RETURN $a AS a, $b AS b, $c AS c, $d AS d",
                json!({"a": 1, "b": 0.5, "c": ["x"], "d": {"k": true}}),
            )
            .unwrap();
        assert_eq!(
            json!(row[0]),
            json!({"a": 1, "b": 0.5, "c": ["x"], "d": {"k": true}})
        );
    }

    #[test]
    fn a_rolled_back_transaction_writes_nothing() {
        let mut store = Store::open(":memory:").unwrap();
        let seen = store
            .rolled_back(|s| {
                s.run("CREATE (:Location {name: 'Shelf'})", Json::Null)?;
                s.scalar(
                    "MATCH (l:Location {name: 'Shelf'}) RETURN count(l)",
                    Json::Null,
                )
            })
            .unwrap();
        assert_eq!(seen, json!(1), "the transaction sees its own write");
        assert_eq!(
            store
                .scalar(
                    "MATCH (l:Location {name: 'Shelf'}) RETURN count(l)",
                    Json::Null
                )
                .unwrap(),
            json!(0)
        );
        let err = store.rolled_back(|s| s.run("CREATE (:Location {name: 'Fridge'})", Json::Null));
        assert_eq!(
            err.unwrap_err().code(),
            "STORE_ERROR",
            "a failing write still rolls back"
        );
        store
            .run("CREATE (:Location {name: 'Shelf'})", Json::Null)
            .unwrap();
    }

    #[test]
    fn an_atomic_write_commits_on_ok_and_rolls_back_on_err() {
        let dir = std::env::temp_dir().join(format!("pvsc-atomic-test-{}", std::process::id()));
        let path = dir.join("t.rl");
        let path = path.to_str().unwrap();
        let mut store = Store::open(path).unwrap();
        store
            .atomic(|s| s.run("CREATE (:Location {name: 'Shelf'})", Json::Null))
            .unwrap();
        let failed: Result<()> = store.atomic(|s| {
            s.run("CREATE (:Location {name: 'Cellar'})", Json::Null)?;
            Err(Error::invalid("late failure", "none"))
        });
        assert!(failed.is_err());
        store.close().unwrap();
        let mut store = Store::open_read_only(path).unwrap();
        let count = |s: &mut Store, name: &str| {
            s.scalar(
                "MATCH (l:Location {name: $n}) RETURN count(l)",
                json!({"n": name}),
            )
            .unwrap()
        };
        assert_eq!(count(&mut store, "Shelf"), json!(1));
        assert_eq!(
            count(&mut store, "Cellar"),
            json!(0),
            "the failed write was rolled back"
        );
        assert!(
            store
                .run("CREATE (:Location {name: 'Attic'})", Json::Null)
                .is_err(),
            "a read-only store refuses writes"
        );
        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bundle_persists_across_close_and_open() {
        let dir = std::env::temp_dir().join(format!("pvsc-test-{}", std::process::id()));
        let path = dir.join("t.rl");
        let path = path.to_str().unwrap();
        let mut store = Store::open(path).unwrap();
        store
            .run("CREATE (:Location {name: 'Shelf'})", Json::Null)
            .unwrap();
        store.close().unwrap();
        let mut store = Store::open(path).unwrap();
        assert_eq!(
            store
                .scalar(
                    "MATCH (l:Location {name: 'Shelf'}) RETURN count(l)",
                    Json::Null
                )
                .unwrap(),
            json!(1)
        );
        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
