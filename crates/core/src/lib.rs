//! BudgetBash core library.
//!
//! The data lives in one SQLite file whose schema is `schema/schema.sql` (shared with the Python
//! migration). A transaction has one or more legs; each leg moves `qty` of an asset on an account.
//! Quantities are integers in the asset's minor units (`assets.unit`), so sums are exact.
//! Years with a verified closing checkpoint are closed and read-only.

pub mod balances;
pub mod db;
pub mod export;
pub mod importer;
pub mod ledger;
pub mod model;
pub mod prices;
pub mod reports;
pub mod transfers;
mod util;

pub use balances::{Balance, Gap, VerifiedBalance};
pub use db::Db;
pub use ledger::NewTransaction;
pub use model::*;
pub use reports::Period;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("year {0} is closed")]
    YearClosed(i32),
    #[error("duplicate import reference {0}")]
    Duplicate(String),
    #[error("unsupported schema version {0:?} (this build supports {supported})", supported = db::SCHEMA_VERSION)]
    SchemaVersion(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("{} balance(s) do not match the verified checkpoint", .0.len())]
    Unreconciled(Vec<Gap>),
    #[error("price fetch failed: {0}")]
    Fetch(String),
}

pub type Result<T> = std::result::Result<T, Error>;
