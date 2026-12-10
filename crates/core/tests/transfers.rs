mod common;

use budgetbash_core::{Error, TxnStatus};
use common::*;

#[test]
fn candidates_are_opposite_amounts_on_other_accounts_nearest_first() {
    let mut db = base();
    let out = unmatched_transfer(&mut db, "2025-03-01", "Hype", "-100", "ToBBVA");
    unmatched_transfer(&mut db, "2025-03-03", "BBVA", "100", "FromHype"); // 2 days
    unmatched_transfer(&mut db, "2025-03-02", "Cash", "100", "FromHype"); // 1 day
    unmatched_transfer(&mut db, "2025-03-09", "BBVA", "100", "FromHype"); // 8 days: too far
    unmatched_transfer(&mut db, "2025-03-01", "BBVA", "99", "FromHype"); // wrong amount
    unmatched_transfer(&mut db, "2025-03-01", "Hype", "100", "FromBBVA"); // same account

    let leg_id = db.transaction(out).unwrap().legs[0].id;
    let candidates = db.transfer_candidates(leg_id, 3).unwrap();
    let got: Vec<(&str, i64)> = candidates.iter().map(|c| (c.leg.account.as_str(), c.days_apart)).collect();
    assert_eq!(got, vec![("Cash", 1), ("BBVA", 2)]);
    assert_eq!(db.unmatched_transfers().unwrap().len(), 6);
}

#[test]
fn link_joins_a_split_transfer() {
    let mut db = base();
    let a = unmatched_transfer(&mut db, "2025-07-20", "BBVA", "-100", "ToHype");
    let b = unmatched_transfer(&mut db, "2025-07-14", "Hype", "50", "FromBBVA");
    let c = unmatched_transfer(&mut db, "2025-07-20", "Hype", "50", "FromBBVA");
    let id = db.link_transfers(&[a, b, c], Some("split in two")).unwrap();

    let txn = db.transaction(id).unwrap();
    assert_eq!(txn.status, TxnStatus::Ok);
    assert_eq!((txn.category.as_str(), txn.subcategory.as_str()), ("Transfer", "Internal"));
    assert_eq!(txn.legs.len(), 3);
    assert_eq!(txn.legs.iter().map(|l| l.qty.minor).sum::<i64>(), 0);
    assert!(db.unmatched_transfers().unwrap().is_empty());
    for old in [a, b, c] {
        assert!(matches!(db.transaction(old), Err(Error::NotFound(_))));
    }
}

#[test]
fn link_rejects_unbalanced_or_matched_transactions() {
    let mut db = base();
    let a = unmatched_transfer(&mut db, "2025-07-20", "BBVA", "-100", "ToHype");
    let b = unmatched_transfer(&mut db, "2025-07-14", "Hype", "50", "FromBBVA");
    let c = unmatched_transfer(&mut db, "2025-07-20", "Hype", "40", "FromBBVA");
    assert!(matches!(db.link_transfers(&[a, b, c], None), Err(Error::Invalid(m)) if m.contains("sum to 0")));
    assert!(matches!(db.link_transfers(&[a], None), Err(Error::Invalid(_))));

    let expense = flow(&mut db, "2025-07-20", "Hype", "-60", "Groceries", "Food");
    assert!(matches!(db.link_transfers(&[a, expense], None), Err(Error::Invalid(m)) if m.contains("not an unmatched transfer")));
    assert_eq!(db.unmatched_transfers().unwrap().len(), 3, "nothing changed");
}

#[test]
fn complete_transfer_adds_the_other_side_and_keeps_the_imported_leg() {
    let mut db = base();
    let mut imported = leg("Hype", "EUR", "2025-11-05", "-75");
    imported.import_ref = Some("hype:abc".to_string());
    let id = db
        .add_transaction(&budgetbash_core::NewTransaction {
            category: "Transfer".to_string(),
            subcategory: "Internal".to_string(),
            kind: budgetbash_core::CategoryKind::Transfer,
            description: "Revolut**8590* Dublin".to_string(),
            status: TxnStatus::Unmatched,
            source: "import:hype".to_string(),
            legs: vec![imported],
        })
        .unwrap();
    let before = db.balance("Hype", "EUR", d("2025-12-31")).unwrap();

    db.complete_transfer(id, "BBVA").unwrap();

    let txn = db.transaction(id).unwrap();
    assert_eq!(txn.status, TxnStatus::Ok);
    assert_eq!(txn.description, "Revolut**8590* Dublin");
    let legs: Vec<_> = txn.legs.iter().map(|l| (l.account.as_str(), l.date, l.qty.minor, l.import_ref.as_deref())).collect();
    assert_eq!(legs, vec![("Hype", d("2025-11-05"), -7500, Some("hype:abc")), ("BBVA", d("2025-11-05"), 7500, None)]);
    assert!(db.unmatched_transfers().unwrap().is_empty());
    assert_eq!(db.balance("Hype", "EUR", d("2025-12-31")).unwrap(), before, "Hype unchanged");
    assert_eq!(db.balance("BBVA", "EUR", d("2025-12-31")).unwrap().minor, 7500);
}

#[test]
fn complete_transfer_refusals() {
    let mut db = base();
    let a = unmatched_transfer(&mut db, "2025-07-20", "Hype", "-100", "ToBBVA");
    assert!(matches!(db.complete_transfer(a, "Hype"), Err(Error::Invalid(m)) if m.contains("another account")));
    assert!(matches!(db.complete_transfer(a, "Nowhere"), Err(Error::NotFound(_))));
    let expense = flow(&mut db, "2025-07-20", "Hype", "-60", "Groceries", "Food");
    assert!(matches!(db.complete_transfer(expense, "BBVA"), Err(Error::Invalid(m)) if m.contains("not an unmatched transfer")));
    db.conn().execute("UPDATE years SET closed = 1 WHERE year = 2025", []).unwrap();
    assert!(matches!(db.complete_transfer(a, "BBVA"), Err(Error::YearClosed(2025))));
    assert_eq!(db.unmatched_transfers().unwrap().len(), 1, "nothing changed");
}
