//! Cross-check the Rust library against the migrated real database and the SQL views built by the
//! Python migration. Runs on a temporary copy; skipped when the database does not exist.
//! Path: $BUDGETBASH_REAL_DB or ~/.local/share/budgetbash/budget.db

use std::path::PathBuf;
use std::str::FromStr;

use budgetbash_core::Db;
use chrono::NaiveDate;
use rust_decimal::Decimal;

fn real_db() -> Option<(tempfile::TempDir, Db)> {
    let path = std::env::var_os("BUDGETBASH_REAL_DB").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share/budgetbash/budget.db")
    });
    if !path.exists() {
        eprintln!("SKIPPED: {} not found", path.display());
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("budget.db");
    std::fs::copy(&path, &copy).unwrap();
    let db = Db::open(&copy).unwrap();
    Some((dir, db))
}

fn real(value: f64) -> Decimal {
    Decimal::from_str(&format!("{value:.6}")).unwrap()
}

#[test]
fn closed_years_reconcile_exactly() {
    let Some((_dir, db)) = real_db() else { return };
    let opening = db.opening_year().unwrap().unwrap();
    let closed: Vec<i32> = db.years().unwrap().into_iter().filter(|(y, c)| *c && *y > opening).map(|(y, _)| y).collect();
    assert!(!closed.is_empty());
    for year in closed {
        let gaps = db.reconcile(year).unwrap();
        assert!(gaps.is_empty(), "{year}: {gaps:?}");
        // balances on Dec 31 equal the stored checkpoint, entry by entry
        let at_end: Vec<_> = db
            .balances_at(NaiveDate::from_ymd_opt(year, 12, 31).unwrap())
            .unwrap()
            .into_iter()
            .filter(|b| !b.qty.is_zero())
            .collect();
        let checkpoint: Vec<_> = db.checkpoint(year).unwrap().into_iter().filter(|b| !b.qty.is_zero()).collect();
        assert_eq!(at_end, checkpoint, "{year}");
    }
}

#[test]
fn networth_matches_the_sql_view_row_for_row() {
    let Some((_dir, db)) = real_db() else { return };
    let mut stmt = db.conn().prepare("SELECT month_end, liquidity, investments FROM v_networth_monthly").unwrap();
    let rows: Vec<(NaiveDate, f64, f64)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
    assert!(rows.len() > 12);
    for (date, liquidity, investments) in rows {
        let p = db.networth_at(date).unwrap();
        assert!((p.liquidity - real(liquidity)).abs() < Decimal::new(5, 3), "{date} liquidity {} vs {liquidity}", p.liquidity);
        assert!((p.investments - real(investments)).abs() < Decimal::new(1, 2), "{date} investments {} vs {investments}", p.investments);
    }
}

#[test]
fn cashflow_matches_v_monthly() {
    let Some((_dir, db)) = real_db() else { return };
    let years: Vec<i32> = db.years().unwrap().into_iter().map(|(y, _)| y).collect();
    for year in years {
        let months = db.cashflow_monthly(year).unwrap();
        let mut stmt = db.conn().prepare("SELECT month, kind, total FROM v_monthly WHERE year = ?1").unwrap();
        let rows: Vec<(u32, String, f64)> =
            stmt.query_map([year], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
        for (month, kind, total) in rows {
            let m = &months[(month - 1) as usize];
            let ours = match kind.as_str() {
                "income" => m.income.to_decimal(),
                "expense" => -m.expense.to_decimal(),
                "invested" => -m.invested.to_decimal(),
                other => panic!("unexpected kind {other}"),
            };
            assert!((ours - real(total)).abs() < Decimal::new(5, 3), "{year}-{month} {kind}: {ours} vs {total}");
        }
        let expenses: i64 = db.expenses_by_category(budgetbash_core::Period::Year(year)).unwrap().iter().map(|c| c.total.minor).sum();
        assert_eq!(expenses, months.iter().map(|m| m.expense.minor).sum::<i64>(), "{year}");
    }
}

#[test]
fn closed_years_have_no_unmatched_transfers() {
    // open years may have legs waiting for the other side (e.g. imported before the other bank)
    let Some((_dir, db)) = real_db() else { return };
    for leg in db.unmatched_transfers().unwrap() {
        let year = chrono::Datelike::year(&leg.date);
        assert!(!db.is_year_closed(year).unwrap(), "unmatched transfer in closed year {year}: {leg:?}");
    }
}

#[test]
fn average_cost_equals_the_net_sql_view_while_nothing_was_sold() {
    let Some((_dir, db)) = real_db() else { return };
    let opening = db.opening_year().unwrap().unwrap();
    let this_year = chrono::Datelike::year(&chrono::Local::now().date_naive());
    if (opening..=this_year).any(|y| !db.sales(budgetbash_core::Period::Year(y)).unwrap().is_empty()) {
        eprintln!("SKIPPED: there are sells; the view uses the net method");
        return;
    }
    let mut stmt = db.conn().prepare("SELECT asset, month_end, invested_eur FROM v_cost_basis WHERE month_end <= date('now')").unwrap();
    let rows: Vec<(String, NaiveDate, f64)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect();
    assert!(!rows.is_empty());
    let mut compared = 0;
    for (asset, date, invested) in rows {
        let filter = budgetbash_core::reports::AssetFilter::Asset(asset.clone());
        let Some(point) = db.investments_monthly(&filter, date, date).unwrap().pop() else { continue };
        assert!((point.cost_basis - real(invested)).abs() < Decimal::new(1, 2), "{asset} {date}: {} vs {invested}", point.cost_basis);
        compared += 1;
    }
    assert!(compared > 12, "compared {compared}");
}
