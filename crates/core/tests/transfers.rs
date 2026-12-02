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
