//! Readable per-year CSV export (archive, diffs, spreadsheets).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::model::Amount;
use crate::{Db, Result};

impl Db {
    /// Write `<dir>/<year>/legs.csv` (one row per leg, with its transaction) and
    /// `<dir>/<year>/checkpoint.csv` (if the year has one). Returns the files written.
    pub fn export_year(&self, year: i32, dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
        let out_dir = dir.as_ref().join(year.to_string());
        std::fs::create_dir_all(&out_dir)?;
        let mut written = Vec::new();

        let mut csv = String::from("transaction_id,date,account,asset,qty,category,subcategory,kind,status,description,source_ref\n");
        let mut stmt = self.conn.prepare(
            "SELECT t.id, l.date, a.name, l.asset, l.qty, s.unit, c.category, c.subcategory, c.kind, t.status,
                    t.description, COALESCE(l.source_ref, '')
             FROM legs l
             JOIN transactions t ON t.id = l.transaction_id
             JOIN categories c   ON c.id = t.category_id
             JOIN accounts a     ON a.id = l.account_id
             JOIN assets s       ON s.code = l.asset
             WHERE substr(l.date, 1, 4) = ?1
             ORDER BY l.date, t.id, l.id",
        )?;
        let mut rows = stmt.query([year.to_string()])?;
        while let Some(r) = rows.next()? {
            let qty = Amount::new(r.get(4)?, r.get(5)?);
            let fields: [String; 11] = [
                r.get::<_, i64>(0)?.to_string(),
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                qty.to_string(),
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ];
            push_row(&mut csv, &fields);
        }
        let legs_path = out_dir.join("legs.csv");
        std::fs::write(&legs_path, csv)?;
        written.push(legs_path);

        let checkpoint = self.checkpoint(year)?;
        if !checkpoint.is_empty() {
            let mut csv = String::from("year,account,asset,qty\n");
            for b in checkpoint {
                push_row(&mut csv, &[year.to_string(), b.account, b.asset, b.qty.to_string()]);
            }
            let path = out_dir.join("checkpoint.csv");
            std::fs::write(&path, csv)?;
            written.push(path);
        }
        Ok(written)
    }
}

fn push_row(csv: &mut String, fields: &[String]) {
    let line: Vec<String> = fields.iter().map(|f| quote(f)).collect();
    let _ = writeln!(csv, "{}", line.join(","));
}

fn quote(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}
