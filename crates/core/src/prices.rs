//! Market prices (EUR). Prices are kept forever: month-end closes for the history charts plus one
//! "latest" quote per day. Stored prices are never overwritten.
//!
//! Sources use the same public endpoints as the old Python backend (lib/fin_fetch.py):
//! Yahoo Finance chart API for crypto (`SYMBOL-EUR`) and the justETF performance chart for ETFs.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate};
use rusqlite::params;
use rust_decimal::Decimal;
use serde_json::Value;

use crate::model::AssetKind;
use crate::reports::parse_decimal;
use crate::util::{month_end, month_ends, month_start};
use crate::{Db, Error, Result};

const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub trait PriceSource {
    fn name(&self) -> &str;
    fn handles(&self, kind: AssetKind) -> bool;
    /// Closes (daily or finer) between `from` and `to`, sorted by date.
    fn history(&self, asset: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<(NaiveDate, Decimal)>>;
    /// The most recent quote.
    fn latest(&self, asset: &str) -> Result<Option<(NaiveDate, Decimal)>>;
}

/// Result of `update_prices`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PriceUpdate {
    /// Rows inserted per asset.
    pub inserted: BTreeMap<String, usize>,
    /// Month ends still without a price after the update (source had no data).
    pub still_missing: BTreeMap<String, Vec<NaiveDate>>,
    pub failed: BTreeMap<String, String>,
    /// Newest stored price per asset after the update.
    pub newest: BTreeMap<String, NaiveDate>,
}

impl Db {
    /// Fetch missing month-end prices and today's quote for every asset that is (or was) held.
    /// `today` decides which months are complete. Never overwrites a stored price.
    pub fn update_prices(&mut self, sources: &[&dyn PriceSource], today: NaiveDate) -> Result<PriceUpdate> {
        let mut report = PriceUpdate::default();
        let Some(opening) = self.opening_year()? else {
            return Ok(report);
        };
        let first_month_end = month_end(opening, 12);
        // last day of the previous month: the newest month with a final close
        let last_complete = month_start(today.year(), today.month()).pred_opt().expect("valid date");

        for asset in self.assets()? {
            if asset.kind == AssetKind::Currency {
                continue;
            }
            let holdings = self.holdings_at_dates(&asset.code, &month_ends(first_month_end, today))?;
            let held_now = self.holding_at(&asset.code, today)? != 0;
            let needed: Vec<NaiveDate> = holdings
                .iter()
                .filter(|(date, qty)| *qty != 0 && *date <= last_complete)
                .map(|(date, _)| *date)
                .collect();
            if needed.is_empty() && !held_now {
                continue;
            }
            let Some(source) = sources.iter().find(|s| s.handles(asset.kind)) else {
                report.failed.insert(asset.code.clone(), format!("no price source for {}", asset.kind));
                continue;
            };
            let stored = self.price_dates(&asset.code)?;
            let missing: Vec<NaiveDate> = needed.into_iter().filter(|d| !stored.contains(d)).collect();

            let mut inserted = 0;
            let result: Result<()> = (|| {
                if let (Some(first), Some(last)) = (missing.first(), missing.last()) {
                    let points = source.history(&asset.code, month_start_of(*first), *last)?;
                    let mut still = Vec::new();
                    for month_end_date in &missing {
                        let start = month_start_of(*month_end_date);
                        match points.iter().rev().find(|(d, _)| *d >= start && *d <= *month_end_date) {
                            Some((_, close)) => inserted += self.insert_price(&asset.code, *month_end_date, *close, source.name())?,
                            None => still.push(*month_end_date),
                        }
                    }
                    if !still.is_empty() {
                        report.still_missing.insert(asset.code.clone(), still);
                    }
                }
                if held_now {
                    if let Some((date, close)) = source.latest(&asset.code)? {
                        inserted += self.insert_price(&asset.code, date, close, source.name())?;
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                report.failed.insert(asset.code.clone(), e.to_string());
            }
            if inserted > 0 {
                report.inserted.insert(asset.code.clone(), inserted);
            }
            if let Some(newest) = self.price_dates(&asset.code)?.into_iter().next_back() {
                report.newest.insert(asset.code.clone(), newest);
            }
        }
        Ok(report)
    }

    /// Insert one price unless a price for that asset and date exists. Returns rows inserted (0/1).
    pub fn insert_price(&mut self, asset: &str, date: NaiveDate, close: Decimal, source: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "INSERT OR IGNORE INTO prices(asset, date, close, source) VALUES (?1, ?2, ?3, ?4)",
            params![asset, date, close.normalize().to_string(), source],
        )?)
    }

    fn price_dates(&self, asset: &str) -> Result<BTreeSet<NaiveDate>> {
        let mut stmt = self.conn.prepare("SELECT date FROM prices WHERE asset = ?1")?;
        let rows = stmt.query_map([asset], |r| r.get::<_, NaiveDate>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Total quantity (all accounts, minor units) of `asset` at each date.
    fn holdings_at_dates(&self, asset: &str, dates: &[NaiveDate]) -> Result<Vec<(NaiveDate, i64)>> {
        dates.iter().map(|d| Ok((*d, self.holding_at(asset, *d)?))).collect()
    }

    fn holding_at(&self, asset: &str, date: NaiveDate) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE((SELECT SUM(qty) FROM v_opening WHERE asset = ?1), 0)
                  + COALESCE((SELECT SUM(qty) FROM legs WHERE asset = ?1 AND date <= ?2), 0)",
            params![asset, date],
            |r| r.get(0),
        )?)
    }
}

fn month_start_of(date: NaiveDate) -> NaiveDate {
    month_start(date.year(), date.month())
}

// ---------------------------------------------------------------------------- HTTP sources

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).user_agent(USER_AGENT).build()
}

fn get_json(agent: &ureq::Agent, url: &str, pause: Duration) -> Result<Value> {
    let response = agent.get(url).call().map_err(|e| Error::Fetch(format!("{url}: {e}")));
    std::thread::sleep(pause); // be polite: the endpoints rate-limit by IP
    let text = response?.into_string().map_err(|e| Error::Fetch(format!("{url}: {e}")))?;
    serde_json::from_str(&text).map_err(|e| Error::Fetch(format!("{url}: bad JSON: {e}")))
}

/// Yahoo Finance chart API, crypto priced in EUR (`SOL-EUR`).
pub struct YahooSource {
    agent: ureq::Agent,
    pub pause: Duration,
}

impl YahooSource {
    pub fn new() -> YahooSource {
        YahooSource { agent: agent(), pause: Duration::from_secs(3) }
    }
}

impl Default for YahooSource {
    fn default() -> Self {
        Self::new()
    }
}

impl PriceSource for YahooSource {
    fn name(&self) -> &str {
        "yahoo"
    }

    fn handles(&self, kind: AssetKind) -> bool {
        kind == AssetKind::Crypto
    }

    fn history(&self, asset: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<(NaiveDate, Decimal)>> {
        let start = from.and_hms_opt(0, 0, 0).expect("valid time").and_utc().timestamp();
        let end = to.succ_opt().expect("valid date").and_hms_opt(0, 0, 0).expect("valid time").and_utc().timestamp();
        let url = format!(
            "https://query1.finance.yahoo.com/v8/finance/chart/{asset}-EUR?period1={start}&period2={end}&interval=1d"
        );
        parse_yahoo_history(&get_json(&self.agent, &url, self.pause)?)
    }

    fn latest(&self, asset: &str) -> Result<Option<(NaiveDate, Decimal)>> {
        let url = format!("https://query1.finance.yahoo.com/v8/finance/chart/{asset}-EUR?range=5d&interval=1d");
        parse_yahoo_latest(&get_json(&self.agent, &url, self.pause)?)
    }
}

/// justETF performance chart, ETFs by ISIN in EUR.
pub struct JustEtfSource {
    agent: ureq::Agent,
    pub pause: Duration,
}

impl JustEtfSource {
    pub fn new() -> JustEtfSource {
        JustEtfSource { agent: agent(), pause: Duration::from_secs(3) }
    }

    fn url(isin: &str, from: NaiveDate, to: NaiveDate) -> String {
        format!(
            "https://www.justetf.com/api/etfs/{isin}/performance-chart?locale=en&currency=EUR&valuesType=MARKET_VALUE\
             &reduceData=false&includeDividends=false&features=DIVIDENDS&dateFrom={from}&dateTo={to}"
        )
    }
}

impl Default for JustEtfSource {
    fn default() -> Self {
        Self::new()
    }
}

impl PriceSource for JustEtfSource {
    fn name(&self) -> &str {
        "justetf"
    }

    fn handles(&self, kind: AssetKind) -> bool {
        kind == AssetKind::Etf
    }

    fn history(&self, asset: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<(NaiveDate, Decimal)>> {
        parse_justetf_history(&get_json(&self.agent, &Self::url(asset, from, to), self.pause)?)
    }

    fn latest(&self, asset: &str) -> Result<Option<(NaiveDate, Decimal)>> {
        let today = chrono::Local::now().date_naive();
        let from = today - chrono::Days::new(30);
        parse_justetf_latest(&get_json(&self.agent, &Self::url(asset, from, today), self.pause)?)
    }
}

// ---------------------------------------------------------------------------- JSON parsing

fn number(value: &Value) -> Option<Decimal> {
    match value {
        Value::Number(n) => parse_decimal(&n.to_string()).ok().map(|d| d.round_dp(6).normalize()),
        _ => None,
    }
}

fn unix_date(value: &Value) -> Option<NaiveDate> {
    value.as_i64().and_then(|ts| DateTime::from_timestamp(ts, 0)).map(|dt| dt.date_naive())
}

pub fn parse_yahoo_history(json: &Value) -> Result<Vec<(NaiveDate, Decimal)>> {
    let result = &json["chart"]["result"][0];
    let timestamps = result["timestamp"].as_array().ok_or_else(|| Error::Fetch(yahoo_error(json)))?;
    let closes = result["indicators"]["quote"][0]["close"]
        .as_array()
        .ok_or_else(|| Error::Fetch("yahoo: no close prices".to_string()))?;
    let mut out: Vec<(NaiveDate, Decimal)> = timestamps
        .iter()
        .zip(closes)
        .filter_map(|(ts, close)| Some((unix_date(ts)?, number(close)?))) // null closes are skipped
        .collect();
    out.sort_by_key(|(d, _)| *d);
    Ok(out)
}

pub fn parse_yahoo_latest(json: &Value) -> Result<Option<(NaiveDate, Decimal)>> {
    let meta = &json["chart"]["result"][0]["meta"];
    if meta.is_null() {
        return Err(Error::Fetch(yahoo_error(json)));
    }
    Ok(unix_date(&meta["regularMarketTime"]).zip(number(&meta["regularMarketPrice"])))
}

fn yahoo_error(json: &Value) -> String {
    json["chart"]["error"]["description"].as_str().unwrap_or("yahoo: unexpected response").to_string()
}

pub fn parse_justetf_history(json: &Value) -> Result<Vec<(NaiveDate, Decimal)>> {
    let series = json["series"].as_array().ok_or_else(|| Error::Fetch("justetf: no series".to_string()))?;
    let mut out = Vec::new();
    for point in series {
        let date = point["date"].as_str().and_then(|d| NaiveDate::parse_from_str(&d[..d.len().min(10)], "%Y-%m-%d").ok());
        if let (Some(date), Some(close)) = (date, number(&point["value"]["raw"])) {
            out.push((date, close));
        }
    }
    out.sort_by_key(|(d, _)| *d);
    Ok(out)
}

pub fn parse_justetf_latest(json: &Value) -> Result<Option<(NaiveDate, Decimal)>> {
    let date = json["latestQuoteDate"].as_str().and_then(|d| NaiveDate::parse_from_str(&d[..d.len().min(10)], "%Y-%m-%d").ok());
    Ok(date.zip(number(&json["latestQuote"]["raw"])))
}
