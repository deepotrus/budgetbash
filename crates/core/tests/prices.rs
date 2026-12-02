mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;

use budgetbash_core::prices::{
    parse_justetf_history, parse_justetf_latest, parse_yahoo_history, parse_yahoo_latest, PriceSource,
};
use budgetbash_core::{AssetKind, Error, Result};
use chrono::NaiveDate;
use common::*;
use rust_decimal::Decimal;

/// Fake source: daily history per asset and a fixed latest quote; records calls.
struct Fake {
    kind: AssetKind,
    history: BTreeMap<String, Vec<(NaiveDate, Decimal)>>,
    latest: Option<(NaiveDate, Decimal)>,
    fail: bool,
    calls: RefCell<Vec<String>>,
}

impl PriceSource for Fake {
    fn name(&self) -> &str {
        "fake"
    }
    fn handles(&self, kind: AssetKind) -> bool {
        kind == self.kind
    }
    fn history(&self, asset: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<(NaiveDate, Decimal)>> {
        self.calls.borrow_mut().push(format!("history {asset} {from} {to}"));
        if self.fail {
            return Err(Error::Fetch("HTTP 429".to_string()));
        }
        Ok(self.history.get(asset).cloned().unwrap_or_default())
    }
    fn latest(&self, asset: &str) -> Result<Option<(NaiveDate, Decimal)>> {
        self.calls.borrow_mut().push(format!("latest {asset}"));
        if self.fail {
            return Err(Error::Fetch("HTTP 429".to_string()));
        }
        Ok(self.latest)
    }
}

fn fake(kind: AssetKind, history: &[(&str, &str, &str)], latest: Option<(&str, &str)>, fail: bool) -> Fake {
    let mut map: BTreeMap<String, Vec<(NaiveDate, Decimal)>> = BTreeMap::new();
    for (asset, date, close) in history {
        map.entry(asset.to_string()).or_default().push((d(date), dec(close)));
    }
    Fake { kind, history: map, latest: latest.map(|(dt, c)| (d(dt), dec(c))), fail, calls: RefCell::new(Vec::new()) }
}

fn stored(db: &budgetbash_core::Db, asset: &str) -> Vec<(String, String, String)> {
    let mut stmt = db.conn().prepare("SELECT date, close, source FROM prices WHERE asset = ?1 ORDER BY date").unwrap();
    stmt.query_map([asset], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
}

#[test]
fn missing_month_ends_are_filled_and_stored_prices_kept() {
    let mut db = sample();
    // remove the ETF's February close: it must be fetched again
    db.conn().execute("DELETE FROM prices WHERE asset = 'IE00BK5BQT80' AND date = '2025-02-28'", []).unwrap();
    let etf = fake(
        AssetKind::Etf,
        &[("IE00BK5BQT80", "2025-02-26", "139"), ("IE00BK5BQT80", "2025-02-27", "141.25"), ("IE00BK5BQT80", "2025-03-03", "150")],
        Some(("2025-03-14", "152.5")),
        false,
    );
    let crypto = fake(AssetKind::Crypto, &[("SOL", "2025-02-28", "999")], Some(("2025-03-14", "120")), false);
    let sources: [&dyn PriceSource; 2] = [&etf, &crypto];

    let report = db.update_prices(&sources, d("2025-03-15")).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(report.inserted.get("IE00BK5BQT80"), Some(&2), "Feb month end + latest");
    assert_eq!(report.inserted.get("SOL"), Some(&1), "latest only");

    // Feb close = last point within February, stored on the month end
    assert_eq!(
        stored(&db, "IE00BK5BQT80"),
        vec![
            ("2025-01-31".to_string(), "130".to_string(), "test".to_string()),
            ("2025-02-28".to_string(), "141.25".to_string(), "fake".to_string()),
            ("2025-03-14".to_string(), "152.5".to_string(), "fake".to_string()),
        ]
    );
    // SOL month ends were all stored: no history call, and the stored close is untouched
    assert!(crypto.calls.borrow().iter().all(|c| !c.starts_with("history")));
    assert_eq!(stored(&db, "SOL")[2], ("2025-02-28".to_string(), "150".to_string(), "test".to_string()));
    assert_eq!(report.newest.get("SOL"), Some(&d("2025-03-14")));

    // a second run inserts nothing
    let again = db.update_prices(&sources, d("2025-03-15")).unwrap();
    assert!(again.inserted.is_empty());
}

#[test]
fn insert_price_never_overwrites() {
    let mut db = sample();
    assert_eq!(db.insert_price("SOL", d("2025-01-31"), dec("1"), "other").unwrap(), 0);
    assert_eq!(stored(&db, "SOL")[1].1, "200");
}

#[test]
fn failures_and_gaps_are_reported_per_asset() {
    let mut db = sample();
    db.conn().execute("DELETE FROM prices WHERE asset = 'IE00BK5BQT80'", []).unwrap();
    let etf = fake(AssetKind::Etf, &[], None, false); // source has no data
    let crypto = fake(AssetKind::Crypto, &[], None, true); // source fails
    let sources: [&dyn PriceSource; 2] = [&etf, &crypto];
    let report = db.update_prices(&sources, d("2025-03-15")).unwrap();
    assert_eq!(report.still_missing.get("IE00BK5BQT80"), Some(&vec![d("2025-02-28")]));
    assert_eq!(report.failed.get("SOL").map(String::as_str), Some("price fetch failed: HTTP 429"));
}

#[test]
fn parse_yahoo_and_justetf_responses() {
    let yahoo: serde_json::Value = serde_json::from_str(
        r#"{"chart":{"result":[{"meta":{"regularMarketPrice":80.15,"regularMarketTime":1762300800},
            "timestamp":[1761955200,1762041600,1762128000],
            "indicators":{"quote":[{"close":[81.5,null,79.123456789]}]}}],"error":null}}"#,
    )
    .unwrap();
    let history = parse_yahoo_history(&yahoo).unwrap();
    assert_eq!(history, vec![(d("2025-11-01"), dec("81.5")), (d("2025-11-03"), dec("79.123457"))]);
    assert_eq!(parse_yahoo_latest(&yahoo).unwrap(), Some((d("2025-11-05"), dec("80.15"))));

    let not_found: serde_json::Value =
        serde_json::from_str(r#"{"chart":{"result":null,"error":{"code":"Not Found","description":"No data found, symbol may be delisted"}}}"#)
            .unwrap();
    assert!(matches!(parse_yahoo_history(&not_found), Err(Error::Fetch(m)) if m.contains("delisted")));

    let justetf: serde_json::Value = serde_json::from_str(
        r#"{"latestQuote":{"raw":165.89,"localized":"165.89"},"latestQuoteDate":"2025-11-05",
            "series":[{"date":"2025-10-30","value":{"raw":163.2}},{"date":"2025-10-31","value":{"raw":164.01}}]}"#,
    )
    .unwrap();
    assert_eq!(parse_justetf_history(&justetf).unwrap(), vec![(d("2025-10-30"), dec("163.2")), (d("2025-10-31"), dec("164.01"))]);
    assert_eq!(parse_justetf_latest(&justetf).unwrap(), Some((d("2025-11-05"), dec("165.89"))));
}

/// Live network check of both sources: `cargo test -p budgetbash-core -- --ignored live`
#[test]
#[ignore]
fn live_sources_answer() {
    use budgetbash_core::prices::{JustEtfSource, YahooSource};
    let yahoo = YahooSource::new();
    let latest = yahoo.latest("SOL").unwrap();
    assert!(latest.is_some(), "yahoo SOL-EUR latest");
    let etf = JustEtfSource::new();
    assert!(etf.latest("IE00BK5BQT80").unwrap().is_some(), "justetf latest");
}
