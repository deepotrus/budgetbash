mod common;

use budgetbash_core::importer::{hype, Action, ImportProfile, Target, UNCATEGORIZED};
use budgetbash_core::{CategoryKind, Error, TxnStatus};
use common::*;

const EXPORT: &str = "\u{feff}Data operazione,Data contabile,Iban,Tipologia,Nome,Descrizione,Importo ( € )
02/03/2025,02/03/2025,IT00X0000000000000000000000,Bonifico ordinario,ACME S.r.l.,ACCREDITO COMPETENZE MESE DI FEBBRAIO 2025,1811.00
03/03/2025,05/03/2025,IT00X0000000000000000000000,Pagamento,Lidl,LIDL 2502 TORINO,-35.33
03/03/2025,05/03/2025,IT00X0000000000000000000000,Pagamento,Bar Sport,BAR SPORT TORINO,-2.6
03/03/2025,05/03/2025,IT00X0000000000000000000000,Pagamento,Bar Sport,BAR SPORT TORINO,-2.6
04/03/2025,04/03/2025,IT00X0000000000000000000000,Bonifico ordinario,BBVA,GIROCONTO,-200
06/03/2025,08/03/2025,IT00X0000000000000000000000,Pagamento,Rimborso Shop,RIMBORSO ORDINE,12.50
07/03/2025,,IT00X0000000000000000000000,Pagamento,Lidl,LIDL 2502 TORINO,-20.00
";

const PROFILE: &str = r#"
account = "Hype"
match_window_days = 3

[[rule]]
name = "^BBVA$"
transfer = "BBVA"

[[rule]]
description = "^ACCREDITO COMPETENZE"
direction = "in"
category = "Income"
subcategory = "Salary"

[[rule]]
name = "^lidl"
category = "Groceries"
subcategory = "Food"

[[rule]]
name = "^bar "
category = "Leisure"
subcategory = "Drink"

[[rule]]
name = "lidl"
category = "Never"
subcategory = "Used"
"#;

fn profile() -> ImportProfile {
    ImportProfile::parse("hype", PROFILE).unwrap()
}

#[test]
fn parse_hype_export() {
    let rows = hype::parse(EXPORT).unwrap();
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[1].date, d("2025-03-03"));
    assert_eq!(rows[1].booked, Some(d("2025-03-05")));
    assert_eq!(rows[1].amount, dec("-35.33"));
    assert_eq!(rows[1].display_description(), "LIDL 2502 TORINO");
    assert_eq!(rows[0].display_description(), "ACME S.r.l. — ACCREDITO COMPETENZE MESE DI FEBBRAIO 2025");
    assert!(rows[6].is_pending());
    // identical rows on the same day get different keys; the IBAN is not part of anything stored
    assert_eq!(rows[2].key, "hype|2025-03-03|Pagamento|Bar Sport|BAR SPORT TORINO|-2.6|1");
    assert_eq!(rows[3].key, "hype|2025-03-03|Pagamento|Bar Sport|BAR SPORT TORINO|-2.6|2");
    assert!(rows.iter().all(|r| !r.key.contains("IT00X")));
    assert!(hype::parse("Data,Importo\n01/01/2025,1\n").is_err(), "unknown format is refused");
}

#[test]
fn profile_errors_are_reported() {
    let no_target = "account = \"Hype\"\n[[rule]]\nname = \"x\"\ncategory = \"A\"\n";
    assert!(matches!(ImportProfile::parse("hype", no_target), Err(Error::Invalid(m)) if m.contains("rule 1")));
    let no_pattern = "account = \"Hype\"\n[[rule]]\ntransfer = \"BBVA\"\n";
    assert!(matches!(ImportProfile::parse("hype", no_pattern), Err(Error::Invalid(m)) if m.contains("at least one")));
    let bad_regex = "account = \"Hype\"\n[[rule]]\nname = \"(\"\ntransfer = \"BBVA\"\n";
    assert!(ImportProfile::parse("hype", bad_regex).is_err());
    let typo = "account = \"Hype\"\n[[rule]]\nnmae = \"x\"\ntransfer = \"BBVA\"\n";
    assert!(ImportProfile::parse("hype", typo).is_err(), "unknown keys are refused");
}

#[test]
fn plan_classifies_every_row() {
    let db = base();
    let rows = hype::parse(EXPORT).unwrap();
    let plan = db.plan_import(&profile(), &rows).unwrap();
    let actions: Vec<String> = plan
        .rows
        .iter()
        .map(|p| match &p.action {
            Action::New { target: Some(Target::Category { category, subcategory }), rule } => format!("{category}/{subcategory} r{}", rule.unwrap()),
            Action::New { target: Some(Target::Transfer { account }), .. } => format!("transfer {account}"),
            Action::New { target: None, .. } => "unmapped".to_string(),
            Action::Skip { reason } => format!("skip {reason}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        actions,
        vec![
            "Income/Salary r1",
            "Groceries/Food r2", // first matching rule wins (rule 4 also matches)
            "Leisure/Drink r3",
            "Leisure/Drink r3",
            "transfer BBVA",
            "unmapped",
            "skip pending (no booking date yet)",
        ]
    );
}

#[test]
fn apply_is_idempotent_and_keeps_balances_exact() {
    let mut db = base();
    let rows = hype::parse(EXPORT).unwrap();
    let plan = db.plan_import(&profile(), &rows).unwrap();
    let result = db.apply_import(&plan).unwrap();
    assert_eq!((result.inserted, result.unmapped, result.unmatched_transfers), (6, 1, 1));
    // 1000 + 1811 - 35.33 - 2.6 - 2.6 - 200 + 12.50 (pending -20 not imported)
    assert_eq!(db.balance("Hype", "EUR", d("2025-03-31")).unwrap().to_string(), "2582.97");

    let again = db.plan_import(&profile(), &rows).unwrap();
    assert_eq!(again.count(|a| matches!(a, Action::AlreadyImported { .. })), 6);
    assert_eq!(again.count(|a| matches!(a, Action::New { .. })), 0);

    // the refund is income in Uncategorized; the transfer waits for BBVA
    let march = db.transactions(budgetbash_core::Period::Month(2025, 3), &Default::default()).unwrap();
    let refund = march.iter().find(|t| t.category == UNCATEGORIZED).unwrap();
    assert_eq!(refund.legs[0].qty.to_string(), "12.50");
    let transfer = march.iter().find(|t| t.kind == CategoryKind::Transfer).unwrap();
    assert_eq!((transfer.status, transfer.subcategory.as_str()), (TxnStatus::Unmatched, "ToBBVA"));
}

#[test]
fn pending_row_imported_once_and_recognised_after_booking() {
    let mut db = base();
    let mut p = profile();
    p.include_pending = true;
    let pending = hype::parse(EXPORT).unwrap();
    db.apply_import(&db.plan_import(&p, &pending).unwrap()).unwrap();

    // next export: the same movement now has a booking date
    let booked = EXPORT.replace("07/03/2025,,", "07/03/2025,09/03/2025,");
    let rows = hype::parse(&booked).unwrap();
    let plan = db.plan_import(&p, &rows).unwrap();
    assert_eq!(plan.count(|a| matches!(a, Action::AlreadyImported { .. })), 7);
}

#[test]
fn hand_entered_rows_are_matched_not_duplicated() {
    let mut db = base();
    // entered by hand one day earlier than the bank's date, and one far away
    let salary = flow(&mut db, "2025-03-01", "Hype", "1811", "Income", "Salary");
    flow(&mut db, "2025-02-20", "Hype", "-35.33", "Groceries", "Food");
    let rows = hype::parse(EXPORT).unwrap();
    let plan = db.plan_import(&profile(), &rows).unwrap();
    match &plan.rows[0].action {
        Action::MatchesExisting { transaction_id, date, .. } => assert_eq!((*transaction_id, *date), (salary, d("2025-03-01"))),
        other => panic!("salary should match the hand-entered row, got {other:?}"),
    }
    assert!(matches!(plan.rows[1].action, Action::New { .. }), "11 days apart: outside the window");

    let result = db.apply_import(&plan).unwrap();
    assert_eq!((result.inserted, result.adopted), (5, 1));
    let key = &rows[0].key;
    assert_eq!(db.leg_by_import_ref(key).unwrap().map(|(t, _)| t), Some(salary), "the hand-entered leg got the key");
    assert_eq!(db.balance("Hype", "EUR", d("2025-03-31")).unwrap().to_string(), "2547.64", "salary counted once");
}

#[test]
fn transfer_is_linked_when_the_other_side_exists() {
    let mut db = base();
    unmatched_transfer(&mut db, "2025-03-05", "BBVA", "200", "FromHype");
    let rows = hype::parse(EXPORT).unwrap();
    let result = db.apply_import(&db.plan_import(&profile(), &rows).unwrap()).unwrap();
    assert_eq!((result.linked, result.unmatched_transfers), (1, 0));
    assert!(db.unmatched_transfers().unwrap().is_empty());
    let (txn_id, _) = db.leg_by_import_ref(&rows[4].key).unwrap().unwrap();
    let txn = db.transaction(txn_id).unwrap();
    assert_eq!((txn.status, txn.legs.len()), (TxnStatus::Ok, 2));
}

#[test]
fn closed_years_and_unknown_accounts_are_refused() {
    let mut db = base();
    let old = EXPORT.replace("/2025", "/2024");
    let rows = hype::parse(&old).unwrap();
    let plan = db.plan_import(&profile(), &rows).unwrap();
    assert!(plan.rows.iter().all(|p| matches!(&p.action, Action::Skip { reason } if reason.contains("closed") || reason.contains("pending"))));
    assert_eq!(db.apply_import(&plan).unwrap().inserted, 0);

    let unknown = ImportProfile::parse("hype", "account = \"Hype\"\n[[rule]]\nname = \"x\"\ntransfer = \"Nowhere\"\n").unwrap();
    assert!(matches!(db.plan_import(&unknown, &rows), Err(Error::NotFound(_))));
}
