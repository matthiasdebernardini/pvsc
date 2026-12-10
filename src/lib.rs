//! PVSC: keep a kitchen in a Relate graph and plan meals and groceries with
//! the PCSV (Protein, Carbohydrate, Sauce, Vegetable) framework.
//!
//! The CLI in `main.rs` only parses arguments and calls this library, so the
//! same functions can sit behind another surface, such as an MCP server.
//! With `default-features = false` the library needs no command line, no
//! network and no tokio: the `cli` feature adds the demo and the simulation,
//! `fetch` the Epicure client. An app calls `host` and nothing else.

pub mod catalog;
pub mod committed;
#[cfg(feature = "cli")]
pub mod demo;
pub mod dishes;
pub mod error;
pub mod host;
pub mod kitchen;
pub mod learning;
pub mod meals;
pub mod pairings;
pub mod plan;
pub mod profile;
pub mod queries;
pub mod shop;
#[cfg(feature = "cli")]
pub mod simulate;
pub mod spending;
pub mod store;
pub mod suggest;
pub mod swap;

#[cfg(test)]
mod testing;

pub use committed::load_committed;
pub use error::{Error, Result};
pub use store::Store;
