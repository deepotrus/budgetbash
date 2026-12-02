//! Interface state: what is selected, the data shown, and what each key does.
//! Every read and write goes through `budgetbash_core::Db`, so its checks (closed years,
//! balanced transfers, exact amounts) apply to the interface as well.

use std::str::FromStr;

use budgetbash_core::importer::UNCATEGORIZED;
use budgetbash_core::reports::{
    AssetFilter, CategoryVsAverage, Holding, InvestmentPoint, MonthCashflow, NamedTotal, NetworthPoint, TxnFilter,
};
use budgetbash_core::transfers::{Candidate, UnmatchedLeg};
use budgetbash_core::{Amount, AssetKind, CategoryKind, Db, Error, NewLeg, NewTransaction, Period, Result, Transaction};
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
    fn key(&mut self, key: KeyEvent) -> bool {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    Expense,
    Income,
    Transfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Kind,
    Date,
    Account,
    ToAccount,
    Amount,
    Category,
    Description,
}

/// New transaction by hand (EUR).
pub struct AddForm {
    pub kind: AddKind,
    pub date: String,
    pub account: usize,
    pub to_account: usize,
    pub amount: String,
    pub category: String,
    pub description: String,
    pub field: usize,
    pub accounts: Vec<String>,
    /// Flow categories as "Category/Subcategory".
    pub categories: Vec<String>,
    pub error: Option<String>,
}

impl AddForm {
    pub fn fields(&self) -> Vec<Field> {
        match self.kind {
            AddKind::Transfer => vec![Field::Kind, Field::Date, Field::Account, Field::ToAccount, Field::Amount, Field::Description],
            _ => vec![Field::Kind, Field::Date, Field::Account, Field::Amount, Field::Category, Field::Description],
        }
    }

    pub fn current_field(&self) -> Field {
        let fields = self.fields();
        fields[self.field.min(fields.len() - 1)]
    }

    /// First existing category containing what was typed (completed with →).
    pub fn suggestion(&self) -> Option<&String> {
        let typed = self.category.to_lowercase();
        if typed.is_empty() {
            return None;
        }
        self.categories
            .iter()
            .find(|c| c.to_lowercase().starts_with(&typed))
            .or_else(|| self.categories.iter().find(|c| c.to_lowercase().contains(&typed)))
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        match self.current_field() {
            Field::Date => Some(&mut self.date),
            Field::Amount => Some(&mut self.amount),
            Field::Category => Some(&mut self.category),
            Field::Description => Some(&mut self.description),
            _ => None,
        }
    }

    fn cycle(&mut self, forward: bool) {
        let step = |i: usize, n: usize| if forward { (i + 1) % n } else { (i + n - 1) % n };
        match self.current_field() {
            Field::Kind => {
                self.kind = match (self.kind, forward) {
                    (AddKind::Expense, true) | (AddKind::Transfer, false) => AddKind::Income,
                    (AddKind::Income, true) | (AddKind::Expense, false) => AddKind::Transfer,
                    (AddKind::Transfer, true) | (AddKind::Income, false) => AddKind::Expense,
                }
            }
            Field::Account => self.account = step(self.account, self.accounts.len()),
            Field::ToAccount => self.to_account = step(self.to_account, self.accounts.len()),
            Field::Category if forward => {
                if let Some(s) = self.suggestion().cloned() {
                    self.category = s;
                }
            }
            _ => {}
        }
    }

    /// The transaction to write, or what is wrong with the form.
    pub fn build(&self) -> std::result::Result<NewTransaction, String> {
        let date = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d").map_err(|_| "date must be YYYY-MM-DD".to_string())?;
        let amount = Decimal::from_str(self.amount.trim().replace(',', ".").as_str()).map_err(|_| "amount is not a number".to_string())?;
        if amount <= Decimal::ZERO {
            return Err("amount must be positive (the kind sets the sign)".to_string());
        }
        let account = &self.accounts[self.account];
        let description = self.description.trim();
        match self.kind {
            AddKind::Transfer => {
                let to = &self.accounts[self.to_account];
                if to == account {
                    return Err("choose two different accounts".to_string());
                }
                Ok(NewTransaction::transfer(
                    description,
                    vec![NewLeg::new(account, "EUR", date, -amount), NewLeg::new(to, "EUR", date, amount)],
                ))
            }
            kind => {
                let (category, subcategory) =
                    self.category.trim().split_once('/').ok_or_else(|| "category must be Category/Subcategory".to_string())?;
                if !self.categories.iter().any(|c| c == self.category.trim()) {
                    return Err(format!("unknown category {:?} (→ completes)", self.category.trim()));
                }
                let qty = if kind == AddKind::Expense { -amount } else { amount };
                Ok(NewTransaction::flow(category, subcategory, description, NewLeg::new(account, "EUR", date, qty)))
            }
        }
    }
}

pub enum Modal {
    Help,
    Recategorize { txn_id: i64, picker: Picker },
    ConfirmDelete { txn_id: i64, summary: String },
    Add(Box<AddForm>),
    FilterAccount(Picker),
    FilterCategory(Picker),
    Link { leg: UnmatchedLeg, candidates: Vec<Candidate>, selected: usize },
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
        });
        Ok(())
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
            KeyCode::Char('e') | KeyCode::Enter => {
                if let Some(t) = self.selected_txn() {
                    let (id, kind) = (t.id, t.kind);
                    let mut options = Vec::new();
                    self.attempt(|app| {
                        options = app
                            .db
                            .categories()?
                            .into_iter()
                            .filter(|(_, _, k)| *k == kind)
                            .map(|(c, s, _)| format!("{c}/{s}"))
                            .collect();
                        Ok(())
                    });
                    self.modal = Some(Modal::Recategorize { txn_id: id, picker: Picker::new("Category", options) });
                }
            }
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

    pub fn open_add_form(&mut self) {
        let mut accounts = Vec::new();
        let mut categories = Vec::new();
        self.attempt(|app| {
            accounts = app.db.accounts()?.into_iter().map(|a| a.name).collect();
            categories = app
                .db
                .categories()?
                .into_iter()
                .filter(|(c, _, k)| *k == CategoryKind::Flow && c != UNCATEGORIZED)
                .map(|(c, s, _)| format!("{c}/{s}"))
                .collect();
            Ok(())
        });
        if accounts.is_empty() {
            return;
        }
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
        self.modal = Some(Modal::Add(Box::new(AddForm {
            kind: AddKind::Expense,
            date: date.to_string(),
            account,
            to_account: (account + 1) % accounts.len(),
            amount: String::new(),
            category: String::new(),
            description: String::new(),
            field: 3,
            accounts,
            categories,
            error: None,
        })));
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
                if data.candidates.is_empty() {
                    self.info(format!(
                        "no opposite amount on another account within ±{LINK_WINDOW_DAYS} days: add the other side (n) or import it"
                    ));
                    return;
                }
                self.modal = Some(Modal::Link { leg, candidates: data.candidates.clone(), selected: 0 });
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
            Modal::Recategorize { txn_id, mut picker } => {
                if cancel {
                    return;
                }
                if key.code == KeyCode::Enter {
                    let Some(choice) = picker.current() else {
                        self.modal = Some(Modal::Recategorize { txn_id, picker });
                        return;
                    };
                    let (c, s) = choice.split_once('/').unwrap_or((&choice, ""));
                    match self.db.update_category(txn_id, c, s) {
                        Ok(()) => self.info(format!("#{txn_id} -> {choice}")),
                        Err(e) => self.error(&e),
                    }
                    self.attempt(App::reload);
                    return;
                }
                picker.key(key);
                self.modal = Some(Modal::Recategorize { txn_id, picker });
            }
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
            Modal::Link { leg, candidates, mut selected } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    selected = selected.saturating_sub(1);
                    self.modal = Some(Modal::Link { leg, candidates, selected });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1).min(candidates.len().saturating_sub(1));
                    self.modal = Some(Modal::Link { leg, candidates, selected });
                }
                KeyCode::Enter => {
                    let other = &candidates[selected].leg;
                    match self.db.link_transfers(&[leg.transaction_id, other.transaction_id], None) {
                        Ok(id) => self.info(format!("linked {} {} with {} {} (#{id})", leg.account, leg.qty, other.account, other.qty)),
                        Err(e) => self.error(&e),
                    }
                    self.attempt(App::reload);
                }
                _ => self.modal = Some(Modal::Link { leg, candidates, selected }),
            },
            Modal::Add(mut form) => {
                if cancel {
                    return;
                }
                let n = form.fields().len();
                match key.code {
                    KeyCode::Enter => match form.build() {
                        Ok(txn) => match self.db.add_transaction(&txn) {
                            Ok(id) => {
                                self.info(format!("added #{id}"));
                                self.attempt(App::reload);
                                return;
                            }
                            Err(e) => form.error = Some(e.to_string()),
                        },
                        Err(msg) => form.error = Some(msg),
                    },
                    KeyCode::Down | KeyCode::Tab => form.field = (form.field + 1) % n,
                    KeyCode::Up | KeyCode::BackTab => form.field = (form.field + n - 1) % n,
                    KeyCode::Right => form.cycle(true),
                    KeyCode::Left => form.cycle(false),
                    KeyCode::Char(' ') if form.text_mut().is_none() => form.cycle(true),
                    KeyCode::Backspace => {
                        if let Some(t) = form.text_mut() {
                            t.pop();
                        }
                    }
                    KeyCode::Char(c) => {
                        if let Some(t) = form.text_mut() {
                            t.push(c);
                        }
                    }
                    _ => {}
                }
                if form.field >= form.fields().len() {
                    form.field = form.fields().len() - 1;
                }
                self.modal = Some(Modal::Add(form));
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
