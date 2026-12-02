//! Shared made-up data set (hand-computed expectations are in the tests).
//!
//! Opening (end of 2024): Hype 1000.00 EUR, Bitget 2 SOL.
//! 2025-01-05 Hype +2000 Income/Salary         2025-02-01 Hype +2000 Income/Salary
//! 2025-01-10 Hype  -50 Groceries/Food         2025-02-03 Hype  -100 Bills/Rent
//! 2025-01-12 Hype  -30 Groceries/Diet         2025-02-04 Hype -500 -> 2025-02-05 Directa +500 (transfer)
//! 2025-01-15 Hype  -20 Leisure/Coffee         2025-02-10 Directa -275 EUR +2 IE00BK5BQT80 (trade)
//! Prices: SOL 2024-12-31 180, 2025-01-31 200, 2025-02-28 150; IE00BK5BQT80 2025-01-31 130, 2025-02-28 140.
#![allow(dead_code)]

use std::str::FromStr;

use budgetbash_core::{AccountKind, AssetKind, CategoryKind, Db, NewLeg, NewTransaction, TxnStatus, VerifiedBalance};
use chrono::NaiveDate;
use rust_decimal::Decimal;

pub fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

pub fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

pub fn leg(account: &str, asset: &str, date: &str, qty: &str) -> NewLeg {
    NewLeg::new(account, asset, d(date), dec(qty))
}

pub fn verified(account: &str, asset: &str, qty: &str) -> VerifiedBalance {
    VerifiedBalance { account: account.to_string(), asset: asset.to_string(), qty: dec(qty) }
}

pub fn flow(db: &mut Db, date: &str, account: &str, qty: &str, category: &str, subcategory: &str) -> i64 {
    db.add_transaction(&NewTransaction::flow(category, subcategory, "", leg(account, "EUR", date, qty))).unwrap()
}

pub fn unmatched_transfer(db: &mut Db, date: &str, account: &str, qty: &str, label: &str) -> i64 {
    db.add_transaction(&NewTransaction {
        category: "Transfer".to_string(),
        subcategory: label.to_string(),
        kind: CategoryKind::Transfer,
        description: String::new(),
        status: TxnStatus::Unmatched,
        source: "test".to_string(),
        legs: vec![leg(account, "EUR", date, qty)],
    })
    .unwrap()
}

/// Empty database with accounts, assets and the opening balance.
pub fn base() -> Db {
    let mut db = Db::create_in_memory().unwrap();
    db.add_account("Hype", AccountKind::Bank, Some("hype")).unwrap();
    db.add_account("BBVA", AccountKind::Bank, None).unwrap();
    db.add_account("Cash", AccountKind::Cash, None).unwrap();
    db.add_account("Directa", AccountKind::Broker, None).unwrap();
    db.add_account("Bitget", AccountKind::Broker, None).unwrap();
    db.add_asset("EUR", AssetKind::Currency, 2, "Euro").unwrap();
    db.add_asset("SOL", AssetKind::Crypto, 8, "Solana").unwrap();
    db.add_asset("IE00BK5BQT80", AssetKind::Etf, 6, "Vanguard FTSE All-World").unwrap();
    db.set_opening(2024, &[verified("Hype", "EUR", "1000.00"), verified("Bitget", "SOL", "2")], d("2025-01-02"))
        .unwrap();
    db
}

/// `base()` plus the 2025 transactions and prices listed above.
pub fn sample() -> Db {
    let mut db = base();
    flow(&mut db, "2025-01-05", "Hype", "2000", "Income", "Salary");
    flow(&mut db, "2025-01-10", "Hype", "-50", "Groceries", "Food");
    flow(&mut db, "2025-01-12", "Hype", "-30", "Groceries", "Diet");
    flow(&mut db, "2025-01-15", "Hype", "-20", "Leisure", "Coffee");
    flow(&mut db, "2025-02-01", "Hype", "2000", "Income", "Salary");
    flow(&mut db, "2025-02-03", "Hype", "-100", "Bills", "Rent");
    db.add_transaction(&NewTransaction::transfer(
        "to broker",
        vec![leg("Hype", "EUR", "2025-02-04", "-500"), leg("Directa", "EUR", "2025-02-05", "500")],
    ))
    .unwrap();
    db.add_transaction(&NewTransaction {
        category: "Trade".to_string(),
        subcategory: "Buy".to_string(),
        kind: CategoryKind::Trade,
        description: "Vanguard FTSE All-World".to_string(),
        status: TxnStatus::Ok,
        source: "test".to_string(),
        legs: vec![leg("Directa", "EUR", "2025-02-10", "-275"), leg("Directa", "IE00BK5BQT80", "2025-02-10", "2")],
    })
    .unwrap();
    for (asset, date, close) in [
        ("SOL", "2024-12-31", "180"),
        ("SOL", "2025-01-31", "200"),
        ("SOL", "2025-02-28", "150"),
        ("IE00BK5BQT80", "2025-01-31", "130"),
        ("IE00BK5BQT80", "2025-02-28", "140"),
    ] {
        db.insert_price(asset, d(date), dec(close), "test").unwrap();
    }
    db
}
