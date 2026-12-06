//! PVSC: keep a kitchen in a Relate graph and plan meals and groceries with
//! the PCSV (Protein, Carbohydrate, Sauce, Vegetable) framework.
//!
//! The CLI in `main.rs` only parses arguments and calls this library, so the
//! same functions can sit behind another surface, such as an MCP server.

pub mod error;
pub mod store;

pub use error::{Error, Result};
pub use store::Store;
