//! PVSC: keep a kitchen in a Relate graph and plan meals and groceries with
//! the PCSV (Protein, Carbohydrate, Sauce, Vegetable) framework.
//!
//! The CLI in `main.rs` only parses arguments and calls this library, so the
//! same functions can sit behind another surface, such as an MCP server.

pub mod catalog;
pub mod demo;
pub mod dishes;
pub mod error;
pub mod kitchen;
pub mod learning;
pub mod meals;
pub mod pairings;
pub mod plan;
pub mod profile;
pub mod shop;
pub mod simulate;
pub mod spending;
pub mod store;
pub mod suggest;
pub mod swap;

#[cfg(test)]
mod testing;

pub use error::{Error, Result};
pub use store::Store;
