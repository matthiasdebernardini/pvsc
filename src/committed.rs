//! The committed data under `data/`, built into the library.

use crate::error::Result;
use crate::store::Store;
use crate::{catalog, dishes, pairings};

/// Load the committed catalogue, pairings and dishes, built into the library.
pub fn load_committed(store: &mut Store) -> Result<()> {
    catalog::load(store, &catalog::parse(catalog::BUILT_IN)?)?;
    pairings::load(store, &pairings::parse_csv(pairings::BUILT_IN)?)?;
    dishes::load(store, &dishes::parse(dishes::BUILT_IN)?)?;
    Ok(())
}
