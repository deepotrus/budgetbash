mod common;

use budgetbash_core::{Amount, CategoryKind, Db, Error, NewTransaction, TxnStatus};
use common::*;

#[test]
fn create_open_and_refuse_unknown_schema_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("budget.db");
    drop(Db::create(&path).unwrap());
    assert!(matches!(Db::create(&path), Err(Error::Invalid(_))), "create must not overwrite");
    drop(Db::open(&path).unwrap());

    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("UPDATE meta SET value = '99' WHERE key = 'schema_version'", []).unwrap();
    drop(conn);
    assert!(matches!(Db::open(&path), Err(Error::SchemaVersion(v)) if v == "99"));
    assert!(matches!(Db::open(dir.path().join("missing.db")), Err(Error::NotFound(_))));
}

#[test]
fn version_1_database_is_backed_up_and_upgraded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("budget.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(include_str!("fixtures/schema_v1.sql")).unwrap();
    conn.execute_batch(
        "INSERT INTO meta(key, value) VALUES ('schema_version', '1');
         INSERT INTO accounts(name, kind) VALUES ('Hype', 'bank');
         INSERT INTO assets(code, kind, decimals, unit) VALUES ('EUR', 'currency', 2, 100);
         INSERT INTO categories(category, subcategory, kind) VALUES ('Other', 'Other', 'flow');
         INSERT INTO transactions(category_id, status, source, import_ref) VALUES (1, 'ok', 'import:hype', 'hype|old-key');
         INSERT INTO legs(transaction_id, account_id, asset, date, qty) VALUES (1, 1, 'EUR', '2026-01-02', -100);",
    )
    .unwrap();
    drop(conn);

    let db = Db::open(&path).unwrap();
    assert_eq!(db.schema_version().unwrap().as_deref(), Some("2"));
    assert_eq!(db.leg_by_import_ref("hype|old-key").unwrap(), Some((1, 1)), "key moved to the leg");
    let backups: Vec<_> = std::fs::read_dir(dir.path().join("backups")).unwrap().collect();
    assert_eq!(backups.len(), 1, "backup made before upgrading");
    drop(db);
    Db::open(&path).unwrap(); // opening again: no second upgrade
    assert_eq!(std::fs::read_dir(dir.path().join("backups")).unwrap().count(), 1);
}

#[test]
fn backup_writes_a_readable_copy() {
    let db = sample();
    let dir = tempfile::tempdir().unwrap();
    let copy = db.backup(dir.path()).unwrap();
    let second = db.backup(dir.path()).unwrap();
    assert_ne!(copy, second, "two backups in the same second get different names");
    let restored = Db::open(&copy).unwrap();
    assert_eq!(restored.balance("Hype", "EUR", d("2025-12-31")).unwrap(), Amount::new(430_000, 100));
}

#[test]
fn expense_is_stored_with_exact_minor_units() {
    let mut db = base();
    let id = flow(&mut db, "2025-03-01", "Hype", "-12.34", "Groceries", "Food");
    let txn = db.transaction(id).unwrap();
    assert_eq!(txn.kind, CategoryKind::Flow);
    assert_eq!(txn.legs[0].qty, Amount::new(-1234, 100));
    assert_eq!(txn.legs[0].qty.to_string(), "-12.34");
}

#[test]
fn unbalanced_or_single_account_transfer_is_rejected() {
    let mut db = base();
    let unbalanced = NewTransaction::transfer(
        "",
        vec![leg("Hype", "EUR", "2025-02-04", "-500"), leg("BBVA", "EUR", "2025-02-05", "499.99")],
    );
    assert!(matches!(db.add_transaction(&unbalanced), Err(Error::Invalid(m)) if m.contains("sum to 0")));
    let same_account = NewTransaction::transfer(
        "",
        vec![leg("Hype", "EUR", "2025-02-04", "-500"), leg("Hype", "EUR", "2025-02-05", "500")],
    );
    assert!(matches!(db.add_transaction(&same_account), Err(Error::Invalid(m)) if m.contains("two different accounts")));
}

#[test]
fn closed_year_is_refused() {
    let mut db = base();
    let txn = NewTransaction::flow("Other", "Other", "", leg("Hype", "EUR", "2024-06-01", "-1"));
    assert!(matches!(db.add_transaction(&txn), Err(Error::YearClosed(2024))));
}

#[test]
fn duplicate_import_ref_is_refused() {
    let mut db = base();
    let mut imported = leg("Hype", "EUR", "2025-06-01", "-1");
    imported.import_ref = Some("hype:abc123".to_string());
    let mut txn = NewTransaction::flow("Other", "Other", "", imported);
    txn.source = "import:hype".to_string();
    let id = db.add_transaction(&txn).unwrap();
    assert!(matches!(db.add_transaction(&txn), Err(Error::Duplicate(r)) if r == "hype:abc123"));
    let leg_id = db.transaction(id).unwrap().legs[0].id;
    assert_eq!(db.leg_by_import_ref("hype:abc123").unwrap(), Some((id, leg_id)));

    // the key stays on the leg when transfers are linked (it moves with the leg)
    let mut out = leg("Hype", "EUR", "2025-06-02", "-5");
    out.import_ref = Some("hype:def456".to_string());
    let a = db.add_transaction(&NewTransaction { status: budgetbash_core::TxnStatus::Unmatched, ..NewTransaction::transfer("", vec![out]) }).unwrap();
    let b = db.add_transaction(&NewTransaction { status: budgetbash_core::TxnStatus::Unmatched, ..NewTransaction::transfer("", vec![leg("BBVA", "EUR", "2025-06-02", "5")]) }).unwrap();
    let linked = db.link_transfers(&[a, b], None).unwrap();
    assert_eq!(db.leg_by_import_ref("hype:def456").unwrap().map(|(t, _)| t), Some(linked));
}

#[test]
fn too_many_decimals_unknown_account_and_empty_are_refused() {
    let mut db = base();
    let txn = NewTransaction::flow("Other", "Other", "", leg("Cash", "EUR", "2025-09-04", "-0.599"));
    assert!(matches!(db.add_transaction(&txn), Err(Error::Invalid(m)) if m.contains("decimals")));
    let txn = NewTransaction::flow("Other", "Other", "", leg("Nowhere", "EUR", "2025-09-04", "-1"));
    assert!(matches!(db.add_transaction(&txn), Err(Error::NotFound(_))));
    let mut txn = NewTransaction::flow("Other", "Other", "", leg("Hype", "EUR", "2025-09-04", "-1"));
    txn.legs.clear();
    assert!(matches!(db.add_transaction(&txn), Err(Error::Invalid(_))));
}

#[test]
fn category_keeps_its_kind_and_can_be_changed() {
    let mut db = base();
    let id = flow(&mut db, "2025-03-01", "Hype", "-10", "Groceries", "Food");
    let wrong_kind = NewTransaction {
        category: "Groceries".to_string(),
        subcategory: "Food".to_string(),
        kind: CategoryKind::Transfer,
        description: String::new(),
        status: TxnStatus::Unmatched,
        source: "test".to_string(),
        legs: vec![leg("Hype", "EUR", "2025-03-02", "-1")],
    };
    assert!(matches!(db.add_transaction(&wrong_kind), Err(Error::Invalid(m)) if m.contains("kind")));
    db.update_category(id, "Leisure", "Food").unwrap();
    let txn = db.transaction(id).unwrap();
    assert_eq!((txn.category.as_str(), txn.subcategory.as_str()), ("Leisure", "Food"));
}

#[test]
fn delete_works_in_open_years_only() {
    let mut db = sample();
    let id = flow(&mut db, "2025-03-01", "Hype", "-10", "Groceries", "Food");
    db.delete_transaction(id).unwrap();
    assert!(matches!(db.transaction(id), Err(Error::NotFound(_))));

    db.close_year(
        2025,
        &[
            verified("Hype", "EUR", "4300"),
            verified("Directa", "EUR", "225"),
            verified("Directa", "IE00BK5BQT80", "2"),
            verified("Bitget", "SOL", "2"),
        ],
        d("2026-01-05"),
        false,
    )
    .unwrap();
    let first = db.transactions(budgetbash_core::Period::Year(2025), &Default::default()).unwrap();
    let id = first.last().unwrap().id;
    assert!(matches!(db.delete_transaction(id), Err(Error::YearClosed(2025))));
    assert!(matches!(db.update_category(id, "Other", "Other"), Err(Error::YearClosed(2025))));
}
