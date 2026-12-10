//! Bank CSV import. A bank parser (e.g. `hype`) turns the export into `BankRow`s; an
//! `ImportProfile` (TOML mapping file) maps rows to categories or transfers; `plan_import` decides
//! per row what would happen; `apply_import` writes the plan in one SQLite transaction.
//!
//! Duplicates: every row has a stable key (`BankRow::key`) stored on the leg it creates, so
//! importing an overlapping export again changes nothing. Rows already entered by hand are found
//! by account + amount within `match_window_days` and adopt the key instead of being inserted.

pub mod hype;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, NaiveDate};
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::ledger::{check_kind_rules, insert_transaction, NewTransaction};
use crate::model::{Amount, CategoryKind, NewLeg, TxnStatus};
use crate::transfers::link_in;
use crate::{Db, Error, Result};

/// Category used for rows no rule matches (balances stay correct; recategorize later).
pub const UNCATEGORIZED: &str = "Uncategorized";

/// One movement of a bank export, independent of the bank's format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankRow {
    /// Line in the source file (for messages).
    pub line: usize,
    /// Operation date (when you paid).
    pub date: NaiveDate,
    /// Booking date; None while the movement is pending.
    pub booked: Option<NaiveDate>,
    /// Bank's own type, e.g. "Pagamento", "Bonifico ordinario".
    pub kind: String,
    /// Counterparty, e.g. "Bennet".
    pub name: String,
    pub description: String,
    pub amount: Decimal,
    /// Stable key of the row: "<bank>|date|kind|name|description|amount|n".
    pub key: String,
}

impl BankRow {
    pub fn is_pending(&self) -> bool {
        self.booked.is_none()
    }

    /// Description stored on the transaction: "Name — DESCRIPTION", without repeating the name.
    pub fn display_description(&self) -> String {
        let name = self.name.trim();
        let description = self.description.trim();
        if name.is_empty() {
            description.to_string()
        } else if description.to_lowercase().starts_with(&name.to_lowercase()) || description.is_empty() {
            if description.is_empty() { name.to_string() } else { description.to_string() }
        } else {
            format!("{name} — {description}")
        }
    }
}

// ---------------------------------------------------------------------------- profile (TOML)

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    In,
    Out,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleSpec {
    kind: Option<String>,
    name: Option<String>,
    description: Option<String>,
    direction: Option<Direction>,
    category: Option<String>,
    subcategory: Option<String>,
    transfer: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileSpec {
    account: String,
    #[serde(default = "default_window")]
    match_window_days: i64,
    #[serde(default)]
    include_pending: bool,
    #[serde(default, rename = "rule")]
    rules: Vec<RuleSpec>,
}

fn default_window() -> i64 {
    3
}

/// What a rule assigns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Category { category: String, subcategory: String },
    /// Money moved to/from another own account.
    Transfer { account: String },
}

#[derive(Debug, Clone)]
pub struct Rule {
    kind: Option<Regex>,
    name: Option<Regex>,
    description: Option<Regex>,
    direction: Option<Direction>,
    pub target: Target,
}

impl Rule {
    pub fn matches(&self, row: &BankRow) -> bool {
        let direction = if row.amount < Decimal::ZERO { Direction::Out } else { Direction::In };
        self.kind.as_ref().is_none_or(|r| r.is_match(&row.kind))
            && self.name.as_ref().is_none_or(|r| r.is_match(&row.name))
            && self.description.as_ref().is_none_or(|r| r.is_match(&row.description))
            && self.direction.is_none_or(|d| d == direction)
    }
}

/// A bank's mapping file (`~/.config/budgetbash/imports/<bank>.toml`).
#[derive(Debug, Clone)]
pub struct ImportProfile {
    pub name: String,
    pub account: String,
    pub match_window_days: i64,
    pub include_pending: bool,
    pub rules: Vec<Rule>,
}

impl ImportProfile {
    /// `$XDG_CONFIG_HOME/budgetbash/imports/<name>.toml` (~/.config/...).
    pub fn default_path(name: &str) -> PathBuf {
        let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
        config_home.join("budgetbash").join("imports").join(format!("{name}.toml"))
    }

    pub fn load(name: &str, path: &Path) -> Result<ImportProfile> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::NotFound(format!("import profile {}: {e}", path.display())))?;
        ImportProfile::parse(name, &text).map_err(|e| Error::Invalid(format!("{}: {e}", path.display())))
    }

    /// Patterns are case-insensitive regular expressions; the first matching rule wins.
    pub fn parse(name: &str, text: &str) -> Result<ImportProfile> {
        let spec: ProfileSpec = toml::from_str(text).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut rules = Vec::new();
        for (i, r) in spec.rules.into_iter().enumerate() {
            let n = i + 1;
            let compile = |p: &Option<String>| -> Result<Option<Regex>> {
                p.as_ref()
                    .map(|p| Regex::new(&format!("(?i){p}")).map_err(|e| Error::Invalid(format!("rule {n}: {e}"))))
                    .transpose()
            };
            let target = match (r.transfer, r.category, r.subcategory) {
                (Some(account), None, None) => Target::Transfer { account },
                (None, Some(category), Some(subcategory)) => Target::Category { category, subcategory },
                _ => {
                    return Err(Error::Invalid(format!(
                        "rule {n}: set either `transfer` or both `category` and `subcategory`"
                    )))
                }
            };
            if r.kind.is_none() && r.name.is_none() && r.description.is_none() {
                return Err(Error::Invalid(format!("rule {n}: needs at least one of kind, name, description")));
            }
            rules.push(Rule {
                kind: compile(&r.kind)?,
                name: compile(&r.name)?,
                description: compile(&r.description)?,
                direction: r.direction,
                target,
            });
        }
        Ok(ImportProfile {
            name: name.to_string(),
            account: spec.account,
            match_window_days: spec.match_window_days,
            include_pending: spec.include_pending,
            rules,
        })
    }

    /// Index and target of the first matching rule.
    pub fn classify(&self, row: &BankRow) -> Option<(usize, &Target)> {
        self.rules.iter().enumerate().find(|(_, r)| r.matches(row)).map(|(i, r)| (i, &r.target))
    }
}

// ---------------------------------------------------------------------------- plan

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// The row's key is already stored.
    AlreadyImported { transaction_id: i64 },
    /// A hand-entered leg (no key) with the same amount on the account, close in date.
    MatchesExisting { transaction_id: i64, leg_id: i64, date: NaiveDate, description: String },
    /// Will be inserted. `rule` is None for unmapped rows (Uncategorized).
    New { target: Option<Target>, rule: Option<usize> },
    /// Not imported (pending, closed year).
    Skip { reason: String },
}

#[derive(Debug, Clone)]
pub struct PlannedRow {
    pub row: BankRow,
    pub action: Action,
}

#[derive(Debug, Clone)]
pub struct ImportPlan {
    pub profile: String,
    pub account: String,
    pub match_window_days: i64,
    pub rows: Vec<PlannedRow>,
}

impl ImportPlan {
    pub fn count(&self, pred: impl Fn(&Action) -> bool) -> usize {
        self.rows.iter().filter(|r| pred(&r.action)).count()
    }

    pub fn unmapped(&self) -> Vec<&BankRow> {
        self.rows
            .iter()
            .filter(|r| matches!(r.action, Action::New { target: None, .. }))
            .map(|r| &r.row)
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportResult {
    pub inserted: usize,
    pub adopted: usize,
    pub unmapped: usize,
    /// New transfer legs linked to their other side.
    pub linked: usize,
    /// New transfer legs still waiting for the other side.
    pub unmatched_transfers: usize,
}

impl Db {
    /// Decide what importing `rows` would do. Reads only.
    pub fn plan_import(&self, profile: &ImportProfile, rows: &[BankRow]) -> Result<ImportPlan> {
        self.account_id(&profile.account)?;
        for rule in &profile.rules {
            if let Target::Transfer { account } = &rule.target {
                self.account_id(account)?;
            }
        }
        let mut sorted: Vec<&BankRow> = rows.iter().collect();
        sorted.sort_by_key(|r| (r.date, r.line));
        let mut seen_keys = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let unit = self.unit("EUR")?;
        let mut planned = Vec::new();
        for row in sorted {
            if !seen_keys.insert(row.key.clone()) {
                continue; // same row in two overlapping files
            }
            let action = if row.is_pending() && !profile.include_pending {
                Action::Skip { reason: "pending (no booking date yet)".to_string() }
            } else if self.is_year_closed(row.date.year())? {
                Action::Skip { reason: format!("year {} is closed", row.date.year()) }
            } else if let Some((transaction_id, _)) = self.leg_by_import_ref(&row.key)? {
                Action::AlreadyImported { transaction_id }
            } else {
                let minor = Amount::from_decimal(row.amount, unit)?.minor;
                match self.find_manual_leg(&profile.account, minor, row.date, profile.match_window_days, &claimed)? {
                    Some((transaction_id, leg_id, date, description)) => {
                        claimed.insert(leg_id);
                        Action::MatchesExisting { transaction_id, leg_id, date, description }
                    }
                    None => match profile.classify(row) {
                        Some((i, target)) => Action::New { target: Some(target.clone()), rule: Some(i) },
                        None => Action::New { target: None, rule: None },
                    },
                }
            };
            planned.push(PlannedRow { row: row.clone(), action });
        }
        Ok(ImportPlan {
            profile: profile.name.clone(),
            account: profile.account.clone(),
            match_window_days: profile.match_window_days,
            rows: planned,
        })
    }

    /// Nearest hand-entered EUR leg (no import key) on `account` with this amount.
    fn find_manual_leg(
        &self,
        account: &str,
        minor: i64,
        date: NaiveDate,
        window: i64,
        claimed: &BTreeSet<i64>,
    ) -> Result<Option<(i64, i64, NaiveDate, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT l.transaction_id, l.id, l.date, t.description
             FROM legs l JOIN accounts a ON a.id = l.account_id JOIN transactions t ON t.id = l.transaction_id
             WHERE a.name = ?1 AND l.asset = 'EUR' AND l.qty = ?2 AND l.import_ref IS NULL
               AND abs(julianday(l.date) - julianday(?3)) <= ?4
             ORDER BY abs(julianday(l.date) - julianday(?3)), l.id",
        )?;
        let rows = stmt.query_map(params![account, minor, date, window], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, NaiveDate>(2)?, r.get::<_, String>(3)?))
        })?;
        for row in rows {
            let row = row?;
            if !claimed.contains(&row.1) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }

    /// Write a plan in one SQLite transaction: insert new rows, store keys on matched hand-entered
    /// legs, and link new transfer legs to an unmatched other side when exactly one fits.
    pub fn apply_import(&mut self, plan: &ImportPlan) -> Result<ImportResult> {
        let source = format!("import:{}", plan.profile);
        // validate everything before writing
        let mut prepared = Vec::new();
        for p in &plan.rows {
            if let Action::New { target, .. } = &p.action {
                let (txn, counterpart) = new_transaction(&plan.account, &p.row, target.as_ref(), &source);
                let legs = self.check_legs(&txn.legs)?;
                check_kind_rules(txn.kind, txn.status, &legs)?;
                prepared.push((txn, legs, counterpart, p.row.clone()));
            }
        }

        let mut result = ImportResult::default();
        let tx = self.conn.transaction()?;
        for p in &plan.rows {
            if let Action::MatchesExisting { leg_id, date, .. } = &p.action {
                let closed: Option<i64> =
                    tx.query_row("SELECT closed FROM years WHERE year = ?1", [date.year()], |r| r.get(0)).optional()?;
                if closed != Some(1) {
                    tx.execute("UPDATE legs SET import_ref = ?1 WHERE id = ?2 AND import_ref IS NULL", params![p.row.key, leg_id])?;
                }
                result.adopted += 1;
            }
        }
        let mut linked_ids = BTreeSet::new();
        for (txn, legs, counterpart, row) in &prepared {
            let txn_id = insert_transaction(&tx, txn, legs)?;
            result.inserted += 1;
            if txn.category == UNCATEGORIZED {
                result.unmapped += 1;
            }
            if let Some(other_account) = counterpart {
                // the other side: an unmatched transfer leg with the opposite amount, in an open year
                let minor = legs[0].qty;
                let mut stmt = tx.prepare(
                    "SELECT t.id FROM legs l
                     JOIN transactions t ON t.id = l.transaction_id
                     JOIN categories c   ON c.id = t.category_id
                     JOIN accounts a     ON a.id = l.account_id
                     LEFT JOIN years y   ON y.year = CAST(substr(l.date, 1, 4) AS INTEGER)
                     WHERE t.status = 'unmatched' AND c.kind = 'transfer' AND a.name = ?1
                       AND l.asset = 'EUR' AND l.qty = ?2 AND t.id <> ?3 AND COALESCE(y.closed, 0) = 0
                       AND abs(julianday(l.date) - julianday(?4)) <= ?5
                       AND (SELECT COUNT(*) FROM legs x WHERE x.transaction_id = t.id) = 1
                     ORDER BY abs(julianday(l.date) - julianday(?4)), l.id",
                )?;
                let candidates: Vec<i64> = stmt
                    .query_map(params![other_account, -minor, txn_id, row.date, plan.match_window_days], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                drop(stmt);
                match candidates.iter().find(|id| !linked_ids.contains(*id)) {
                    Some(other) => {
                        linked_ids.insert(*other);
                        link_in(&tx, &[*other, txn_id], &row.display_description(), &source)?;
                        result.linked += 1;
                    }
                    None => result.unmatched_transfers += 1,
                }
            }
        }
        tx.commit()?;
        Ok(result)
    }

    /// What `bb import … --apply` and the interface do: back up the database into
    /// `<db dir>/backups/`, apply the plan, then archive the imported files.
    pub fn apply_import_with_backup(&mut self, plan: &ImportPlan, files: &[PathBuf]) -> Result<AppliedImport> {
        let backup = self.backup(self.path().parent().map(|p| p.join("backups")).unwrap_or_else(|| PathBuf::from("backups")))?;
        let result = self.apply_import(plan)?;
        let mut archived = Vec::new();
        for file in files {
            archived.push(self.archive_import_file(&plan.profile, file)?);
        }
        Ok(AppliedImport { backup, result, archived })
    }

    /// Keep a copy of an imported file: `<db dir>/imports/<profile>/<timestamp>-<file name>`.
    pub fn archive_import_file(&self, profile: &str, file: &Path) -> Result<PathBuf> {
        let dir = self.path().parent().unwrap_or(Path::new(".")).join("imports").join(profile);
        std::fs::create_dir_all(&dir)?;
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("import.csv");
        let target = dir.join(format!("{}-{name}", Local::now().format("%Y%m%d-%H%M%S")));
        std::fs::copy(file, &target)?;
        Ok(target)
    }
}

/// Result of `apply_import_with_backup`.
#[derive(Debug, Clone)]
pub struct AppliedImport {
    pub backup: PathBuf,
    pub result: ImportResult,
    pub archived: Vec<PathBuf>,
}

/// The transaction a new row becomes, and the other account for transfers.
fn new_transaction(account: &str, row: &BankRow, target: Option<&Target>, source: &str) -> (NewTransaction, Option<String>) {
    let mut leg = NewLeg::new(account, "EUR", row.date, row.amount);
    leg.import_ref = Some(row.key.clone());
    let description = row.display_description();
    match target {
        Some(Target::Transfer { account: other }) => {
            let label = if row.amount < Decimal::ZERO { format!("To{other}") } else { format!("From{other}") };
            (
                NewTransaction {
                    category: "Transfer".to_string(),
                    subcategory: label,
                    kind: CategoryKind::Transfer,
                    description,
                    status: TxnStatus::Unmatched,
                    source: source.to_string(),
                    legs: vec![leg],
                },
                Some(other.clone()),
            )
        }
        Some(Target::Category { category, subcategory }) => {
            let mut txn = NewTransaction::flow(category, subcategory, &description, leg);
            txn.source = source.to_string();
            (txn, None)
        }
        None => {
            let mut txn = NewTransaction::flow(UNCATEGORIZED, UNCATEGORIZED, &description, leg);
            txn.source = source.to_string();
            (txn, None)
        }
    }
}
