//! Test helpers shared by the modules' tests.

use crate::kitchen::{self, NewLot};
use crate::{Store, catalog, dishes, pairings};

/// A `:memory:` store with the committed catalogue, strong pairings and
/// dishes, and one bought lot per `(ingredient, date)`, numbered `lot-1`,
/// `lot-2`, ...
pub fn kitchen_with(lots: &[(&str, &str)]) -> Store {
    let mut store = Store::open(":memory:").unwrap();
    let ingredients = catalog::parse(include_str!("../data/catalog.csv")).unwrap();
    catalog::load(&mut store, &ingredients).unwrap();
    let saved = pairings::parse_csv(include_str!("../data/pairings.csv")).unwrap();
    pairings::load(&mut store, &saved).unwrap();
    let dishes = dishes::parse(include_str!("../data/dishes.csv")).unwrap();
    dishes::load(&mut store, &dishes).unwrap();
    for (ingredient, date) in lots {
        kitchen::add(
            &mut store,
            NewLot {
                ingredient,
                date: Some(date),
                ..Default::default()
            },
        )
        .unwrap();
    }
    store
}
