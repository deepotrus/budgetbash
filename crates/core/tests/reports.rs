mod common;

use budgetbash_core::reports::{AssetFilter, TxnFilter};
use budgetbash_core::{Amount, AssetKind, CategoryKind, Period};
use rust_decimal::Decimal;
use common::*;

fn eur(cents: i64) -> Amount {
    Amount::new(cents, 100)
}

#[test]
fn cashflow_per_month() {
    let db = sample();
    let months = db.cashflow_monthly(2025).unwrap();
    assert_eq!(months.len(), 12);
    assert_eq!((months[0].income, months[0].expense, months[0].invested), (eur(200_000), eur(10_000), eur(0)));
    assert_eq!((months[1].income, months[1].expense, months[1].invested), (eur(200_000), eur(10_000), eur(27_500)));
    assert_eq!(months[0].saving_rate(), Some(dec("0.95")));
    assert_eq!(months[2].saving_rate(), None, "no income in March");
}

#[test]
fn expenses_by_category_and_subcategory() {
    let db = sample();
    let cats = db.expenses_by_category(Period::Year(2025)).unwrap();
    let got: Vec<(&str, i64)> = cats.iter().map(|c| (c.name.as_str(), c.total.minor)).collect();
    assert_eq!(got, vec![("Bills", 10_000), ("Groceries", 8_000), ("Leisure", 2_000)]);

    let subs = db.expenses_by_subcategory(Period::Year(2025), "Groceries").unwrap();
    let got: Vec<(&str, i64)> = subs.iter().map(|c| (c.name.as_str(), c.total.minor)).collect();
    assert_eq!(got, vec![("Food", 5_000), ("Diet", 3_000)]);

    let feb = db.expenses_by_category(Period::Month(2025, 2)).unwrap();
    assert_eq!(feb.len(), 1, "transfers and trades are not expenses");
}

#[test]
fn daily_spend_has_every_day() {
    let db = sample();
    let days = db.daily_spend(2025, 1).unwrap();
    assert_eq!(days.len(), 31);
    let spent: Vec<(u32, i64)> = days
        .iter()
        .filter(|(_, a)| !a.is_zero())
        .map(|(date, a)| (chrono::Datelike::day(date), a.minor))
        .collect();
    assert_eq!(spent, vec![(10, 5_000), (12, 3_000), (15, 2_000)]);
}

#[test]
fn category_vs_average_of_previous_12_months() {
    let mut db = sample();
    flow(&mut db, "2026-01-10", "Hype", "-60", "Groceries", "Food");
    let rows = db.category_vs_average(2026, 1).unwrap();
    let got: Vec<(&str, i64, i64)> = rows.iter().map(|r| (r.category.as_str(), r.this_month.minor, r.average.minor)).collect();
    // 2025 totals / 12: Bills 100 -> 8.33, Groceries 80 -> 6.67, Leisure 20 -> 1.67
    assert_eq!(got, vec![("Groceries", 6_000, 667), ("Bills", 0, 833), ("Leisure", 0, 167)]);
    assert_eq!(rows[1].change(), Some(dec("-1")));
}

#[test]
fn networth_at_month_ends() {
    let db = sample();
    let points = db.networth_monthly(d("2025-01-01"), d("2025-02-28")).unwrap();
    assert_eq!(points.len(), 2);
    // Jan: Hype 2900; SOL 2 x 200
    assert_eq!((points[0].liquidity, points[0].investments), (dec("2900"), dec("400")));
    // Feb: Hype 4300 + Directa 225; SOL 2 x 150 + ETF 2 x 140
    assert_eq!((points[1].liquidity, points[1].investments), (dec("4525"), dec("580")));
    assert_eq!(points[1].total(), dec("5105"));
    // a month end after `to` is not part of the series
    assert_eq!(db.networth_monthly(d("2025-01-01"), d("2025-02-27")).unwrap().len(), 1);
    // nothing before the opening balance (2024-12-31)
    let from_2024 = db.networth_monthly(d("2024-01-01"), d("2025-01-31")).unwrap();
    assert_eq!(from_2024.iter().map(|p| p.date).collect::<Vec<_>>(), vec![d("2024-12-31"), d("2025-01-31")]);
    // the opening year end uses the 2024-12-31 SOL price
    let opening = db.networth_at(d("2024-12-31")).unwrap();
    assert_eq!((opening.liquidity, opening.investments), (dec("1000"), dec("360")));
}

#[test]
fn missing_price_is_reported_not_guessed() {
    let mut db = sample();
    db.add_asset("ETH", AssetKind::Crypto, 8, "Ethereum").unwrap();
    db.add_transaction(&budgetbash_core::NewTransaction {
        category: "Trade".to_string(),
        subcategory: "Buy".to_string(),
        kind: CategoryKind::Trade,
        description: String::new(),
        status: budgetbash_core::TxnStatus::Ok,
        source: "test".to_string(),
        legs: vec![leg("Bitget", "ETH", "2025-02-20", "0.5")],
    })
    .unwrap();
    let p = db.networth_at(d("2025-02-28")).unwrap();
    assert_eq!(p.missing_prices, vec!["ETH".to_string()]);
    assert_eq!(p.investments, dec("580"));
}

#[test]
fn holdings_with_cost_basis_and_return() {
    let db = sample();
    let all = db.holdings(d("2025-02-28"), &AssetFilter::All).unwrap();
    let got: Vec<(&str, String, Option<String>)> =
        all.iter().map(|h| (h.asset.as_str(), h.cost_basis.to_string(), h.value.map(|v| v.normalize().to_string()))).collect();
    assert_eq!(
        got,
        vec![("SOL", "0".to_string(), Some("300".to_string())), ("IE00BK5BQT80", "275".to_string(), Some("280".to_string()))]
    );
    let etf = &all[1];
    assert_eq!(etf.gain(), Some(dec("5")));
    assert_eq!(etf.return_pct().map(|r| r.round_dp(4)), Some(dec("0.0182")));
    assert_eq!(all[0].return_pct(), None, "no cost basis for the opening holding");

    let etfs = db.holdings(d("2025-02-28"), &AssetFilter::Kind(AssetKind::Etf)).unwrap();
    assert_eq!(etfs.len(), 1);
}

#[test]
fn investments_series_for_a_filter() {
    let db = sample();
    let series = db.investments_monthly(&AssetFilter::Asset("IE00BK5BQT80".to_string()), d("2025-01-01"), d("2025-02-28")).unwrap();
    let got: Vec<(String, String)> =
        series.iter().map(|p| (p.value.normalize().to_string(), p.cost_basis.to_string())).collect();
    assert_eq!(got, vec![("0".to_string(), "0".to_string()), ("280".to_string(), "275".to_string())]);
}

#[test]
fn transactions_list_transfers_once() {
    let db = sample();
    let feb = db.transactions(Period::Month(2025, 2), &TxnFilter::default()).unwrap();
    assert_eq!(feb.len(), 4);
    let transfer = feb.iter().find(|t| t.kind == CategoryKind::Transfer).unwrap();
    assert_eq!(transfer.legs.len(), 2);

    let directa = db
        .transactions(Period::Month(2025, 2), &TxnFilter { account: Some("Directa".to_string()), ..Default::default() })
        .unwrap();
    assert_eq!(directa.len(), 2, "transfer and trade");

    let day = db
        .transactions(Period::Month(2025, 2), &TxnFilter { day: Some(d("2025-02-05")), ..Default::default() })
        .unwrap();
    assert_eq!(day.len(), 1);

    let groceries = db
        .transactions(Period::Year(2025), &TxnFilter { category: Some("Groceries".to_string()), ..Default::default() })
        .unwrap();
    assert_eq!(groceries.len(), 2);
    assert!(groceries[0].date() > groceries[1].date(), "newest first");
}

#[test]
fn export_writes_legs_and_checkpoint() {
    let mut db = sample();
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
    let dir = tempfile::tempdir().unwrap();
    let files = db.export_year(2025, dir.path()).unwrap();
    assert_eq!(files.len(), 2);
    let legs = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(legs.lines().count(), 1 + 10, "header + 10 legs");
    assert!(legs.contains(",Directa,IE00BK5BQT80,2.000000,Trade,Buy,trade,ok,Vanguard FTSE All-World,"));
    let checkpoint = std::fs::read_to_string(&files[1]).unwrap();
    assert!(checkpoint.contains("2025,Hype,EUR,4300.00"));
}

fn trade(db: &mut budgetbash_core::Db, date: &str, qty: &str, eur: &str) -> Result<i64, budgetbash_core::Error> {
    let sub = if qty.starts_with('-') { "Sell" } else { "Buy" };
    db.add_transaction(&budgetbash_core::NewTransaction {
        category: "Trade".to_string(),
        subcategory: sub.to_string(),
        kind: CategoryKind::Trade,
        description: String::new(),
        status: budgetbash_core::TxnStatus::Ok,
        source: "test".to_string(),
        legs: vec![leg("Directa", "EUR", date, eur), leg("Directa", "IE00BK5BQT80", date, qty)],
    })
}

#[test]
fn sells_use_average_cost_and_record_realized_gains() {
    let mut db = base();
    flow(&mut db, "2025-03-01", "Directa", "2000", "Income", "Other");
    for (date, close) in [("2025-03-31", "160"), ("2025-04-30", "170"), ("2025-05-31", "180")] {
        db.insert_price("IE00BK5BQT80", d(date), dec(close), "test").unwrap();
    }
    trade(&mut db, "2025-03-03", "2", "-300").unwrap();
    trade(&mut db, "2025-03-10", "2", "-340").unwrap();
    let etf = |db: &budgetbash_core::Db, date: &str| {
        db.holdings(d(date), &AssetFilter::Asset("IE00BK5BQT80".to_string())).unwrap().into_iter().next()
    };
    let h = etf(&db, "2025-03-31").unwrap();
    assert_eq!((h.qty.to_string(), h.cost_basis, h.realized), ("4.000000".to_string(), dec("640"), dec("0")));

    // sell 1 for 200: average cost 160 leaves 480 for 3 units, realized +40
    let sell = trade(&mut db, "2025-04-02", "-1", "200").unwrap();
    let h = etf(&db, "2025-04-30").unwrap();
    assert_eq!((h.qty.to_string(), h.cost_basis, h.realized), ("3.000000".to_string(), dec("480"), dec("40")));
    assert_eq!(h.gain(), Some(dec("30")), "3 x 170 - 480: unrealized only");

    // cannot sell more than held, also when editing the sell
    assert!(matches!(trade(&mut db, "2025-04-03", "-4", "800"), Err(budgetbash_core::Error::Invalid(m)) if m.contains("cannot sell")));
    let too_much = budgetbash_core::NewTransaction {
        category: "Trade".to_string(),
        subcategory: "Sell".to_string(),
        kind: CategoryKind::Trade,
        description: String::new(),
        status: budgetbash_core::TxnStatus::Ok,
        source: "test".to_string(),
        legs: vec![leg("Directa", "EUR", "2025-04-02", "900"), leg("Directa", "IE00BK5BQT80", "2025-04-02", "-5")],
    };
    assert!(matches!(db.update_transaction(sell, &too_much), Err(budgetbash_core::Error::Invalid(_))));
    // editing the sell to all 4 units is allowed (its own 1 unit is not double counted)
    let all_four = budgetbash_core::NewTransaction {
        legs: vec![leg("Directa", "EUR", "2025-04-02", "700"), leg("Directa", "IE00BK5BQT80", "2025-04-02", "-4")],
        ..too_much.clone()
    };
    db.update_transaction(sell, &all_four).unwrap();
    assert!(etf(&db, "2025-04-30").is_none(), "sold out");
    db.update_transaction(sell, &budgetbash_core::NewTransaction {
        legs: vec![leg("Directa", "EUR", "2025-04-02", "200"), leg("Directa", "IE00BK5BQT80", "2025-04-02", "-1")],
        ..too_much
    })
    .unwrap();

    // sell the rest for 540 (cost 480): realized 40 + 60
    trade(&mut db, "2025-05-05", "-3", "540").unwrap();
    assert!(etf(&db, "2025-05-31").is_none());
    let sales = db.sales(Period::Year(2025)).unwrap();
    let got: Vec<(String, String, Decimal, Decimal, Decimal)> =
        sales.iter().map(|s| (s.date.to_string(), s.qty.to_string(), s.proceeds, s.cost, s.gain)).collect();
    assert_eq!(
        got,
        vec![
            ("2025-04-02".to_string(), "-1.000000".to_string(), dec("200"), dec("160"), dec("40")),
            ("2025-05-05".to_string(), "-3.000000".to_string(), dec("540"), dec("480"), dec("60")),
        ]
    );
    assert_eq!(db.sales(Period::Month(2025, 4)).unwrap().len(), 1);

    // the chart's paid line drops by the cost of the units sold
    let series = db.investments_monthly(&AssetFilter::All, d("2025-03-01"), d("2025-05-31")).unwrap();
    let paid: Vec<Decimal> = series.iter().map(|p| p.cost_basis).collect();
    assert_eq!(paid, vec![dec("640"), dec("480"), dec("0")]);
    // cashflow: invested is net (a sell is negative)
    let months = db.cashflow_monthly(2025).unwrap();
    assert_eq!((months[2].invested.minor, months[3].invested.minor, months[4].invested.minor), (64000, -20000, -54000));
}
