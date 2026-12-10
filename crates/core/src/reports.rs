//! Queries behind the interface panels. Amounts are exact: `Amount` for EUR sums (integers in
//! cents) and `Decimal` for market values. The SQL views in schema.sql use REAL and are only used
//! to cross-check these results in the tests.

use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::{Datelike, NaiveDate};
use rusqlite::OptionalExtension;
use rust_decimal::Decimal;

use crate::balances::balances_at;
use crate::model::{Amount, AssetKind, Transaction};
use crate::util::{month_end, month_ends, month_start, prev_month};
use crate::{Db, Result};

/// EUR minor units per euro (assets.unit of EUR).
const EUR_UNIT: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Year(i32),
    Month(i32, u32),
}

impl Period {
    pub fn range(self) -> (NaiveDate, NaiveDate) {
        match self {
            Period::Year(y) => (month_start(y, 1), month_end(y, 12)),
            Period::Month(y, m) => (month_start(y, m), month_end(y, m)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworthPoint {
    pub date: NaiveDate,
    pub liquidity: Decimal,
    pub investments: Decimal,
    /// Assets held on that date without any price at or before it (valued at 0).
    pub missing_prices: Vec<String>,
}

impl NetworthPoint {
    pub fn total(&self) -> Decimal {
        self.liquidity + self.investments
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthCashflow {
    pub month: u32,
    pub income: Amount,
    /// Positive amount spent.
    pub expense: Amount,
    /// Positive amount paid into trades (net of sells).
    pub invested: Amount,
}

impl MonthCashflow {
    pub fn saved(&self) -> Amount {
        self.income + -self.expense
    }

    /// (income - expense) / income; None without income.
    pub fn saving_rate(&self) -> Option<Decimal> {
        if self.income.minor <= 0 {
            return None;
        }
        Some(Decimal::from(self.saved().minor) / Decimal::from(self.income.minor))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTotal {
    pub name: String,
    pub total: Amount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryVsAverage {
    pub category: String,
    pub this_month: Amount,
    /// Average monthly spend over the previous 12 months.
    pub average: Amount,
}

impl CategoryVsAverage {
    /// Change vs average, e.g. 0.06 = +6%. None when the average is 0.
    pub fn change(&self) -> Option<Decimal> {
        if self.average.minor == 0 {
            return None;
        }
        Some(Decimal::from(self.this_month.minor - self.average.minor) / Decimal::from(self.average.minor))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holding {
    pub asset: String,
    pub name: String,
    pub kind: AssetKind,
    pub qty: Amount,
    pub price: Option<(NaiveDate, Decimal)>,
    pub value: Option<Decimal>,
    /// Average cost of the units held: EUR paid in buys, less the average cost of units sold.
    pub cost_basis: Decimal,
    /// Gains realized by sells up to the date: proceeds − average cost of the units sold.
    pub realized: Decimal,
}

/// A sell of a single-asset trade, valued at average cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sale {
    pub transaction_id: i64,
    pub date: NaiveDate,
    pub account: String,
    pub asset: String,
    pub qty: Amount,
    /// EUR received.
    pub proceeds: Decimal,
    /// Average cost of the units sold.
    pub cost: Decimal,
    pub gain: Decimal,
}

/// Running average-cost position of one asset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Position {
    held: Decimal,
    cost: Decimal,
    realized: Decimal,
}

impl Holding {
    pub fn gain(&self) -> Option<Decimal> {
        self.value.map(|v| v - self.cost_basis)
    }

    pub fn return_pct(&self) -> Option<Decimal> {
        if self.cost_basis <= Decimal::ZERO {
            return None;
        }
        self.gain().map(|g| g / self.cost_basis)
    }
}

/// Which assets an investments chart shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetFilter {
    All,
    Kind(AssetKind),
    Asset(String),
}

impl AssetFilter {
    pub fn matches(&self, code: &str, kind: AssetKind) -> bool {
        match self {
            AssetFilter::All => kind != AssetKind::Currency,
            AssetFilter::Kind(k) => kind == *k,
            AssetFilter::Asset(a) => a == code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestmentPoint {
    pub date: NaiveDate,
    pub value: Decimal,
    pub cost_basis: Decimal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxnFilter {
    pub account: Option<String>,
    pub category: Option<String>,
    pub day: Option<NaiveDate>,
}

const FLOW_EUR_LEGS: &str = "
    FROM legs l
    JOIN transactions t ON t.id = l.transaction_id
    JOIN categories c   ON c.id = t.category_id
    WHERE c.kind = 'flow' AND l.asset = 'EUR' AND l.qty < 0";

impl Db {
    // ------------------------------------------------------------------ net worth

    /// Liquidity (EUR) and investments (assets x latest price at or before `date`).
    pub fn networth_at(&self, date: NaiveDate) -> Result<NetworthPoint> {
        let kinds = self.asset_kinds()?;
        let mut per_asset: BTreeMap<String, i64> = BTreeMap::new();
        for b in balances_at(&self.conn, date)? {
            *per_asset.entry(b.asset).or_default() += b.qty.minor;
        }
        let mut liquidity = Decimal::ZERO;
        let mut investments = Decimal::ZERO;
        let mut missing_prices = Vec::new();
        for (asset, minor) in per_asset {
            if minor == 0 {
                continue;
            }
            let (kind, unit) = kinds[&asset];
            let qty = Decimal::from(minor) / Decimal::from(unit);
            if asset == "EUR" {
                liquidity += qty;
            } else if kind != AssetKind::Currency {
                match self.price_at(&asset, date)? {
                    Some((_, close)) => investments += qty * close,
                    None => missing_prices.push(asset),
                }
            }
        }
        Ok(NetworthPoint { date, liquidity, investments, missing_prices })
    }

    /// Net worth at every month end between `from` and `to` (a month end after `to` is not included;
    /// use `networth_at(today)` for the live point).
    /// Months before the opening balance (Dec 31 of the opening year) are not included.
    pub fn networth_monthly(&self, from: NaiveDate, to: NaiveDate) -> Result<Vec<NetworthPoint>> {
        self.series_dates(from, to)?.into_iter().map(|d| self.networth_at(d)).collect()
    }

    /// Month ends in [from, to], not before the opening balance date.
    fn series_dates(&self, from: NaiveDate, to: NaiveDate) -> Result<Vec<NaiveDate>> {
        let first = self.opening_year()?.map(|y| month_end(y, 12));
        Ok(month_ends(from, to).into_iter().filter(|d| *d <= to && first.is_none_or(|f| *d >= f)).collect())
    }

    /// Latest stored price at or before `date`.
    pub fn price_at(&self, asset: &str, date: NaiveDate) -> Result<Option<(NaiveDate, Decimal)>> {
        let row: Option<(NaiveDate, String)> = self
            .conn
            .query_row(
                "SELECT date, close FROM prices WHERE asset = ?1 AND date <= ?2 ORDER BY date DESC LIMIT 1",
                rusqlite::params![asset, date],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((d, close)) => Ok(Some((d, parse_decimal(&close)?))),
            None => Ok(None),
        }
    }

    fn asset_kinds(&self) -> Result<BTreeMap<String, (AssetKind, i64)>> {
        Ok(self.assets()?.into_iter().map(|a| (a.code, (a.kind, a.unit))).collect())
    }

    // ------------------------------------------------------------------ cashflow

    /// Income, expense and invested per month of `year` (12 entries, zeros included).
    pub fn cashflow_monthly(&self, year: i32) -> Result<Vec<MonthCashflow>> {
        let mut months: Vec<MonthCashflow> = (1..=12)
            .map(|m| MonthCashflow {
                month: m,
                income: Amount::zero(EUR_UNIT),
                expense: Amount::zero(EUR_UNIT),
                invested: Amount::zero(EUR_UNIT),
            })
            .collect();
        let mut stmt = self.conn.prepare(
            "SELECT CAST(substr(l.date, 6, 2) AS INTEGER),
                    SUM(CASE WHEN c.kind = 'flow' AND l.qty > 0 THEN l.qty ELSE 0 END),
                    SUM(CASE WHEN c.kind = 'flow' AND l.qty < 0 THEN -l.qty ELSE 0 END),
                    SUM(CASE WHEN c.kind = 'trade' THEN -l.qty ELSE 0 END)
             FROM legs l
             JOIN transactions t ON t.id = l.transaction_id
             JOIN categories c   ON c.id = t.category_id
             WHERE l.asset = 'EUR' AND substr(l.date, 1, 4) = ?1
             GROUP BY 1",
        )?;
        let rows = stmt.query_map([year.to_string()], |r| {
            Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
        })?;
        for row in rows {
            let (m, income, expense, invested) = row?;
            let entry = &mut months[(m - 1) as usize];
            entry.income = Amount::new(income, EUR_UNIT);
            entry.expense = Amount::new(expense, EUR_UNIT);
            entry.invested = Amount::new(invested, EUR_UNIT);
        }
        Ok(months)
    }

    // ------------------------------------------------------------------ expenses

    /// Spending per category in the period, largest first (positive amounts).
    pub fn expenses_by_category(&self, period: Period) -> Result<Vec<NamedTotal>> {
        let (from, to) = period.range();
        self.named_totals(
            &format!("SELECT c.category, -SUM(l.qty) {FLOW_EUR_LEGS} AND l.date BETWEEN ?1 AND ?2 GROUP BY 1"),
            rusqlite::params![from, to],
        )
    }

    /// Spending per subcategory of one category in the period, largest first.
    pub fn expenses_by_subcategory(&self, period: Period, category: &str) -> Result<Vec<NamedTotal>> {
        let (from, to) = period.range();
        self.named_totals(
            &format!(
                "SELECT c.subcategory, -SUM(l.qty) {FLOW_EUR_LEGS} AND l.date BETWEEN ?1 AND ?2 AND c.category = ?3 GROUP BY 1"
            ),
            rusqlite::params![from, to, category],
        )
    }

    fn named_totals(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<NamedTotal>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params, |r| {
            Ok(NamedTotal { name: r.get(0)?, total: Amount::new(r.get(1)?, EUR_UNIT) })
        })?;
        let mut out: Vec<NamedTotal> = rows.collect::<std::result::Result<_, _>>()?;
        out.sort_by(|a, b| b.total.minor.cmp(&a.total.minor).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Spending per day of the month, every day included.
    pub fn daily_spend(&self, year: i32, month: u32) -> Result<Vec<(NaiveDate, Amount)>> {
        let (from, to) = Period::Month(year, month).range();
        let mut stmt =
            self.conn.prepare(&format!("SELECT l.date, -SUM(l.qty) {FLOW_EUR_LEGS} AND l.date BETWEEN ?1 AND ?2 GROUP BY 1"))?;
        let rows = stmt.query_map(rusqlite::params![from, to], |r| Ok((r.get::<_, NaiveDate>(0)?, r.get::<_, i64>(1)?)))?;
        let spent: BTreeMap<NaiveDate, i64> = rows.collect::<std::result::Result<_, _>>()?;
        Ok(from
            .iter_days()
            .take_while(|d| *d <= to)
            .map(|d| (d, Amount::new(spent.get(&d).copied().unwrap_or(0), EUR_UNIT)))
            .collect())
    }

    /// Spending per category this month vs the average of the previous 12 months.
    pub fn category_vs_average(&self, year: i32, month: u32) -> Result<Vec<CategoryVsAverage>> {
        let this: BTreeMap<String, i64> = self
            .expenses_by_category(Period::Month(year, month))?
            .into_iter()
            .map(|t| (t.name, t.total.minor))
            .collect();
        let (py, pm) = prev_month(year, month);
        let to = month_end(py, pm);
        let mut from_y = py;
        let mut from_m = pm;
        for _ in 0..11 {
            (from_y, from_m) = prev_month(from_y, from_m);
        }
        let from = month_start(from_y, from_m);
        let mut stmt =
            self.conn.prepare(&format!("SELECT c.category, -SUM(l.qty) {FLOW_EUR_LEGS} AND l.date BETWEEN ?1 AND ?2 GROUP BY 1"))?;
        let rows = stmt.query_map(rusqlite::params![from, to], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let past: BTreeMap<String, i64> = rows.collect::<std::result::Result<_, _>>()?;

        let mut names: Vec<&String> = this.keys().chain(past.keys()).collect();
        names.sort();
        names.dedup();
        let mut out: Vec<CategoryVsAverage> = names
            .into_iter()
            .map(|name| {
                let total_12 = past.get(name).copied().unwrap_or(0);
                // round half away from zero to whole cents
                let average = (total_12 * 2 + 12 * total_12.signum()) / 24;
                CategoryVsAverage {
                    category: name.clone(),
                    this_month: Amount::new(this.get(name).copied().unwrap_or(0), EUR_UNIT),
                    average: Amount::new(average, EUR_UNIT),
                }
            })
            .collect();
        out.sort_by(|a, b| b.this_month.minor.cmp(&a.this_month.minor).then(b.average.minor.cmp(&a.average.minor)));
        Ok(out)
    }

    // ------------------------------------------------------------------ investments

    /// Holdings at `date` (summed over accounts), with value and cost basis.
    pub fn holdings(&self, date: NaiveDate, filter: &AssetFilter) -> Result<Vec<Holding>> {
        let assets = self.assets()?;
        let cost = self.cost_basis_at(date)?;
        let mut per_asset: BTreeMap<String, i64> = BTreeMap::new();
        for b in balances_at(&self.conn, date)? {
            *per_asset.entry(b.asset).or_default() += b.qty.minor;
        }
        let mut out = Vec::new();
        for asset in assets {
            if !filter.matches(&asset.code, asset.kind) || asset.kind == AssetKind::Currency {
                continue;
            }
            let minor = per_asset.get(&asset.code).copied().unwrap_or(0);
            if minor == 0 {
                continue;
            }
            let qty = Amount::new(minor, asset.unit);
            let price = self.price_at(&asset.code, date)?;
            let value = price.map(|(_, close)| qty.to_decimal() * close);
            let position = cost.get(&asset.code).copied().unwrap_or_default();
            out.push(Holding {
                cost_basis: position.cost,
                realized: position.realized,
                asset: asset.code,
                name: asset.name,
                kind: asset.kind,
                qty,
                price,
                value,
            });
        }
        out.sort_by(|a, b| b.value.unwrap_or_default().cmp(&a.value.unwrap_or_default()).then(a.asset.cmp(&b.asset)));
        Ok(out)
    }

    /// Market value and cost basis at every month end, for the selected assets.
    pub fn investments_monthly(&self, filter: &AssetFilter, from: NaiveDate, to: NaiveDate) -> Result<Vec<InvestmentPoint>> {
        let mut out = Vec::new();
        for date in self.series_dates(from, to)? {
            let holdings = self.holdings(date, filter)?;
            let value = holdings.iter().filter_map(|h| h.value).sum();
            // cost basis also for assets sold to zero, so contributions stay visible
            let kinds = self.asset_kinds()?;
            let cost_basis = self
                .cost_basis_at(date)?
                .into_iter()
                .filter(|(code, _)| kinds.get(code).is_some_and(|(kind, _)| filter.matches(code, *kind)))
                .map(|(_, p)| p.cost)
                .sum();
            out.push(InvestmentPoint { date, value, cost_basis });
        }
        Ok(out)
    }

    /// Average-cost position per asset up to `date`, from the trades with exactly one non-EUR
    /// leg (crypto swaps are not counted). Units in the opening checkpoint count at zero cost.
    fn cost_basis_at(&self, date: NaiveDate) -> Result<BTreeMap<String, Position>> {
        Ok(self.walk_trades(date)?.0)
    }

    /// Sells in `period`, valued at average cost.
    pub fn sales(&self, period: Period) -> Result<Vec<Sale>> {
        let (from, to) = period.range();
        Ok(self.walk_trades(to)?.1.into_iter().filter(|s| s.date >= from).collect())
    }

    fn walk_trades(&self, until: NaiveDate) -> Result<(BTreeMap<String, Position>, Vec<Sale>)> {
        let mut positions: BTreeMap<String, Position> = BTreeMap::new();
        if let Some(year) = self.opening_year()? {
            let mut stmt = self.conn.prepare(
                "SELECT k.asset, SUM(k.qty), s.unit FROM checkpoints k JOIN assets s ON s.code = k.asset
                 WHERE k.year = ?1 AND s.kind <> 'currency' GROUP BY k.asset",
            )?;
            let rows = stmt.query_map([year], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
            for row in rows {
                let (asset, minor, unit) = row?;
                positions.entry(asset).or_default().held = Decimal::from(minor) / Decimal::from(unit);
            }
        }
        let mut stmt = self.conn.prepare(
            "SELECT t.id, al.date, a.name, al.asset, al.qty, s.unit,
                    COALESCE((SELECT SUM(e.qty) FROM legs e WHERE e.transaction_id = t.id AND e.asset = 'EUR'), 0)
             FROM transactions t
             JOIN categories c ON c.id = t.category_id AND c.kind = 'trade'
             JOIN legs al      ON al.transaction_id = t.id AND al.asset <> 'EUR'
             JOIN assets s     ON s.code = al.asset
             JOIN accounts a   ON a.id = al.account_id
             WHERE al.date <= ?1
               AND (SELECT COUNT(*) FROM legs x WHERE x.transaction_id = t.id AND x.asset <> 'EUR') = 1
             ORDER BY al.date, t.id",
        )?;
        let rows = stmt.query_map([until], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, NaiveDate>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        let mut sales = Vec::new();
        for row in rows {
            let (transaction_id, date, account, asset, minor, unit, eur_minor) = row?;
            let qty = Decimal::from(minor) / Decimal::from(unit);
            let eur = Decimal::from(eur_minor) / Decimal::from(EUR_UNIT);
            let p = positions.entry(asset.clone()).or_default();
            if minor >= 0 {
                p.held += qty;
                p.cost -= eur;
            } else {
                let sold = -qty;
                let cost = if p.held > Decimal::ZERO { (p.cost * sold.min(p.held) / p.held).round_dp(2) } else { Decimal::ZERO };
                let gain = eur - cost;
                p.held -= sold;
                p.cost -= cost;
                p.realized += gain;
                sales.push(Sale { transaction_id, date, account, asset, qty: Amount::new(minor, unit), proceeds: eur, cost, gain });
            }
        }
        Ok((positions, sales))
    }

    // ------------------------------------------------------------------ transactions

    /// Transactions with at least one leg in the period (newest first). A transfer is one
    /// transaction with both legs.
    pub fn transactions(&self, period: Period, filter: &TxnFilter) -> Result<Vec<Transaction>> {
        let (mut from, mut to) = period.range();
        if let Some(day) = filter.day {
            from = day;
            to = day;
        }
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT t.id
             FROM transactions t
             JOIN categories c ON c.id = t.category_id
             JOIN legs l       ON l.transaction_id = t.id
             JOIN accounts a   ON a.id = l.account_id
             WHERE l.date BETWEEN ?1 AND ?2
               AND (?3 IS NULL OR a.name = ?3)
               AND (?4 IS NULL OR c.category = ?4)",
        )?;
        let ids = stmt.query_map(rusqlite::params![from, to, filter.account, filter.category], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for id in ids {
            out.push(self.transaction(id?)?);
        }
        out.sort_by(|a, b| b.date().cmp(&a.date()).then(b.id.cmp(&a.id)));
        Ok(out)
    }

    /// Year/month of the newest leg (for default panel selection).
    pub fn latest_activity(&self) -> Result<Option<(i32, u32)>> {
        let date: Option<NaiveDate> = self.conn.query_row("SELECT MAX(date) FROM legs", [], |r| r.get(0))?;
        Ok(date.map(|d| (d.year(), d.month())))
    }
}

pub(crate) fn parse_decimal(text: &str) -> Result<Decimal> {
    Decimal::from_str(text)
        .or_else(|_| Decimal::from_scientific(text))
        .map_err(|e| crate::Error::Invalid(format!("bad decimal {text:?}: {e}")))
}
