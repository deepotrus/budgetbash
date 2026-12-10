//! Writing transactions. Every write is validated before it touches the database and runs in one
//! SQLite transaction. Closed years are refused (the schema triggers are the backstop).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};

use crate::db::map_sql;
use crate::model::{Amount, CategoryKind, Leg, NewLeg, Transaction, TxnStatus};
use crate::{Db, Error, Result};

#[derive(Debug, Clone)]
pub struct NewTransaction {
    pub category: String,
    pub subcategory: String,
    pub kind: CategoryKind,
    pub description: String,
    pub status: TxnStatus,
    /// 'manual', 'import:hype', 'migration', ...
    pub source: String,
    /// Imported legs carry `NewLeg::import_ref`; a bank row can be stored only once.
    pub legs: Vec<NewLeg>,
}

impl NewTransaction {
    /// Income or expense on one account (sign of `qty` decides).
    pub fn flow(category: &str, subcategory: &str, description: &str, leg: NewLeg) -> NewTransaction {
        NewTransaction {
            category: category.to_string(),
            subcategory: subcategory.to_string(),
            kind: CategoryKind::Flow,
            description: description.to_string(),
            status: TxnStatus::Ok,
            source: "manual".to_string(),
            legs: vec![leg],
        }
    }

    /// Money moved between own accounts.
    pub fn transfer(description: &str, legs: Vec<NewLeg>) -> NewTransaction {
        NewTransaction {
            category: "Transfer".to_string(),
            subcategory: "Internal".to_string(),
            kind: CategoryKind::Transfer,
            description: description.to_string(),
            status: TxnStatus::Ok,
            source: "manual".to_string(),
            legs,
        }
    }
}

/// A leg converted and checked, ready to insert.
pub(crate) struct CheckedLeg {
    pub account_id: i64,
    pub asset: String,
    pub date: NaiveDate,
    pub qty: i64,
    pub import_ref: Option<String>,
}

impl Db {
    /// Validate and insert a transaction. Returns its id.
    pub fn add_transaction(&mut self, txn: &NewTransaction) -> Result<i64> {
        let legs = self.check_legs(&txn.legs)?;
        check_kind_rules(txn.kind, txn.status, &legs)?;
        self.check_oversell(txn, None)?;
        let mut refs = BTreeSet::new();
        for import_ref in legs.iter().filter_map(|l| l.import_ref.as_ref()) {
            if !refs.insert(import_ref) || self.leg_by_import_ref(import_ref)?.is_some() {
                return Err(Error::Duplicate(import_ref.clone()));
            }
        }

        let tx = self.conn.transaction()?;
        let txn_id = insert_transaction(&tx, txn, &legs)?;
        tx.commit()?;
        Ok(txn_id)
    }

    /// Load a transaction with its legs.
    pub fn transaction(&self, id: i64) -> Result<Transaction> {
        let head = self
            .conn
            .query_row(
                "SELECT c.category, c.subcategory, c.kind, t.description, t.status, t.source
                 FROM transactions t JOIN categories c ON c.id = t.category_id WHERE t.id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("transaction {id}")))?;
        let legs = self.legs_of(id)?;
        Ok(Transaction {
            id,
            category: head.0,
            subcategory: head.1,
            kind: CategoryKind::from_str(&head.2)?,
            description: head.3,
            status: TxnStatus::from_str(&head.4)?,
            source: head.5,
            legs,
        })
    }

    pub(crate) fn legs_of(&self, txn_id: i64) -> Result<Vec<Leg>> {
        let mut stmt = self.conn.prepare(
            "SELECT l.id, a.name, l.asset, l.date, l.qty, s.unit, l.source_ref, l.import_ref
             FROM legs l JOIN accounts a ON a.id = l.account_id JOIN assets s ON s.code = l.asset
             WHERE l.transaction_id = ?1 ORDER BY l.id",
        )?;
        let rows = stmt.query_map([txn_id], |r| {
            Ok(Leg {
                id: r.get(0)?,
                transaction_id: txn_id,
                account: r.get(1)?,
                asset: r.get(2)?,
                date: r.get(3)?,
                qty: Amount::new(r.get(4)?, r.get(5)?),
                source_ref: r.get(6)?,
                import_ref: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The leg imported from a bank row, if any: (transaction id, leg id).
    pub fn leg_by_import_ref(&self, import_ref: &str) -> Result<Option<(i64, i64)>> {
        Ok(self
            .conn
            .query_row("SELECT transaction_id, id FROM legs WHERE import_ref = ?1", [import_ref], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
    }

    /// Delete a transaction and its legs (refused in closed years).
    pub fn delete_transaction(&mut self, id: i64) -> Result<()> {
        let txn = self.transaction(id)?;
        for leg in &txn.legs {
            if self.is_year_closed(leg.date.year())? {
                return Err(Error::YearClosed(leg.date.year()));
            }
        }
        let year = txn.date().map(|d| d.year()).unwrap_or_default();
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM legs WHERE transaction_id = ?1", [id]).map_err(|e| map_sql(e, year))?;
        tx.execute("DELETE FROM transactions WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Replace a transaction's category, description, status and legs, keeping its id and source.
    /// Legs are updated in place by position (so a leg keeps its id and `source_ref`); extra old
    /// legs are deleted, extra new ones inserted. Import keys come from the new legs. Refused if an
    /// old or a new leg is in a closed year.
    pub fn update_transaction(&mut self, id: i64, txn: &NewTransaction) -> Result<()> {
        let old = self.transaction(id)?;
        for leg in &old.legs {
            if self.is_year_closed(leg.date.year())? {
                return Err(Error::YearClosed(leg.date.year()));
            }
        }
        let legs = self.check_legs(&txn.legs)?;
        check_kind_rules(txn.kind, txn.status, &legs)?;
        self.check_oversell(txn, Some(&old))?;
        let mut refs = BTreeSet::new();
        for import_ref in legs.iter().filter_map(|l| l.import_ref.as_ref()) {
            let elsewhere = matches!(self.leg_by_import_ref(import_ref)?, Some((owner, _)) if owner != id);
            if !refs.insert(import_ref) || elsewhere {
                return Err(Error::Duplicate(import_ref.clone()));
            }
        }

        let tx = self.conn.transaction()?;
        for leg in &legs {
            ensure_open_year(&tx, leg.date.year())?;
        }
        let category_id = category_id(&tx, &txn.category, &txn.subcategory, txn.kind)?;
        tx.execute(
            "UPDATE transactions SET category_id = ?1, description = ?2, status = ?3 WHERE id = ?4",
            params![category_id, txn.description, txn.status.as_str(), id],
        )?;
        // clear keys first so moving a key between legs of this transaction cannot collide
        tx.execute("UPDATE legs SET import_ref = NULL WHERE transaction_id = ?1", [id])?;
        for (i, leg) in legs.iter().enumerate() {
            match old.legs.get(i) {
                Some(o) => {
                    tx.execute(
                        "UPDATE legs SET account_id = ?1, asset = ?2, date = ?3, qty = ?4, import_ref = ?5 WHERE id = ?6",
                        params![leg.account_id, leg.asset, leg.date, leg.qty, leg.import_ref, o.id],
                    )
                    .map_err(|e| map_sql(e, leg.date.year()))?;
                }
                None => insert_legs(&tx, id, std::slice::from_ref(leg))?,
            }
        }
        for o in old.legs.iter().skip(legs.len()) {
            tx.execute("DELETE FROM legs WHERE id = ?1", [o.id]).map_err(|e| map_sql(e, o.date.year()))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Change category/subcategory (same kind). Refused in closed years.
    pub fn update_category(&mut self, id: i64, category: &str, subcategory: &str) -> Result<()> {
        let txn = self.transaction(id)?;
        for leg in &txn.legs {
            if self.is_year_closed(leg.date.year())? {
                return Err(Error::YearClosed(leg.date.year()));
            }
        }
        let tx = self.conn.transaction()?;
        let category_id = category_id(&tx, category, subcategory, txn.kind)?;
        tx.execute("UPDATE transactions SET category_id = ?1 WHERE id = ?2", params![category_id, id])?;
        tx.commit()?;
        Ok(())
    }

    /// All categories: (category, subcategory, kind).
    pub fn categories(&self) -> Result<Vec<(String, String, CategoryKind)>> {
        let mut stmt = self.conn.prepare("SELECT category, subcategory, kind FROM categories ORDER BY category, subcategory")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (c, s, k) = row?;
            out.push((c, s, CategoryKind::from_str(&k)?));
        }
        Ok(out)
    }

    /// A trade cannot sell more units than the account holds on its date (`replacing`: the
    /// transaction being edited, whose own legs do not count).
    fn check_oversell(&self, txn: &NewTransaction, replacing: Option<&Transaction>) -> Result<()> {
        if txn.kind != CategoryKind::Trade {
            return Ok(());
        }
        for leg in txn.legs.iter().filter(|l| l.asset != "EUR" && l.qty < rust_decimal::Decimal::ZERO) {
            let mut held = self.balance(&leg.account, &leg.asset, leg.date)?;
            for own in replacing.iter().flat_map(|t| t.legs.iter()) {
                if own.account == leg.account && own.asset == leg.asset && own.date <= leg.date {
                    held.minor -= own.qty.minor;
                }
            }
            let sold = Amount::from_decimal(-leg.qty, held.unit)?;
            if sold.minor > held.minor {
                return Err(Error::Invalid(format!(
                    "{} holds {} {} on {}: cannot sell {}",
                    leg.account,
                    held,
                    leg.asset,
                    leg.date.format("%d/%m/%Y"),
                    sold
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn check_legs(&self, legs: &[NewLeg]) -> Result<Vec<CheckedLeg>> {
        if legs.is_empty() {
            return Err(Error::Invalid("a transaction needs at least one leg".to_string()));
        }
        let mut out = Vec::new();
        for leg in legs {
            let account_id = self.account_id(&leg.account)?;
            let unit = self.unit(&leg.asset)?;
            let qty = Amount::from_decimal(leg.qty, unit)?;
            if self.is_year_closed(leg.date.year())? {
                return Err(Error::YearClosed(leg.date.year()));
            }
            out.push(CheckedLeg {
                account_id,
                asset: leg.asset.clone(),
                date: leg.date,
                qty: qty.minor,
                import_ref: leg.import_ref.clone(),
            });
        }
        Ok(out)
    }
}

/// Transfers with status ok must sum to 0 per asset over at least two accounts.
pub(crate) fn check_kind_rules(kind: CategoryKind, status: TxnStatus, legs: &[CheckedLeg]) -> Result<()> {
    if kind == CategoryKind::Transfer && status == TxnStatus::Ok {
        let mut sums: BTreeMap<&str, i64> = BTreeMap::new();
        for leg in legs {
            *sums.entry(leg.asset.as_str()).or_default() += leg.qty;
        }
        if let Some((asset, sum)) = sums.iter().find(|(_, s)| **s != 0) {
            return Err(Error::Invalid(format!("transfer legs do not sum to 0 for {asset} (sum {sum} minor units)")));
        }
        let accounts: BTreeSet<i64> = legs.iter().map(|l| l.account_id).collect();
        if accounts.len() < 2 {
            return Err(Error::Invalid("a transfer needs at least two different accounts".to_string()));
        }
    }
    Ok(())
}

/// Writes of `add_transaction` (callers validate with `check_legs`/`check_kind_rules`).
pub(crate) fn insert_transaction(conn: &Connection, txn: &NewTransaction, legs: &[CheckedLeg]) -> Result<i64> {
    for leg in legs {
        ensure_open_year(conn, leg.date.year())?;
    }
    let category_id = category_id(conn, &txn.category, &txn.subcategory, txn.kind)?;
    conn.execute(
        "INSERT INTO transactions(category_id, description, status, source) VALUES (?1, ?2, ?3, ?4)",
        params![category_id, txn.description, txn.status.as_str(), txn.source],
    )?;
    let txn_id = conn.last_insert_rowid();
    insert_legs(conn, txn_id, legs)?;
    Ok(txn_id)
}

pub(crate) fn insert_legs(conn: &Connection, txn_id: i64, legs: &[CheckedLeg]) -> Result<()> {
    for leg in legs {
        conn.execute(
            "INSERT INTO legs(transaction_id, account_id, asset, date, qty, source_ref, import_ref) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
            params![txn_id, leg.account_id, leg.asset, leg.date, leg.qty, leg.import_ref],
        )
        .map_err(|e| map_sql(e, leg.date.year()))?;
    }
    Ok(())
}

/// Create the year row on first use; refuse closed years.
pub(crate) fn ensure_open_year(conn: &Connection, year: i32) -> Result<()> {
    conn.execute("INSERT OR IGNORE INTO years(year, closed) VALUES (?1, 0)", [year])?;
    let closed: i64 = conn.query_row("SELECT closed FROM years WHERE year = ?1", [year], |r| r.get(0))?;
    if closed == 1 {
        return Err(Error::YearClosed(year));
    }
    Ok(())
}

/// Get or create a category; a category is bound to one kind.
pub(crate) fn category_id(conn: &Connection, category: &str, subcategory: &str, kind: CategoryKind) -> Result<i64> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, kind FROM categories WHERE category = ?1 AND subcategory = ?2",
            [category, subcategory],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match existing {
        Some((id, existing_kind)) if existing_kind == kind.as_str() => Ok(id),
        Some((_, existing_kind)) => Err(Error::Invalid(format!(
            "category {category}/{subcategory} is of kind {existing_kind}, not {kind}"
        ))),
        None => {
            conn.execute(
                "INSERT INTO categories(category, subcategory, kind) VALUES (?1, ?2, ?3)",
                params![category, subcategory, kind.as_str()],
            )?;
            Ok(conn.last_insert_rowid())
        }
    }
}
