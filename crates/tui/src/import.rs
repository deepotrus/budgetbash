//! Import of bank CSV files from the interface (key `i`): choose a file, review the dry run,
//! apply. The work is the core's (`plan_import`, `apply_import_with_backup`), as in `bb import`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use budgetbash_core::importer::{hype, Action, ImportPlan, PlannedRow, Target};
use chrono::{DateTime, Local, NaiveDate};

use crate::app::Picker;

/// Banks with an importer; the profile name is also the parser name.
pub const BANK: &str = "hype";

/// A `.csv` file offered for import.
#[derive(Debug, Clone)]
pub struct CsvFile {
    pub path: PathBuf,
    pub name: String,
    pub modified: Option<NaiveDate>,
    /// Rows, first and last date when the file is a Hype export; why not otherwise.
    pub info: Result<(usize, NaiveDate, NaiveDate), String>,
}

impl CsvFile {
    pub fn inspect(path: &Path) -> CsvFile {
        let meta = std::fs::metadata(path).ok();
        let modified = meta.and_then(|m| m.modified().ok()).map(|t| DateTime::<Local>::from(t).date_naive());
        let info = match std::fs::read_to_string(path) {
            Err(e) => Err(format!("cannot read: {e}")),
            Ok(text) => match hype::parse(&text) {
                Err(_) => Err("not a Hype export".to_string()),
                Ok(rows) if rows.is_empty() => Err("Hype export with no rows".to_string()),
                Ok(rows) => {
                    let first = rows.iter().map(|r| r.date).min().unwrap_or_default();
                    let last = rows.iter().map(|r| r.date).max().unwrap_or_default();
                    Ok((rows.len(), first, last))
                }
            },
        };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        CsvFile { path: path.to_path_buf(), name, modified, info }
    }

    pub fn summary(&self) -> String {
        match &self.info {
            Ok((n, first, last)) => format!("Hype · {n} rows · {}–{}", first.format("%d/%m"), last.format("%d/%m/%Y")),
            Err(why) => why.clone(),
        }
    }
}

/// `.csv` files in `dir`, newest first.
pub fn list_csv(dir: &Path) -> Vec<CsvFile> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("csv")))
        .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), p))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    files.into_iter().map(|(_, p)| CsvFile::inspect(&p)).collect()
}

/// Step 1: the file list (typing filters it, or is a path when it starts with `/` or `~`).
pub struct ImportFiles {
    pub dir: PathBuf,
    pub files: Vec<CsvFile>,
    pub picker: Picker,
    pub error: Option<String>,
}

impl ImportFiles {
    pub fn new(dir: &Path) -> ImportFiles {
        let files = list_csv(dir);
        let picker = Picker::new("Import Hype CSV", files.iter().map(|f| f.name.clone()).collect());
        ImportFiles { dir: dir.to_path_buf(), files, picker, error: None }
    }

    /// A typed path, expanded.
    pub fn typed_path(&self) -> Option<PathBuf> {
        let input = self.picker.input.trim();
        if let Some(rest) = input.strip_prefix("~/") {
            Some(PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest))
        } else if input.starts_with('/') {
            Some(PathBuf::from(input))
        } else {
            None
        }
    }

    /// The files shown, in order.
    pub fn shown(&self) -> Vec<&CsvFile> {
        if self.typed_path().is_some() {
            return Vec::new();
        }
        self.picker.matches().into_iter().filter_map(|name| self.files.iter().find(|f| f.name == *name)).collect()
    }

    /// The file to import, or why it cannot be imported.
    pub fn chosen(&self) -> Result<PathBuf, String> {
        if let Some(path) = self.typed_path() {
            return match CsvFile::inspect(&path).info {
                Ok(_) => Ok(path),
                Err(why) => Err(format!("{}: {why}", path.display())),
            };
        }
        let file = self.shown().get(self.picker.selected).copied().ok_or_else(|| format!("no .csv file in {}", self.dir.display()))?;
        match &file.info {
            Ok(_) => Ok(file.path.clone()),
            Err(why) => Err(format!("{}: {why}", file.name)),
        }
    }
}

/// Step 2: the dry run, before anything is written.
pub struct ImportReview {
    pub plan: ImportPlan,
    pub files: Vec<PathBuf>,
    pub profile_path: PathBuf,
    pub scroll: usize,
    pub error: Option<String>,
}

impl ImportReview {
    pub fn count(&self, pred: impl Fn(&Action) -> bool) -> usize {
        self.plan.count(pred)
    }

    /// New rows or keys for hand-entered rows: something to write.
    pub fn writes_anything(&self) -> bool {
        self.count(|a| matches!(a, Action::New { .. } | Action::MatchesExisting { .. })) > 0
    }

    pub fn summary(&self) -> String {
        format!(
            "{} new ({} uncategorized) · {} match a hand-entered row · {} already imported · {} skipped",
            self.count(|a| matches!(a, Action::New { .. })),
            self.plan.unmapped().len(),
            self.count(|a| matches!(a, Action::MatchesExisting { .. })),
            self.count(|a| matches!(a, Action::AlreadyImported { .. })),
            self.count(|a| matches!(a, Action::Skip { .. })),
        )
    }
}

/// What happens to a row, as `bb import` prints it.
pub fn action_label(p: &PlannedRow) -> String {
    match &p.action {
        Action::New { target: Some(Target::Category { category, subcategory }), .. } => format!("NEW → {category}/{subcategory}"),
        Action::New { target: Some(Target::Transfer { account }), .. } => {
            if p.row.amount.is_sign_negative() {
                format!("NEW → transfer to {account}")
            } else {
                format!("NEW → transfer from {account}")
            }
        }
        Action::New { target: None, .. } => "UNMAPPED → Uncategorized".to_string(),
        Action::MatchesExisting { date, .. } => format!("EXISTING = hand-entered row of {}", date.format("%d/%m")),
        Action::AlreadyImported { .. } => "IMPORTED (already)".to_string(),
        Action::Skip { reason } => format!("SKIP {reason}"),
    }
}
