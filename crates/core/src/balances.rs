//! Balances, reconciliation against verified checkpoints, closing and reopening years.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use rusqlite::params;
use rust_decimal::Decimal;

use crate::ledger::{category_id, insert_legs, CheckedLeg};
use crate::model::{Amount, CategoryKind, TxnStatus};
use crate::{Db, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balance {
    pub account: String,
    pub asset: String,
    pub qty: Amount,
}

/// A difference between the computed balance and the verified checkpoint at the end of a year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub year: i32,
    pub account: String,
    pub asset: String,
    pub computed: Amount,
    pub checkpoint: Amount,
}

impl Gap {
    /// checkpoint - computed: what an adjustment would add.
    pub fn diff(&self) -> Amount {
        self.checkpoint + -self.computed
    }
}

/// A balance read from the real account (bank statement, broker report).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBalance {
    pub account: String,
    pub asset: String,
    pub qty: Decimal,
}

const BALANCES_SQL: &str = "
    WITH pairs AS (
        SELECT account_id, asset FROM v_opening
        UNION
        SELECT account_id, asset FROM legs
    )
    SELECT a.name, p.asset, s.unit,
           COALESCE((SELECT o.qty FROM v_opening o WHERE o.account_id = p.account_id AND o.asset = p.asset), 0)
         + COALESCE((SELECT SUM(l.qty) FROM legs l
                     WHERE l.account_id = p.account_id AND l.asset = p.asset AND l.date <= ?1), 0)
    FROM pairs p
    JOIN accounts a ON a.id = p.account_id
    JOIN assets s   ON s.code = p.asset
    ORDER BY a.name, p.asset";

impl Db {
    /// Balance of every account/asset at the end of `date` (opening checkpoint + legs up to `date`).
    /// Includes zero balances of pairs that were ever used.
    pub fn balances_at(&self, date: NaiveDate) -> Result<Vec<Balance>> {
        balances_at(&self.conn, date)
    }

    pub fn balance(&self, account: &str, asset: &str, date: NaiveDate) -> Result<Amount> {
        let unit = self.unit(asset)?;
        Ok(self
            .balances_at(date)?
            .into_iter()
            .find(|b| b.account == account && b.asset == asset)
            .map(|b| b.qty)
            .unwrap_or(Amount::zero(unit)))
    }

    /// Stored checkpoint of `year`: account/asset -> qty.
    pub fn checkpoint(&self, year: i32) -> Result<Vec<Balance>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.name, c.asset, s.unit, c.qty FROM checkpoints c
             JOIN accounts a ON a.id = c.account_id JOIN assets s ON s.code = c.asset
             WHERE c.year = ?1 ORDER BY a.name, c.asset",
        )?;
        let rows = stmt.query_map([year], |r| {
            Ok(Balance { account: r.get(0)?, asset: r.get(1)?, qty: Amount::new(r.get(3)?, r.get(2)?) })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Compare the computed balances on Dec 31 of `year` with the stored checkpoint.
    /// Empty result = the year reconciles exactly.
    pub fn reconcile(&self, year: i32) -> Result<Vec<Gap>> {
        let checkpoint = self.checkpoint(year)?;
        if checkpoint.is_empty() {
            return Err(Error::NotFound(format!("checkpoint for {year}")));
        }
        let computed = self.balances_at(year_end(year))?;
        Ok(gaps(year, &computed, &checkpoint))
    }

    /// Store the verified closing balances of `year` and close it.
    ///
    /// The previous year must be closed. If the computed balances do not match, nothing is written
    /// and `Error::Unreconciled(gaps)` is returned, unless `adjust` is true: then one
    /// Adjustment/Reconciliation transaction per gap is added on Dec 31 (as in the migration).
    pub fn close_year(
        &mut self,
        year: i32,
        verified: &[VerifiedBalance],
        verified_on: NaiveDate,
        adjust: bool,
    ) -> Result<Vec<Gap>> {
        if self.is_year_closed(year)? {
            return Err(Error::Invalid(format!("year {year} is already closed")));
        }
        let opening = self.opening_year()?.ok_or_else(|| Error::NotFound("opening checkpoint".to_string()))?;
        if year <= opening {
            return Err(Error::Invalid(format!("year {year} is not after the opening year {opening}")));
        }
        if year - 1 != opening && !self.is_year_closed(year - 1)? {
            return Err(Error::Invalid(format!("close {} first", year - 1)));
        }

        let mut checkpoint = Vec::new();
        for v in verified {
            let unit = self.unit(&v.asset)?;
            self.account_id(&v.account)?;
            checkpoint.push(Balance { account: v.account.clone(), asset: v.asset.clone(), qty: Amount::from_decimal(v.qty, unit)? });
        }
        let computed = self.balances_at(year_end(year))?;
        let found = gaps(year, &computed, &checkpoint);
        if !found.is_empty() && !adjust {
            return Err(Error::Unreconciled(found));
        }

        let accounts: BTreeMap<String, i64> = self.accounts()?.into_iter().map(|a| (a.name, a.id)).collect();
        let tx = self.conn.transaction()?;
        tx.execute("INSERT OR IGNORE INTO years(year, closed) VALUES (?1, 0)", [year])?;
        tx.execute("DELETE FROM checkpoints WHERE year = ?1", [year])?;
        for b in &checkpoint {
            tx.execute(
                "INSERT INTO checkpoints(year, account_id, asset, qty, verified_on) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![year, accounts[&b.account], b.asset, b.qty.minor, verified_on],
            )?;
        }
        if !found.is_empty() {
            let category = category_id(&tx, "Adjustment", "Reconciliation", CategoryKind::Adjustment)?;
            for gap in &found {
                tx.execute(
                    "INSERT INTO transactions(category_id, description, status, source) VALUES (?1, ?2, ?3, 'manual')",
                    params![category, format!("Reconciliation to verified {year} closing balance"), TxnStatus::Ok.as_str()],
                )?;
                let txn_id = tx.last_insert_rowid();
                let leg = CheckedLeg {
                    account_id: accounts[&gap.account],
                    asset: gap.asset.clone(),
                    date: year_end(year),
                    qty: gap.diff().minor,
                    import_ref: None,
                };
                insert_legs(&tx, txn_id, &[leg])?;
            }
        }
        tx.execute("UPDATE years SET closed = 1 WHERE year = ?1", [year])?;
        tx.commit()?;
        Ok(found)
    }

    /// Opening balances for a new database: the verified balances at the end of `year`, which
    /// becomes the closed opening year. Only allowed while no checkpoint exists.
    pub fn set_opening(&mut self, year: i32, verified: &[VerifiedBalance], verified_on: NaiveDate) -> Result<()> {
        if self.opening_year()?.is_some() {
            return Err(Error::Invalid("the opening balance is already set".to_string()));
        }
        let first_leg: Option<NaiveDate> = self.conn.query_row("SELECT MIN(date) FROM legs", [], |r| r.get(0))?;
        if let Some(first) = first_leg {
            if first <= year_end(year) {
                return Err(Error::Invalid(format!("legs exist on or before {}", year_end(year))));
            }
        }
        let mut rows = Vec::new();
        for v in verified {
            let account_id = self.account_id(&v.account)?;
            let qty = Amount::from_decimal(v.qty, self.unit(&v.asset)?)?;
            rows.push((account_id, v.asset.clone(), qty.minor));
        }
        let tx = self.conn.transaction()?;
        for (account_id, asset, qty) in rows {
            tx.execute(
                "INSERT INTO checkpoints(year, account_id, asset, qty, verified_on) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![year, account_id, asset, qty, verified_on],
            )?;
        }
        tx.execute("INSERT INTO years(year, closed) VALUES (?1, 1) ON CONFLICT(year) DO UPDATE SET closed = 1", [year])?;
        tx.commit()?;
        Ok(())
    }

    /// Make a closed year writable again (checkpoints are kept). Later years must be open.
    pub fn reopen_year(&mut self, year: i32) -> Result<()> {
        if !self.is_year_closed(year)? {
            return Err(Error::Invalid(format!("year {year} is not closed")));
        }
        let later_closed: i64 =
            self.conn.query_row("SELECT COUNT(*) FROM years WHERE year > ?1 AND closed = 1", [year], |r| r.get(0))?;
        if later_closed > 0 {
            return Err(Error::Invalid(format!("reopen the years after {year} first")));
        }
        self.conn.execute("UPDATE years SET closed = 0 WHERE year = ?1", [year])?;
        Ok(())
    }
}

pub(crate) fn balances_at(conn: &rusqlite::Connection, date: NaiveDate) -> Result<Vec<Balance>> {
    let mut stmt = conn.prepare(BALANCES_SQL)?;
    let rows = stmt.query_map([date], |r| {
        Ok(Balance { account: r.get(0)?, asset: r.get(1)?, qty: Amount::new(r.get(3)?, r.get(2)?) })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub(crate) fn year_end(year: i32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, 12, 31).expect("valid date")
}

fn gaps(year: i32, computed: &[Balance], checkpoint: &[Balance]) -> Vec<Gap> {
    let mut keys: BTreeMap<(String, String), (Option<Amount>, Option<Amount>)> = BTreeMap::new();
    for b in computed {
        keys.entry((b.account.clone(), b.asset.clone())).or_default().0 = Some(b.qty);
    }
    for b in checkpoint {
        keys.entry((b.account.clone(), b.asset.clone())).or_default().1 = Some(b.qty);
    }
    let mut out = Vec::new();
    for ((account, asset), (computed, checkpoint)) in keys {
        let unit = computed.or(checkpoint).map(|a| a.unit).unwrap_or(1);
        let computed = computed.unwrap_or(Amount::zero(unit));
        let checkpoint = checkpoint.unwrap_or(Amount::zero(unit));
        if computed != checkpoint {
            out.push(Gap { year, account, asset, computed, checkpoint });
        }
    }
    out
}
