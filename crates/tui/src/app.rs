//! Interface state: what is selected, the data shown, and what each key does.
//! Every read and write goes through `budgetbash_core::Db`, so its checks (closed years,
//! balanced transfers, exact amounts) apply to the interface as well.

use std::path::PathBuf;

use budgetbash_core::importer::UNCATEGORIZED;
use budgetbash_core::reports::{
    AssetFilter, CategoryVsAverage, Holding, InvestmentPoint, MonthCashflow, NamedTotal, NetworthPoint, TxnFilter,
};
use budgetbash_core::transfers::{Candidate, UnmatchedLeg};

pub use crate::import::{ImportFiles, ImportReview};
pub use crate::form::{AddKind, CategoryLists, EtfChoice, Field, FormData, TradeContext, TxnForm};
use budgetbash_core::{Amount, AssetKind, CategoryKind, Db, Error, Period, Result, Transaction};
use chrono::{Datelike, NaiveDate};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::widgets::TableState;
use rust_decimal::Decimal;

/// Days either side searched for the other side of a transfer.
pub const LINK_WINDOW_DAYS: i64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Year,
    Month,
    Transactions,
    Accounts,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Year, Tab::Month, Tab::Transactions, Tab::Accounts];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Year => "Year",
            Tab::Month => "Month",
            Tab::Transactions => "Transactions",
            Tab::Accounts => "Accounts",
        }
    }

    fn index(self) -> usize {
        Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------------- tab data

pub struct YearData {
    pub year: i32,
    /// Dec 31 of the year, or today for the current year.
    pub end: NaiveDate,
    /// Net worth at Dec 31 of the previous year and at `end`.
    pub start: NetworthPoint,
    pub end_point: NetworthPoint,
    /// Every month end since the opening balance, plus today.
    pub history: Vec<NetworthPoint>,
    /// Years whose Dec 31 balance was verified against the real accounts.
    pub checkpoints: Vec<NaiveDate>,
    pub cashflow: Vec<MonthCashflow>,
    pub expenses: Vec<NamedTotal>,
    pub subexpenses: Vec<NamedTotal>,
    pub investments: Vec<InvestmentPoint>,
    pub holdings: Vec<Holding>,
    /// Gains realized by sells in the year (assets of the selected filter).
    pub realized: Decimal,
}

impl YearData {
    pub fn total_income(&self) -> Amount {
        self.cashflow.iter().fold(Amount::zero(100), |a, m| a + m.income)
    }
    pub fn total_expense(&self) -> Amount {
        self.cashflow.iter().fold(Amount::zero(100), |a, m| a + m.expense)
    }
    pub fn total_invested(&self) -> Amount {
        self.cashflow.iter().fold(Amount::zero(100), |a, m| a + m.invested)
    }
}

pub struct MonthData {
    pub year: i32,
    pub month: u32,
    pub cashflow: MonthCashflow,
    pub daily: Vec<(NaiveDate, Amount)>,
    pub vs_average: Vec<CategoryVsAverage>,
    pub transactions: Vec<Transaction>,
    /// Last day with data: today in the current month, otherwise the month end.
    pub last_day: NaiveDate,
}

impl MonthData {
    /// Average monthly spending of the previous 12 months.
    pub fn average_total(&self) -> Amount {
        self.vs_average.iter().fold(Amount::zero(100), |a, c| a + c.average)
    }
}

pub struct AccountRow {
    pub account: String,
    pub asset: String,
    pub qty: Amount,
    /// EUR value (None: no price).
    pub value: Option<Decimal>,
}

pub struct AccountsData {
    pub balances: Vec<AccountRow>,
    pub holdings: Vec<Holding>,
    pub networth: NetworthPoint,
    pub unmatched: Vec<UnmatchedLeg>,
    /// Candidates for the selected unmatched leg.
    pub candidates: Vec<Candidate>,
    /// Gains realized by all sells so far.
    pub realized: Decimal,
}

#[derive(Default)]
pub struct TxnView {
    pub by_month: bool,
    pub account: Option<String>,
    pub category: Option<String>,
    pub only_uncategorized: bool,
    pub search: String,
    pub searching: bool,
    pub rows: Vec<Transaction>,
    pub state: TableState,
}

// ---------------------------------------------------------------------------------- dialogs

/// A list filtered by what is typed (all words must appear, any case).
pub struct Picker {
    pub title: String,
    pub input: String,
    pub options: Vec<String>,
    pub selected: usize,
}

impl Picker {
    pub fn new(title: &str, options: Vec<String>) -> Picker {
        Picker { title: title.to_string(), input: String::new(), options, selected: 0 }
    }

    pub fn matches(&self) -> Vec<&String> {
        let words: Vec<String> = self.input.split_whitespace().map(str::to_lowercase).collect();
        self.options.iter().filter(|o| words.iter().all(|w| o.to_lowercase().contains(w))).collect()
    }

    pub fn current(&self) -> Option<String> {
        self.matches().get(self.selected).map(|s| s.to_string())
    }

    /// Typing, moving and Backspace. Returns false for keys the picker does not use.
    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(self.matches().len().saturating_sub(1)),
            KeyCode::Backspace => {
                self.input.pop();
                self.selected = 0;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input.push(c);
                self.selected = 0;
            }
            _ => return false,
        }
        true
    }
}

pub enum Modal {
    Help,
    ConfirmDelete { txn_id: i64, summary: String },
    /// New (`n`) or edit (`e`) a transaction.
    Form(Box<TxnForm>),
    FilterAccount(Picker),
    FilterCategory(Picker),
    /// Import, step 1: choose a CSV file.
    ImportFile(Box<ImportFiles>),
    /// Import, step 2: the dry run; ⏎ applies it.
    ImportPlan(Box<ImportReview>),
    /// Rows: the candidates, then "add the other side on `accounts[account]`" (index = candidates.len()).
    Link { leg: UnmatchedLeg, candidates: Vec<Candidate>, selected: usize, accounts: Vec<String>, account: usize },
}

pub struct Status {
    pub text: String,
    pub error: bool,
}

// ---------------------------------------------------------------------------------- app

pub struct App {
    pub db: Db,
    pub today: NaiveDate,
    pub tab: Tab,
    pub year: i32,
    pub month: u32,
    /// Selectable years (first year after the opening balance .. this year).
    pub years: Vec<i32>,
    pub asset_filters: Vec<(String, AssetFilter)>,
    pub asset_filter: usize,
    pub expense_selected: usize,
    pub year_data: Option<YearData>,
    pub month_data: Option<MonthData>,
    pub txns: TxnView,
    pub accounts_data: Option<AccountsData>,
    pub unmatched_selected: usize,
    pub modal: Option<Modal>,
    pub status: Option<Status>,
    /// Price update requested: run by the main loop after the "updating" message is drawn.
    pub price_update_pending: bool,
    /// Where the import dialog looks for CSV files (~/Downloads).
    pub downloads: PathBuf,
    /// The import rules (~/.config/budgetbash/imports/hype.toml).
    pub import_profile: PathBuf,
    pub quit: bool,
}

impl App {
    pub fn new(db: Db, today: NaiveDate) -> Result<App> {
        let opening = db.opening_year()?;
        let first = db.years()?.into_iter().map(|(y, _)| y).filter(|y| Some(*y) != opening).min().unwrap_or(today.year());
        let years: Vec<i32> = (first.min(today.year())..=today.year()).collect();
        let (year, month) = match db.latest_activity()? {
            Some((y, m)) if (y, m) <= (today.year(), today.month()) => (y, m),
            _ => (today.year(), today.month()),
        };
        let mut asset_filters = vec![
            ("All".to_string(), AssetFilter::All),
            ("ETF".to_string(), AssetFilter::Kind(AssetKind::Etf)),
            ("Crypto".to_string(), AssetFilter::Kind(AssetKind::Crypto)),
        ];
        for asset in db.assets()? {
            if asset.kind != AssetKind::Currency {
                asset_filters.push((asset_label(&asset.code, &asset.name, asset.kind), AssetFilter::Asset(asset.code)));
            }
        }
        let mut app = App {
            db,
            today,
            tab: Tab::Year,
            year,
            month,
            years,
            asset_filters,
            asset_filter: 0,
            expense_selected: 0,
            year_data: None,
            month_data: None,
            txns: TxnView { by_month: true, ..Default::default() },
            accounts_data: None,
            unmatched_selected: 0,
            modal: None,
            status: None,
            price_update_pending: false,
            downloads: PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Downloads"),
            import_profile: budgetbash_core::importer::ImportProfile::default_path(crate::import::BANK),
            quit: false,
        };
        app.reload()?;
        Ok(app)
    }

    /// Reload every tab from the database.
    pub fn reload(&mut self) -> Result<()> {
        self.load_year()?;
        self.load_month()?;
        self.load_txns()?;
        self.load_accounts()?;
        Ok(())
    }

    pub fn load_year(&mut self) -> Result<()> {
        let db = &self.db;
        let year = self.year;
        let end = NaiveDate::from_ymd_opt(year, 12, 31).expect("valid date").min(self.today);
        let prev_end = NaiveDate::from_ymd_opt(year - 1, 12, 31).expect("valid date");
        let first = db.opening_year()?.map(|y| NaiveDate::from_ymd_opt(y, 12, 31).expect("valid date")).unwrap_or(prev_end);
        let mut history = db.networth_monthly(first, self.today)?;
        if history.last().map(|p| p.date) != Some(self.today) {
            history.push(db.networth_at(self.today)?);
        }
        let opening = db.opening_year()?;
        let checkpoints = db
            .years()?
            .into_iter()
            .filter(|(y, closed)| *closed || Some(*y) == opening)
            .map(|(y, _)| NaiveDate::from_ymd_opt(y, 12, 31).expect("valid date"))
            .collect();
        let expenses = db.expenses_by_category(Period::Year(year))?;
        self.expense_selected = self.expense_selected.min(expenses.len().saturating_sub(1));
        let subexpenses = match expenses.get(self.expense_selected) {
            Some(c) => db.expenses_by_subcategory(Period::Year(year), &c.name)?,
            None => Vec::new(),
        };
        let filter = &self.asset_filters[self.asset_filter].1;
        self.year_data = Some(YearData {
            year,
            end,
            start: db.networth_at(prev_end)?,
            end_point: db.networth_at(end)?,
            history,
            checkpoints,
            cashflow: db.cashflow_monthly(year)?,
            expenses,
            subexpenses,
            investments: db.investments_monthly(filter, prev_end, end)?,
            holdings: db.holdings(end, filter)?,
            realized: self.realized(Period::Year(year), filter)?,
        });
        Ok(())
    }

    /// Read a CSV file and plan its import with the profile (nothing is written).
    fn plan_import(&self, path: PathBuf) -> std::result::Result<ImportReview, String> {
        use budgetbash_core::importer::{hype, ImportProfile};
        let profile = ImportProfile::load(crate::import::BANK, &self.import_profile).map_err(|e| e.to_string())?;
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let rows = hype::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let plan = self.db.plan_import(&profile, &rows).map_err(|e| e.to_string())?;
        Ok(ImportReview { plan, files: vec![path], profile_path: self.import_profile.clone(), scroll: 0, error: None })
    }

    /// Sum of realized gains of the sells in `period` for the assets in `filter`.
    fn realized(&self, period: Period, filter: &AssetFilter) -> Result<Decimal> {
        let kinds: std::collections::BTreeMap<String, AssetKind> = self.db.assets()?.into_iter().map(|a| (a.code, a.kind)).collect();
        Ok(self
            .db
            .sales(period)?
            .iter()
            .filter(|s| kinds.get(&s.asset).is_some_and(|k| filter.matches(&s.asset, *k)))
            .map(|s| s.gain)
            .sum())
    }

    pub fn load_month(&mut self) -> Result<()> {
        let (year, month) = (self.year, self.month);
        let month_end = Period::Month(year, month).range().1;
        let cashflow = self.db.cashflow_monthly(year)?.swap_remove((month - 1) as usize);
        self.month_data = Some(MonthData {
            year,
            month,
            cashflow,
            daily: self.db.daily_spend(year, month)?,
            vs_average: self.db.category_vs_average(year, month)?,
            transactions: self.db.transactions(Period::Month(year, month), &TxnFilter::default())?,
            last_day: month_end.min(self.today),
        });
        Ok(())
    }

    pub fn txn_period(&self) -> Period {
        if self.txns.by_month {
            Period::Month(self.year, self.month)
        } else {
            Period::Year(self.year)
        }
    }

    pub fn load_txns(&mut self) -> Result<()> {
        let category = if self.txns.only_uncategorized { Some(UNCATEGORIZED.to_string()) } else { self.txns.category.clone() };
        let filter = TxnFilter { account: self.txns.account.clone(), category, day: None };
        let words: Vec<String> = self.txns.search.split_whitespace().map(str::to_lowercase).collect();
        let rows: Vec<Transaction> = self
            .db
            .transactions(self.txn_period(), &filter)?
            .into_iter()
            .filter(|t| {
                let text = format!("{} {}/{}", t.description, t.category, t.subcategory).to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect();
        let selected = self.txns.state.selected().unwrap_or(0).min(rows.len().saturating_sub(1));
        self.txns.state.select(if rows.is_empty() { None } else { Some(selected) });
        self.txns.rows = rows;
        Ok(())
    }

    pub fn load_accounts(&mut self) -> Result<()> {
        let today = self.today;
        let mut balances = Vec::new();
        for b in self.db.balances_at(today)? {
            if b.qty.is_zero() {
                continue;
            }
            let value = if b.asset == "EUR" {
                Some(b.qty.to_decimal())
            } else {
                self.db.price_at(&b.asset, today)?.map(|(_, close)| b.qty.to_decimal() * close)
            };
            balances.push(AccountRow { account: b.account, asset: b.asset, qty: b.qty, value });
        }
        let unmatched = self.db.unmatched_transfers()?;
        self.unmatched_selected = self.unmatched_selected.min(unmatched.len().saturating_sub(1));
        let candidates = match unmatched.get(self.unmatched_selected) {
            Some(leg) => self.db.transfer_candidates(leg.leg_id, LINK_WINDOW_DAYS)?,
            None => Vec::new(),
        };
        self.accounts_data = Some(AccountsData {
            balances,
            holdings: self.db.holdings(today, &AssetFilter::All)?,
            networth: self.db.networth_at(today)?,
            unmatched,
            candidates,
            realized: self
                .years
                .clone()
                .into_iter()
                .map(|y| self.realized(Period::Year(y), &AssetFilter::All))
                .sum::<Result<Decimal>>()?,
        });
        Ok(())
    }

    pub fn selected_txn(&self) -> Option<&Transaction> {
        self.txns.state.selected().and_then(|i| self.txns.rows.get(i))
    }

    fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status { text: text.into(), error: false });
    }

    fn error(&mut self, err: &Error) {
        self.status = Some(Status { text: err.to_string(), error: true });
    }

    /// Run `f`, show its error in the status line.
    fn attempt(&mut self, f: impl FnOnce(&mut App) -> Result<()>) {
        if let Err(e) = f(self) {
            self.error(&e);
        }
    }

    // ------------------------------------------------------------------------------ keys

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(modal) = self.modal.take() {
            self.modal_key(modal, key);
            return;
        }
        if self.tab == Tab::Transactions && self.txns.searching {
            self.search_key(key);
            return;
        }
        self.status = None;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            KeyCode::Char('i') => self.modal = Some(Modal::ImportFile(Box::new(ImportFiles::new(&self.downloads)))),
            KeyCode::Char(c @ '1'..='4') => self.tab = Tab::ALL[(c as usize) - ('1' as usize)],
            KeyCode::Tab => self.tab = Tab::ALL[(self.tab.index() + 1) % 4],
            KeyCode::BackTab => self.tab = Tab::ALL[(self.tab.index() + 3) % 4],
            KeyCode::Left | KeyCode::Char('h') => self.step_period(-1),
            KeyCode::Right | KeyCode::Char('l') if self.tab != Tab::Accounts => self.step_period(1),
            KeyCode::Char('r') => {
                self.attempt(App::reload);
                if self.status.is_none() {
                    self.info("reloaded");
                }
            }
            _ => match self.tab {
                Tab::Year => self.year_key(key),
                Tab::Month => {}
                Tab::Transactions => self.txns_key(key),
                Tab::Accounts => self.accounts_key(key),
            },
        }
    }

    /// ←/→: the year on the Year tab (and on Transactions by year), otherwise the month.
    fn step_period(&mut self, delta: i32) {
        if self.tab == Tab::Accounts {
            return;
        }
        let by_year = self.tab == Tab::Year || (self.tab == Tab::Transactions && !self.txns.by_month);
        let (min_year, max_year) = (self.years[0], *self.years.last().unwrap_or(&self.today.year()));
        let (mut y, mut m) = (self.year, self.month as i32);
        if by_year {
            y += delta;
        } else {
            m += delta;
            if m < 1 {
                m = 12;
                y -= 1;
            } else if m > 12 {
                m = 1;
                y += 1;
            }
        }
        if y < min_year || y > max_year || (y, m as u32) > (self.today.year(), self.today.month()) {
            if by_year && y == max_year && y <= self.today.year() {
                // year step into the current year: clamp the month to today
                m = self.today.month() as i32;
            } else {
                return;
            }
        }
        self.year = y;
        self.month = m as u32;
        self.attempt(|app| {
            app.load_year()?;
            app.load_month()?;
            app.load_txns()
        });
    }

    fn year_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('a') => {
                self.asset_filter = (self.asset_filter + 1) % self.asset_filters.len();
                self.attempt(App::load_year);
            }
            KeyCode::Char('A') => {
                self.asset_filter = (self.asset_filter + self.asset_filters.len() - 1) % self.asset_filters.len();
                self.attempt(App::load_year);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.expense_selected = self.expense_selected.saturating_sub(1);
                self.attempt(App::load_year);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.expense_selected += 1;
                self.attempt(App::load_year);
            }
            KeyCode::Enter => {
                // open the transactions of the selected category for this year
                if let Some(cat) = self.year_data.as_ref().and_then(|y| y.expenses.get(self.expense_selected)) {
                    self.txns.category = Some(cat.name.clone());
                    self.txns.only_uncategorized = false;
                    self.txns.by_month = false;
                    self.tab = Tab::Transactions;
                    self.attempt(App::load_txns);
                }
            }
            _ => {}
        }
    }

    fn txns_key(&mut self, key: KeyEvent) {
        let n = self.txns.rows.len();
        let sel = self.txns.state.selected().unwrap_or(0);
        let move_to = |app: &mut App, i: usize| {
            if n > 0 {
                app.txns.state.select(Some(i.min(n - 1)));
            }
        };
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => move_to(self, sel.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => move_to(self, sel + 1),
            KeyCode::PageUp => move_to(self, sel.saturating_sub(15)),
            KeyCode::PageDown => move_to(self, sel + 15),
            KeyCode::Home | KeyCode::Char('g') => move_to(self, 0),
            KeyCode::End | KeyCode::Char('G') => move_to(self, n.saturating_sub(1)),
            KeyCode::Char('m') => {
                self.txns.by_month = !self.txns.by_month;
                self.attempt(App::load_txns);
            }
            KeyCode::Char('u') => {
                self.txns.only_uncategorized = !self.txns.only_uncategorized;
                self.attempt(App::load_txns);
            }
            KeyCode::Char('/') => self.txns.searching = true,
            KeyCode::Char('x') => {
                self.txns.account = None;
                self.txns.category = None;
                self.txns.only_uncategorized = false;
                self.txns.search.clear();
                self.attempt(App::load_txns);
            }
            KeyCode::Char('a') => {
                let mut options = vec!["(all accounts)".to_string()];
                self.attempt(|app| {
                    options.extend(app.db.accounts()?.into_iter().map(|a| a.name));
                    Ok(())
                });
                self.modal = Some(Modal::FilterAccount(Picker::new("Filter by account", options)));
            }
            KeyCode::Char('c') => {
                let mut options = vec!["(all categories)".to_string()];
                self.attempt(|app| {
                    let mut names: Vec<String> = app.db.categories()?.into_iter().map(|(c, _, _)| c).collect();
                    names.dedup();
                    options.extend(names);
                    Ok(())
                });
                self.modal = Some(Modal::FilterCategory(Picker::new("Filter by category", options)));
            }
            KeyCode::Char('e') | KeyCode::Enter => self.open_edit_form(),
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(t) = self.selected_txn() {
                    let summary = format!(
                        "#{} {} {}/{} {}",
                        t.id,
                        t.date().map(|d| d.to_string()).unwrap_or_default(),
                        t.category,
                        t.subcategory,
                        crate::fmt::truncate(&t.description, 40)
                    );
                    self.modal = Some(Modal::ConfirmDelete { txn_id: t.id, summary });
                }
            }
            KeyCode::Char('n') => self.open_add_form(),
            _ => {}
        }
    }

    fn search_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.txns.searching = false,
            KeyCode::Esc => {
                self.txns.searching = false;
                self.txns.search.clear();
            }
            KeyCode::Backspace => {
                self.txns.search.pop();
            }
            KeyCode::Char(c) => self.txns.search.push(c),
            _ => return,
        }
        self.txns.state.select(Some(0));
        self.attempt(App::load_txns);
    }

    /// Accounts, brokers, ETFs and category lists for the form; `kind` selects the "same kind" list.
    fn form_data(&mut self, kind: CategoryKind) -> Option<FormData> {
        let mut out = None;
        let since = self.today - chrono::Duration::days(365);
        self.attempt(|app| {
            let accounts: Vec<String> = app.db.accounts()?.into_iter().map(|a| a.name).collect();
            // uses in the last 12 months per category and sign
            let mut stmt = app.db.conn().prepare(
                "SELECT c.category || '/' || c.subcategory, SUM(l.qty < 0), SUM(l.qty > 0), COUNT(*)
                 FROM transactions t JOIN categories c ON c.id = t.category_id JOIN legs l ON l.transaction_id = t.id
                 WHERE l.date >= ?1 GROUP BY c.id",
            )?;
            let uses: Vec<(String, i64, i64, i64)> = stmt
                .query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?;
            let count = |name: &str, which: usize| {
                uses.iter().find(|u| u.0 == name).map(|u| [u.1, u.2, u.3][which]).unwrap_or(0)
            };
            let all = app.db.categories()?;
            let list = |kind: CategoryKind, which: usize| {
                let mut names: Vec<String> = all
                    .iter()
                    .filter(|(c, _, k)| *k == kind && c != UNCATEGORIZED)
                    .map(|(c, s, _)| format!("{c}/{s}"))
                    .collect();
                // most used first, then alphabetical (the list from the database is sorted)
                names.sort_by_key(|n| std::cmp::Reverse(count(n, which)));
                names
            };
            let categories = CategoryLists { expense: list(CategoryKind::Flow, 0), income: list(CategoryKind::Flow, 1), same_kind: list(kind, 2) };
            let all_accounts = app.db.accounts()?;
            let brokers: Vec<usize> =
                all_accounts.iter().enumerate().filter(|(_, a)| a.kind == budgetbash_core::AccountKind::Broker).map(|(i, _)| i).collect();
            let etfs: Vec<EtfChoice> = app
                .db
                .assets()?
                .into_iter()
                .filter(|a| a.kind == AssetKind::Etf)
                .map(|a| EtfChoice { code: a.code, name: a.name })
                .collect();
            // the broker with the most ETF movements
            let etf_broker: Option<String> = app
                .db
                .conn()
                .query_row(
                    "SELECT a.name FROM legs l JOIN accounts a ON a.id = l.account_id JOIN assets s ON s.code = l.asset
                     WHERE s.kind = 'etf' GROUP BY a.name ORDER BY COUNT(*) DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .ok();
            let default_broker = etf_broker.and_then(|n| accounts.iter().position(|a| *a == n)).or(brokers.first().copied());
            out = Some(FormData { accounts, brokers, default_broker, etfs, categories });
            Ok(())
        });
        out.filter(|d| !d.accounts.is_empty())
    }

    /// Cash, units held, average cost and last price for a Buy/Sell form, without the edited
    /// transaction's own legs.
    fn trade_context(&self, form: &TxnForm) -> Option<TradeContext> {
        if !form.kind.is_trade() {
            return None;
        }
        let date = NaiveDate::parse_from_str(form.date.trim(), "%Y-%m-%d").ok()?;
        let etf = form.current_etf()?;
        let account = &form.accounts[form.account];
        let own = |asset: &str| -> Decimal {
            form.editing
                .iter()
                .flat_map(|e| e.legs.iter())
                .filter(|l| l.account == *account && l.asset == asset && l.date <= date)
                .map(|l| l.qty.to_decimal())
                .sum()
        };
        let cash = self.db.balance(account, "EUR", date).ok()?.to_decimal() - own("EUR");
        let held = self.db.balance(account, &etf.code, date).ok()?.to_decimal() - own(&etf.code);
        let avg_cost = self
            .db
            .holdings(date, &AssetFilter::Asset(etf.code.clone()))
            .ok()?
            .into_iter()
            .next()
            .filter(|h| !h.qty.is_zero())
            .map(|h| (h.cost_basis / h.qty.to_decimal()).round_dp(2));
        let price = self.db.price_at(&etf.code, date).ok()?;
        Some(TradeContext { cash, held, avg_cost, price })
    }

    pub fn open_add_form(&mut self) {
        let Some(data) = self.form_data(CategoryKind::Flow) else { return };
        let accounts = data.accounts.clone();
        // default account: the filtered one, else the one with the most movements
        let busiest: Option<String> = self
            .db
            .conn()
            .query_row(
                "SELECT a.name FROM legs l JOIN accounts a ON a.id = l.account_id GROUP BY a.name ORDER BY COUNT(*) DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok();
        let account = self
            .txns
            .account
            .clone()
            .or(busiest)
            .and_then(|a| accounts.iter().position(|x| *x == a))
            .unwrap_or(0);
        let date = if (self.year, self.month) == (self.today.year(), self.today.month()) {
            self.today
        } else {
            Period::Month(self.year, self.month).range().1
        };
        self.modal = Some(Modal::Form(Box::new(TxnForm::new(data, account, date))));
    }

    fn open_edit_form(&mut self) {
        let Some(t) = self.selected_txn().cloned() else { return };
        for leg in &t.legs {
            let year = leg.date.year();
            if self.db.is_year_closed(year).unwrap_or(false) {
                return self.info(format!("year {year} is closed: #{} is read-only", t.id));
            }
        }
        let Some(data) = self.form_data(t.kind) else { return };
        let mut form = TxnForm::edit(&t, data);
        form.trade = self.trade_context(&form);
        self.modal = Some(Modal::Form(Box::new(form)));
    }

    fn accounts_key(&mut self, key: KeyEvent) {
        let n = self.accounts_data.as_ref().map(|a| a.unmatched.len()).unwrap_or(0);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.unmatched_selected = self.unmatched_selected.saturating_sub(1);
                self.attempt(App::load_accounts);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.unmatched_selected = (self.unmatched_selected + 1).min(n.saturating_sub(1));
                self.attempt(App::load_accounts);
            }
            KeyCode::Char('l') | KeyCode::Enter => {
                let Some(data) = &self.accounts_data else { return };
                let Some(leg) = data.unmatched.get(self.unmatched_selected).cloned() else {
                    self.info("no unmatched transfers");
                    return;
                };
                let candidates = data.candidates.clone();
                let accounts: Vec<String> = match self.db.accounts() {
                    Ok(all) => all.into_iter().map(|a| a.name).filter(|a| *a != leg.account).collect(),
                    Err(e) => return self.error(&e),
                };
                if accounts.is_empty() {
                    return self.info("no other account to put the other side on");
                }
                let account = guess_other_account(&leg, &accounts);
                self.modal = Some(Modal::Link { leg, candidates, selected: 0, accounts, account });
            }
            KeyCode::Char('n') => self.open_add_form(),
            KeyCode::Char('p') => {
                self.price_update_pending = true;
                self.info("updating prices (network)…");
            }
            _ => {}
        }
    }

    /// Work that must not block the key handler before the screen shows it is running.
    pub fn run_pending(&mut self) {
        if !self.price_update_pending {
            return;
        }
        self.price_update_pending = false;
        use budgetbash_core::prices::{JustEtfSource, PriceSource, YahooSource};
        let yahoo = YahooSource::new();
        let justetf = JustEtfSource::new();
        let sources: [&dyn PriceSource; 2] = [&yahoo, &justetf];
        let today = self.today;
        match self.db.update_prices(&sources, today) {
            Ok(report) => {
                let inserted: usize = report.inserted.values().sum();
                let failed: Vec<String> = report.failed.keys().cloned().collect();
                if failed.is_empty() {
                    self.info(format!("prices: {inserted} inserted"));
                } else {
                    self.status = Some(Status { text: format!("prices: {inserted} inserted, failed: {}", failed.join(", ")), error: true });
                }
                self.attempt(App::reload);
            }
            Err(e) => self.error(&e),
        }
    }

    // ------------------------------------------------------------------------------ dialogs

    fn modal_key(&mut self, modal: Modal, key: KeyEvent) {
        let cancel = key.code == KeyCode::Esc;
        match modal {
            Modal::Help => {}
            Modal::ConfirmDelete { txn_id, summary } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    match self.db.delete_transaction(txn_id) {
                        Ok(()) => self.info(format!("deleted {summary}")),
                        Err(e) => self.error(&e),
                    }
                    self.attempt(App::reload);
                }
                KeyCode::Char('n') | KeyCode::Esc => {}
                _ => self.modal = Some(Modal::ConfirmDelete { txn_id, summary }),
            },
            Modal::FilterAccount(mut picker) | Modal::FilterCategory(mut picker) if !cancel && key.code != KeyCode::Enter => {
                picker.key(key);
                let is_account = picker.title.contains("account");
                self.modal = Some(if is_account { Modal::FilterAccount(picker) } else { Modal::FilterCategory(picker) });
            }
            Modal::FilterAccount(picker) => {
                if !cancel {
                    self.txns.account = picker.current().filter(|c| !c.starts_with('('));
                    self.txns.state.select(Some(0));
                    self.attempt(App::load_txns);
                }
            }
            Modal::FilterCategory(picker) => {
                if !cancel {
                    self.txns.category = picker.current().filter(|c| !c.starts_with('('));
                    self.txns.only_uncategorized = false;
                    self.txns.state.select(Some(0));
                    self.attempt(App::load_txns);
                }
            }
            Modal::Link { leg, candidates, mut selected, accounts, mut account } => {
                let add_row = candidates.len();
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => selected = (selected + 1).min(add_row),
                    KeyCode::Left | KeyCode::Right => {
                        selected = add_row;
                        let n = accounts.len();
                        account = if key.code == KeyCode::Left { (account + n - 1) % n } else { (account + 1) % n };
                    }
                    KeyCode::Enter if selected < add_row => {
                        let other = &candidates[selected].leg;
                        match self.db.link_transfers(&[leg.transaction_id, other.transaction_id], None) {
                            Ok(id) => self.info(format!("linked {} {} with {} {} (#{id})", leg.account, leg.qty, other.account, other.qty)),
                            Err(e) => self.error(&e),
                        }
                        self.attempt(App::reload);
                        return;
                    }
                    KeyCode::Enter => {
                        let other = &accounts[account];
                        match self.db.complete_transfer(leg.transaction_id, other) {
                            Ok(()) => {
                                let (from, to) = if leg.qty.minor < 0 { (leg.account.as_str(), other.as_str()) } else { (other.as_str(), leg.account.as_str()) };
                                self.info(format!("#{}: {from} → {to} {} on {}", leg.transaction_id, crate::fmt::amount(leg.qty.abs()), leg.date.format("%d/%m/%Y")));
                            }
                            Err(e) => self.error(&e),
                        }
                        self.attempt(App::reload);
                        return;
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Link { leg, candidates, selected, accounts, account });
            }
            Modal::ImportFile(mut files) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => match files.chosen().and_then(|path| self.plan_import(path)) {
                    Ok(review) => self.modal = Some(Modal::ImportPlan(Box::new(review))),
                    Err(msg) => {
                        files.error = Some(msg);
                        self.modal = Some(Modal::ImportFile(files));
                    }
                },
                _ => {
                    files.picker.key(key);
                    files.error = None;
                    self.modal = Some(Modal::ImportFile(files));
                }
            },
            Modal::ImportPlan(mut review) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter if !review.writes_anything() => {}
                KeyCode::Enter => match self.db.apply_import_with_backup(&review.plan, &review.files) {
                    Ok(applied) => {
                        let r = &applied.result;
                        let mut text = format!("imported {}", r.inserted);
                        if r.unmapped > 0 {
                            text += &format!(" ({} uncategorized: u on Transactions)", r.unmapped);
                        }
                        if r.adopted > 0 {
                            text += &format!(" · {} matched hand-entered rows", r.adopted);
                        }
                        if r.linked > 0 {
                            text += &format!(" · {} transfers linked", r.linked);
                        }
                        if r.unmatched_transfers > 0 {
                            text += &format!(" · {} transfers waiting for the other side (l on Accounts)", r.unmatched_transfers);
                        }
                        let backup = applied.backup.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        self.info(format!("{text} · backup {backup}"));
                        self.attempt(App::reload);
                    }
                    Err(e) => {
                        review.error = Some(e.to_string());
                        self.modal = Some(Modal::ImportPlan(review));
                    }
                },
                KeyCode::Up | KeyCode::Char('k') => {
                    review.scroll = review.scroll.saturating_sub(1);
                    self.modal = Some(Modal::ImportPlan(review));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    review.scroll = (review.scroll + 1).min(review.plan.rows.len().saturating_sub(1));
                    self.modal = Some(Modal::ImportPlan(review));
                }
                _ => self.modal = Some(Modal::ImportPlan(review)),
            },
            Modal::Form(mut form) => {
                if cancel && form.picker.is_none() {
                    return;
                }
                if !form.key(key) {
                    form.trade = self.trade_context(&form);
                    self.modal = Some(Modal::Form(form));
                    return;
                }
                let result = form.build().and_then(|txn| match &form.editing {
                    Some(e) => self.db.update_transaction(e.id, &txn).map(|()| format!("saved #{}", e.id)).map_err(|e| e.to_string()),
                    None => self.db.add_transaction(&txn).map(|id| format!("added #{id}")).map_err(|e| e.to_string()),
                });
                match result {
                    Ok(text) => {
                        self.info(text);
                        self.attempt(App::reload);
                    }
                    Err(msg) => {
                        form.error = Some(msg);
                        self.modal = Some(Modal::Form(form));
                    }
                }
            }
        }
    }
}

/// Short name for an asset in the filter: ETF names, crypto codes.
fn asset_label(code: &str, name: &str, kind: AssetKind) -> String {
    if kind == AssetKind::Etf && name != code {
        crate::fmt::truncate(name, 24)
    } else {
        code.to_string()
    }
}

/// Index of the account the other side most likely belongs to: one named in the description or
/// label (e.g. "Revolut**8590* Dublin", "ToBBVA"), else the first one.
fn guess_other_account(leg: &UnmatchedLeg, accounts: &[String]) -> usize {
    let text = format!("{} {}", leg.description, leg.subcategory).to_lowercase();
    accounts.iter().position(|a| text.contains(&a.to_lowercase())).unwrap_or(0)
}
