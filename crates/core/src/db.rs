use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::Local;
use rusqlite::{params, Connection, OptionalExtension};

use crate::model::{Account, AccountKind, Asset, AssetKind};
use crate::{Error, Result};

/// The schema shared with the Python migration (migrate/csv_to_sqlite.py).
pub const SCHEMA_SQL: &str = include_str!("../../../schema/schema.sql");
pub const SCHEMA_VERSION: &str = "2";

pub struct Db {
    pub(crate) conn: Connection,
    path: PathBuf,
}

impl Db {
    /// `$BUDGETBASH_DB`, otherwise `$XDG_DATA_HOME/budgetbash/budget.db`
    /// (`~/.local/share/budgetbash/budget.db`).
    pub fn default_path() -> PathBuf {
        if let Some(path) = std::env::var_os("BUDGETBASH_DB") {
            return PathBuf::from(path);
        }
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
                home.join(".local").join("share")
            });
        data_home.join("budgetbash").join("budget.db")
    }

    /// Open an existing database and check its schema version. Older versions are upgraded in
    /// place after a backup into `<db dir>/backups/`.
    pub fn open(path: impl AsRef<Path>) -> Result<Db> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(Error::NotFound(format!("database {}", path.display())));
        }
        let conn = Connection::open(path)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let db = Db { conn, path: path.to_path_buf() };
        loop {
            match db.schema_version()?.as_deref() {
                Some(SCHEMA_VERSION) => return Ok(db),
                Some("1") => {
                    let backup_dir = path.parent().unwrap_or(Path::new(".")).join("backups");
                    db.backup(backup_dir)?;
                    db.upgrade_1_to_2()?;
                }
                Some(other) => return Err(Error::SchemaVersion(other.to_string())),
                None => return Err(Error::SchemaVersion("missing".to_string())),
            }
        }
    }

    pub fn schema_version(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |r| r.get(0))
            .optional()?)
    }

    /// Schema 2: the bank-row key moves from transactions to legs, because linking transfers
    /// merges transactions (the per-transaction key would be lost and re-imports would duplicate).
    fn upgrade_1_to_2(&self) -> Result<()> {
        self.conn.execute_batch(
            "BEGIN;
             ALTER TABLE legs ADD COLUMN import_ref TEXT;
             UPDATE legs SET import_ref = (SELECT t.import_ref FROM transactions t WHERE t.id = legs.transaction_id)
               WHERE id IN (SELECT MIN(l.id) FROM legs l JOIN transactions t ON t.id = l.transaction_id
                            WHERE t.import_ref IS NOT NULL GROUP BY t.id);
             UPDATE transactions SET import_ref = NULL;
             CREATE UNIQUE INDEX legs_by_import_ref ON legs(import_ref);
             UPDATE meta SET value = '2' WHERE key = 'schema_version';
             COMMIT;",
        )?;
        Ok(())
    }

    /// Create a new, empty database.
    pub fn create(path: impl AsRef<Path>) -> Result<Db> {
        let path = path.as_ref();
        if path.exists() {
            return Err(Error::Invalid(format!("{} already exists", path.display())));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init(&conn)?;
        Ok(Db { conn, path: path.to_path_buf() })
    }

    /// New empty database in memory (tests, previews).
    pub fn create_in_memory() -> Result<Db> {
        let conn = Connection::open_in_memory()?;
        Self::init(&conn)?;
        Ok(Db { conn, path: PathBuf::from(":memory:") })
    }

    fn init(conn: &Connection) -> Result<()> {
        conn.execute_batch(SCHEMA_SQL)?;
        conn.execute("INSERT INTO meta(key, value) VALUES ('schema_version', ?1)", [SCHEMA_VERSION])?;
        conn.execute(
            "INSERT INTO meta(key, value) VALUES ('created_at', ?1)",
            [Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()],
        )?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read-only access for queries the library does not cover.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Consistent copy of the database into `dir` (`budget-<timestamp>.db`).
    pub fn backup(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let stem = self.path.file_stem().and_then(|s| s.to_str()).unwrap_or("budget");
        let stem = if stem == ":memory:" { "budget" } else { stem };
        let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
        let mut target = dir.join(format!("{stem}-{stamp}.db"));
        let mut n = 1;
        while target.exists() {
            n += 1;
            target = dir.join(format!("{stem}-{stamp}-{n}.db"));
        }
        self.conn.execute("VACUUM INTO ?1", [target.to_string_lossy()])?;
        Ok(target)
    }

    // ---------------------------------------------------------------- accounts and assets

    pub fn add_account(&mut self, name: &str, kind: AccountKind, import_profile: Option<&str>) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO accounts(name, kind, import_profile) VALUES (?1, ?2, ?3)",
            params![name, kind.as_str(), import_profile],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self.conn.prepare("SELECT id, name, kind, import_profile FROM accounts ORDER BY name")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, name, kind, import_profile) = row?;
            out.push(Account { id, name, kind: AccountKind::from_str(&kind)?, import_profile });
        }
        Ok(out)
    }

    pub(crate) fn account_id(&self, name: &str) -> Result<i64> {
        self.conn
            .query_row("SELECT id FROM accounts WHERE name = ?1", [name], |r| r.get(0))
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("account {name:?}")))
    }

    pub fn add_asset(&mut self, code: &str, kind: AssetKind, decimals: u32, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO assets(code, kind, decimals, unit, name) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![code, kind.as_str(), decimals, 10i64.pow(decimals), name],
        )?;
        Ok(())
    }

    pub fn assets(&self) -> Result<Vec<Asset>> {
        let mut stmt = self.conn.prepare("SELECT code, kind, decimals, unit, COALESCE(name, code) FROM assets ORDER BY code")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (code, kind, decimals, unit, name) = row?;
            out.push(Asset { code, kind: AssetKind::from_str(&kind)?, decimals, unit, name });
        }
        Ok(out)
    }

    pub fn asset(&self, code: &str) -> Result<Asset> {
        self.assets()?
            .into_iter()
            .find(|a| a.code == code)
            .ok_or_else(|| Error::NotFound(format!("asset {code:?}")))
    }

    pub(crate) fn unit(&self, asset: &str) -> Result<i64> {
        self.conn
            .query_row("SELECT unit FROM assets WHERE code = ?1", [asset], |r| r.get(0))
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("asset {asset:?}")))
    }

    // ---------------------------------------------------------------- years

    pub fn is_year_closed(&self, year: i32) -> Result<bool> {
        let closed: Option<i64> = self
            .conn
            .query_row("SELECT closed FROM years WHERE year = ?1", [year], |r| r.get(0))
            .optional()?;
        Ok(closed == Some(1))
    }

    pub fn years(&self) -> Result<Vec<(i32, bool)>> {
        let mut stmt = self.conn.prepare("SELECT year, closed FROM years ORDER BY year")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i64>(1)? == 1)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Year of the opening balance (the oldest checkpoint), if any.
    pub fn opening_year(&self) -> Result<Option<i32>> {
        Ok(self.conn.query_row("SELECT MIN(year) FROM checkpoints", [], |r| r.get(0))?)
    }
}

/// Map trigger errors to typed errors.
pub(crate) fn map_sql(err: rusqlite::Error, year: i32) -> Error {
    if err.to_string().contains("year is closed") {
        Error::YearClosed(year)
    } else {
        Error::Sql(err)
    }
}
