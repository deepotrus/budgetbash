//! Unmatched transfer legs: finding the other side and linking them into one transfer.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection};

use crate::ledger::category_id;
use crate::model::{Amount, CategoryKind, TxnStatus};
use crate::{Db, Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmatchedLeg {
    pub transaction_id: i64,
    pub leg_id: i64,
    pub account: String,
    pub asset: String,
    pub date: NaiveDate,
    pub qty: Amount,
    /// Original label, e.g. "ToDirecta": a hint for the other side.
    pub subcategory: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub leg: UnmatchedLeg,
    pub days_apart: i64,
}

impl Db {
    /// All legs of unmatched transfer transactions, by date.
    pub fn unmatched_transfers(&self) -> Result<Vec<UnmatchedLeg>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, l.id, a.name, l.asset, l.date, l.qty, s.unit, c.subcategory, t.description
             FROM transactions t
             JOIN categories c ON c.id = t.category_id
             JOIN legs l       ON l.transaction_id = t.id
             JOIN accounts a   ON a.id = l.account_id
             JOIN assets s     ON s.code = l.asset
             WHERE t.status = 'unmatched' AND c.kind = 'transfer'
             ORDER BY l.date, l.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(UnmatchedLeg {
                transaction_id: r.get(0)?,
                leg_id: r.get(1)?,
                account: r.get(2)?,
                asset: r.get(3)?,
                date: r.get(4)?,
                qty: Amount::new(r.get(5)?, r.get(6)?),
                subcategory: r.get(7)?,
                description: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Other unmatched legs that could be the other side of `leg_id`: same asset, opposite amount,
    /// another account, at most `max_days` apart. Nearest date first.
    pub fn transfer_candidates(&self, leg_id: i64, max_days: i64) -> Result<Vec<Candidate>> {
        let all = self.unmatched_transfers()?;
        let leg = all
            .iter()
            .find(|l| l.leg_id == leg_id)
            .ok_or_else(|| Error::NotFound(format!("unmatched transfer leg {leg_id}")))?;
        let mut out: Vec<Candidate> = all
            .iter()
            .filter(|c| {
                c.transaction_id != leg.transaction_id
                    && c.account != leg.account
                    && c.asset == leg.asset
                    && c.qty.minor == -leg.qty.minor
                    && (c.date - leg.date).num_days().abs() <= max_days
            })
            .map(|c| Candidate { leg: c.clone(), days_apart: (c.date - leg.date).num_days().abs() })
            .collect();
        out.sort_by_key(|c| (c.days_apart, c.leg.date, c.leg.leg_id));
        Ok(out)
    }

    /// Merge unmatched transfer transactions into one balanced transfer (any number of legs,
    /// e.g. one -100 and two +50). Returns the new transaction id.
    pub fn link_transfers(&mut self, transaction_ids: &[i64], description: Option<&str>) -> Result<i64> {
        let ids: BTreeSet<i64> = transaction_ids.iter().copied().collect();
        if ids.len() < 2 {
            return Err(Error::Invalid("link needs at least two transactions".to_string()));
        }
        let mut legs = Vec::new();
        let mut descriptions = Vec::new();
        for id in &ids {
            let txn = self.transaction(*id)?;
            if txn.kind != CategoryKind::Transfer || txn.status != TxnStatus::Unmatched {
                return Err(Error::Invalid(format!("transaction {id} is not an unmatched transfer")));
            }
            if !txn.description.is_empty() && !descriptions.contains(&txn.description) {
                descriptions.push(txn.description.clone());
            }
            legs.extend(txn.legs);
        }
        for leg in &legs {
            if self.is_year_closed(leg.date.year())? {
                return Err(Error::YearClosed(leg.date.year()));
            }
        }
        let mut sums: BTreeMap<&str, i64> = BTreeMap::new();
        for leg in &legs {
            *sums.entry(leg.asset.as_str()).or_default() += leg.qty.minor;
        }
        if let Some((asset, sum)) = sums.iter().find(|(_, s)| **s != 0) {
            return Err(Error::Invalid(format!("linked legs do not sum to 0 for {asset} (sum {sum} minor units)")));
        }
        let accounts: BTreeSet<&str> = legs.iter().map(|l| l.account.as_str()).collect();
        if accounts.len() < 2 {
            return Err(Error::Invalid("linked legs are all on the same account".to_string()));
        }

        let description = description.map(str::to_string).unwrap_or_else(|| descriptions.join(" | "));
        let tx = self.conn.transaction()?;
        let ids: Vec<i64> = ids.into_iter().collect();
        let new_id = link_in(&tx, &ids, &description, "manual")?;
        tx.commit()?;
        Ok(new_id)
    }
}

impl Db {
    /// Record the missing other side of an unmatched transfer on `account`: a leg with the
    /// opposite amount on the same date, added to the same transaction, which becomes `ok`.
    /// The existing legs (and their import keys) are kept as they are.
    pub fn complete_transfer(&mut self, transaction_id: i64, account: &str) -> Result<()> {
        let txn = self.transaction(transaction_id)?;
        if txn.kind != CategoryKind::Transfer || txn.status != TxnStatus::Unmatched {
            return Err(Error::Invalid(format!("transaction {transaction_id} is not an unmatched transfer")));
        }
        let account_id = self.account_id(account)?;
        if txn.legs.iter().any(|l| l.account == account) {
            return Err(Error::Invalid(format!("the other side must be on another account than {account}")));
        }
        let date = txn.legs.iter().map(|l| l.date).max().ok_or_else(|| Error::Invalid("transfer has no legs".to_string()))?;
        let mut sums: BTreeMap<&str, i64> = BTreeMap::new();
        for leg in &txn.legs {
            *sums.entry(leg.asset.as_str()).or_default() += leg.qty.minor;
        }
        sums.retain(|_, s| *s != 0);
        if sums.is_empty() {
            return Err(Error::Invalid(format!("transaction {transaction_id} already sums to 0")));
        }
        let tx = self.conn.transaction()?;
        for leg in &txn.legs {
            crate::ledger::ensure_open_year(&tx, leg.date.year())?;
        }
        for (asset, sum) in &sums {
            tx.execute(
                "INSERT INTO legs(transaction_id, account_id, asset, date, qty) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![transaction_id, account_id, asset, date, -sum],
            )?;
        }
        tx.execute("UPDATE transactions SET status = 'ok' WHERE id = ?1", [transaction_id])?;
        tx.commit()?;
        Ok(())
    }
}

/// Writes of a link (callers validate): one new ok transfer owns all legs of `ids`.
pub(crate) fn link_in(conn: &Connection, ids: &[i64], description: &str, source: &str) -> Result<i64> {
    let category = category_id(conn, "Transfer", "Internal", CategoryKind::Transfer)?;
    conn.execute(
        "INSERT INTO transactions(category_id, description, status, source) VALUES (?1, ?2, 'ok', ?3)",
        params![category, description, source],
    )?;
    let new_id = conn.last_insert_rowid();
    for id in ids {
        conn.execute("UPDATE legs SET transaction_id = ?1 WHERE transaction_id = ?2", params![new_id, id])?;
        conn.execute("DELETE FROM transactions WHERE id = ?1", [id])?;
    }
    Ok(new_id)
}
