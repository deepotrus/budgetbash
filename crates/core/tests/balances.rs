mod common;

use budgetbash_core::{Amount, Error, NewTransaction};
use common::*;

fn verified_2025(hype: &str) -> Vec<budgetbash_core::VerifiedBalance> {
    vec![
        verified("Hype", "EUR", hype),
        verified("Directa", "EUR", "225"),
        verified("Directa", "IE00BK5BQT80", "2"),
        verified("Bitget", "SOL", "2"),
    ]
}

#[test]
fn balances_follow_the_legs() {
    let db = sample();
    // Hype: 1000 + 2000 - 50 - 30 - 20 + 2000 - 100 - 500 = 4300
    assert_eq!(db.balance("Hype", "EUR", d("2025-12-31")).unwrap(), Amount::new(430_000, 100));
    assert_eq!(db.balance("Hype", "EUR", d("2025-01-31")).unwrap(), Amount::new(290_000, 100));
    // the transfer arrives one day later
    assert_eq!(db.balance("Directa", "EUR", d("2025-02-04")).unwrap(), Amount::zero(100));
    assert_eq!(db.balance("Directa", "EUR", d("2025-02-05")).unwrap(), Amount::new(50_000, 100));
    assert_eq!(db.balance("Directa", "EUR", d("2025-02-28")).unwrap(), Amount::new(22_500, 100));
    assert_eq!(db.balance("Directa", "IE00BK5BQT80", d("2025-02-28")).unwrap(), Amount::new(2_000_000, 1_000_000));
    assert_eq!(db.balance("Bitget", "SOL", d("2025-02-28")).unwrap(), Amount::new(200_000_000, 100_000_000));
}

#[test]
fn close_year_with_matching_balances() {
    let mut db = sample();
    let gaps = db.close_year(2025, &verified_2025("4300"), d("2026-01-05"), false).unwrap();
    assert!(gaps.is_empty());
    assert!(db.is_year_closed(2025).unwrap());
    assert!(db.reconcile(2025).unwrap().is_empty());
    let txn = NewTransaction::flow("Other", "Other", "", leg("Hype", "EUR", "2025-12-01", "-1"));
    assert!(matches!(db.add_transaction(&txn), Err(Error::YearClosed(2025))));
}

#[test]
fn close_year_refuses_gaps_unless_adjusting() {
    let mut db = sample();
    // the real Hype balance is 10 euros lower than computed
    let err = db.close_year(2025, &verified_2025("4290"), d("2026-01-05"), false).unwrap_err();
    match err {
        Error::Unreconciled(gaps) => {
            assert_eq!(gaps.len(), 1);
            assert_eq!(gaps[0].account, "Hype");
            assert_eq!(gaps[0].diff(), Amount::new(-1000, 100));
        }
        other => panic!("expected Unreconciled, got {other:?}"),
    }
    assert!(!db.is_year_closed(2025).unwrap(), "nothing written on refusal");
    assert!(db.checkpoint(2025).unwrap().is_empty());

    let gaps = db.close_year(2025, &verified_2025("4290"), d("2026-01-05"), true).unwrap();
    assert_eq!(gaps.len(), 1);
    assert!(db.reconcile(2025).unwrap().is_empty(), "adjustment makes the year reconcile");
    let adjustments: i64 = db
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM legs l JOIN transactions t ON t.id = l.transaction_id
             JOIN categories c ON c.id = t.category_id WHERE c.kind = 'adjustment' AND l.date = '2025-12-31' AND l.qty = -1000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(adjustments, 1);
}

#[test]
fn years_close_in_order_and_reopen_in_reverse_order() {
    let mut db = sample();
    flow(&mut db, "2026-01-10", "Hype", "-10", "Groceries", "Food");
    let early = db.close_year(2026, &[], d("2027-01-05"), true).unwrap_err();
    assert!(matches!(early, Error::Invalid(m) if m.contains("close 2025 first")));

    db.close_year(2025, &verified_2025("4300"), d("2026-01-05"), false).unwrap();
    let verified_2026 = vec![
        verified("Hype", "EUR", "4290"),
        verified("Directa", "EUR", "225"),
        verified("Directa", "IE00BK5BQT80", "2"),
        verified("Bitget", "SOL", "2"),
    ];
    db.close_year(2026, &verified_2026, d("2027-01-05"), false).unwrap();

    assert!(matches!(db.reopen_year(2025), Err(Error::Invalid(m)) if m.contains("after 2025")));
    db.reopen_year(2026).unwrap();
    db.reopen_year(2025).unwrap();
    flow(&mut db, "2025-12-01", "Hype", "-1", "Other", "Other");
    assert_eq!(db.checkpoint(2025).unwrap().len(), 4, "checkpoints are kept when reopening");
    assert_eq!(db.reconcile(2025).unwrap().len(), 1, "the new leg shows up as a gap");
}

#[test]
fn opening_can_only_be_set_once() {
    let mut db = base();
    let err = db.set_opening(2023, &[verified("Hype", "EUR", "1")], d("2024-01-01")).unwrap_err();
    assert!(matches!(err, Error::Invalid(m) if m.contains("already set")));
}
