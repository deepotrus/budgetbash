//! BudgetBash terminal interface: four tabs (Year, Month, Transactions, Accounts) on top of
//! `budgetbash_core`. `main.rs` only sets up the terminal; everything else is here so it can be
//! tested with ratatui's `TestBackend`.

pub mod app;
pub mod fmt;
pub mod form;
pub mod import;
pub mod ui;

pub use app::App;
