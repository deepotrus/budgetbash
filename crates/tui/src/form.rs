//! The transaction form: new (`n`) and edit (`e`). Categories are chosen from a list.
//!
//! Shapes:
//! - full: EUR expense/income/transfer with 1–2 legs; every field can change, kind included.
//! - limited: anything else (trades, adjustments, splits); legs are read-only, date (shifts every
//!   leg), category and description can change.
//!
//! - buy/sell: an ETF trade on a broker account (EUR leg + ETF leg, same date). Crypto trades keep
//!   the limited form.
//!
//! An imported leg (it has a bank import key) keeps its date, amount and account.

use std::str::FromStr;

use budgetbash_core::{CategoryKind, Leg, NewLeg, NewTransaction, Transaction, TxnStatus};
use chrono::NaiveDate;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use rust_decimal::Decimal;

use crate::app::Picker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    Expense,
    Income,
    Transfer,
    Buy,
    Sell,
}

impl AddKind {
    pub fn label(self) -> &'static str {
        match self {
            AddKind::Expense => "Expense",
            AddKind::Income => "Income",
            AddKind::Transfer => "Transfer",
            AddKind::Buy => "Buy",
            AddKind::Sell => "Sell",
        }
    }

    pub fn is_trade(self) -> bool {
        matches!(self, AddKind::Buy | AddKind::Sell)
    }
}

const KIND_ORDER: [AddKind; 5] = [AddKind::Expense, AddKind::Income, AddKind::Transfer, AddKind::Buy, AddKind::Sell];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Kind,
    Date,
    Account,
    ToAccount,
    Asset,
    Quantity,
    Amount,
    Category,
    Description,
}

/// An ETF that can be bought or sold in the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtfChoice {
    pub code: String,
    pub name: String,
}

impl EtfChoice {
    pub fn label(&self) -> String {
        if self.name == self.code { self.code.clone() } else { format!("{} ({})", self.name, self.code) }
    }
}

/// What the form needs from the database.
#[derive(Debug, Clone, Default)]
pub struct FormData {
    pub accounts: Vec<String>,
    /// Indexes of broker accounts (Buy/Sell).
    pub brokers: Vec<usize>,
    /// The broker that holds ETFs (default for Buy/Sell).
    pub default_broker: Option<usize>,
    pub etfs: Vec<EtfChoice>,
    pub categories: CategoryLists,
}

/// Figures for the Buy/Sell check lines, refreshed by the app as the form changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TradeContext {
    /// EUR on the account at the date, without this transaction.
    pub cash: Decimal,
    /// Units of the asset on the account at the date, without this transaction.
    pub held: Decimal,
    /// Average cost per unit (all accounts).
    pub avg_cost: Option<Decimal>,
    pub price: Option<(NaiveDate, Decimal)>,
}

/// The categories offered in the list, most used first.
#[derive(Debug, Clone, Default)]
pub struct CategoryLists {
    pub expense: Vec<String>,
    pub income: Vec<String>,
    /// Categories of the edited transaction's kind (limited form).
    pub same_kind: Vec<String>,
}

/// The bank leg of an imported transaction: fixed.
#[derive(Debug, Clone)]
pub struct ImportedLeg {
    pub account: String,
    pub date: NaiveDate,
    /// Signed, as in the bank.
    pub qty: Decimal,
    pub import_ref: String,
    /// "Hype" for source "import:hype".
    pub bank: String,
}

#[derive(Debug, Clone)]
pub struct Editing {
    pub id: i64,
    pub source: String,
    pub kind: CategoryKind,
    pub status: TxnStatus,
    /// Category kept when a transfer stays a transfer, e.g. "Transfer/ToBBVA".
    pub category: String,
    pub legs: Vec<Leg>,
    /// Limited form: legs are read-only.
    pub limited: bool,
    pub imported: Option<ImportedLeg>,
    /// The date shown when the form opened; leg dates move by the difference.
    pub original_date: NaiveDate,
}

pub struct TxnForm {
    pub kind: AddKind,
    pub date: String,
    pub account: usize,
    /// `None`: the other side is not known yet (an unmatched transfer being edited).
    pub to_account: Option<usize>,
    pub amount: String,
    pub category: String,
    pub description: String,
    pub field: usize,
    pub accounts: Vec<String>,
    pub categories: CategoryLists,
    pub brokers: Vec<usize>,
    pub default_broker: Option<usize>,
    pub etfs: Vec<EtfChoice>,
    /// Buy/Sell: index in `etfs`, quantity typed, figures for the check lines.
    pub asset: usize,
    pub quantity: String,
    pub trade: Option<TradeContext>,
    /// Open category list.
    pub picker: Option<Picker>,
    pub editing: Option<Editing>,
    pub error: Option<String>,
}

impl TxnForm {
    pub fn new(data: FormData, account: usize, date: NaiveDate) -> TxnForm {
        let FormData { accounts, brokers, default_broker, etfs, categories } = data;
        let to_account = Some((account + 1) % accounts.len().max(1));
        let mut form = TxnForm {
            brokers,
            default_broker,
            etfs,
            asset: 0,
            quantity: String::new(),
            trade: None,
            kind: AddKind::Expense,
            date: date.to_string(),
            account,
            to_account,
            amount: String::new(),
            category: String::new(),
            description: String::new(),
            field: 0,
            accounts,
            categories,
            picker: None,
            editing: None,
            error: None,
        };
        form.focus(Field::Amount);
        form
    }

    /// The form filled with `t`.
    pub fn edit(t: &Transaction, data: FormData) -> TxnForm {
        let FormData { accounts, brokers, default_broker, etfs, categories } = data;
        let index = |name: &str| accounts.iter().position(|a| a == name).unwrap_or(0);
        let date = t.date().unwrap_or_default();
        let imported = t.legs.iter().find(|l| l.import_ref.is_some()).map(|l| ImportedLeg {
            account: l.account.clone(),
            date: l.date,
            qty: l.qty.to_decimal(),
            import_ref: l.import_ref.clone().unwrap_or_default(),
            bank: bank_name(&t.source, &l.account),
        });
        let eur = t.legs.iter().all(|l| l.asset == "EUR");
        let full = (eur || t.kind == CategoryKind::Trade)
            && match t.kind {
                CategoryKind::Flow => eur && t.legs.len() == 1,
                CategoryKind::Transfer => {
                    eur && ((t.legs.len() == 1 && t.status == TxnStatus::Unmatched && t.legs[0].qty.minor < 0)
                        || (t.legs.len() == 2 && t.legs[0].qty.minor == -t.legs[1].qty.minor && t.legs[0].account != t.legs[1].account))
                }
                CategoryKind::Trade => etf_trade(t, &etfs).is_some(),
                _ => false,
            };
        let editing = Editing {
            id: t.id,
            source: t.source.clone(),
            kind: t.kind,
            status: t.status,
            category: format!("{}/{}", t.category, t.subcategory),
            legs: t.legs.clone(),
            limited: !full,
            imported,
            original_date: date,
        };
        let out = t.legs.iter().find(|l| l.qty.minor < 0);
        let into = t.legs.iter().find(|l| l.qty.minor > 0);
        let trade = etf_trade(t, &etfs).filter(|_| full);
        let (kind, account, to_account) = match t.kind {
            CategoryKind::Trade if trade.is_some() => {
                let (_, asset_leg) = trade.unwrap();
                (if asset_leg.qty.minor > 0 { AddKind::Buy } else { AddKind::Sell }, Some(index(&asset_leg.account)), None)
            }
            CategoryKind::Transfer if full => {
                (AddKind::Transfer, out.map(|l| index(&l.account)), into.map(|l| index(&l.account)))
            }
            _ if t.legs.first().is_some_and(|l| l.qty.minor > 0) => (AddKind::Income, Some(index(&t.legs[0].account)), None),
            _ => (AddKind::Expense, t.legs.first().map(|l| index(&l.account)), None),
        };
        let account = account.unwrap_or(0);
        let to_account = match (kind, to_account) {
            (AddKind::Transfer, to) => to,
            _ => Some((account + 1) % accounts.len().max(1)),
        };
        let amount = match trade {
            Some((eur_leg, _)) => eur_leg.qty.to_decimal().abs(),
            None => t.legs.iter().map(|l| l.qty.to_decimal().abs()).max().unwrap_or_default(),
        };
        let (asset, quantity) = match trade {
            Some((_, a)) => (etfs.iter().position(|e| e.code == a.asset).unwrap_or(0), a.qty.to_decimal().abs().normalize().to_string()),
            None => (0, String::new()),
        };
        let uncategorized = t.category == budgetbash_core::importer::UNCATEGORIZED;
        let mut form = TxnForm {
            kind,
            date: date.to_string(),
            account,
            to_account,
            amount: format!("{amount:.2}"),
            category: if t.kind == CategoryKind::Transfer && full || uncategorized { String::new() } else { format!("{}/{}", t.category, t.subcategory) },
            description: t.description.replace(|c: char| c.is_control(), ""),
            field: 0,
            accounts,
            categories,
            brokers,
            default_broker,
            etfs,
            asset,
            quantity,
            trade: None,
            picker: None,
            editing: Some(editing),
            error: None,
        };
        form.focus(if uncategorized || form.is_limited() { Field::Category } else { Field::Description });
        form
    }

    pub fn title(&self) -> String {
        match &self.editing {
            Some(e) => format!("Edit #{}", e.id),
            None => "New transaction (EUR)".to_string(),
        }
    }

    pub fn is_limited(&self) -> bool {
        self.editing.as_ref().is_some_and(|e| e.limited)
    }

    pub fn imported(&self) -> Option<&ImportedLeg> {
        self.editing.as_ref().and_then(|e| e.imported.as_ref())
    }

    /// Editing an unmatched transfer: its other side may stay unknown.
    fn other_side_optional(&self) -> bool {
        self.editing.as_ref().is_some_and(|e| e.kind == CategoryKind::Transfer && e.status == TxnStatus::Unmatched)
    }

    pub fn fields(&self) -> Vec<Field> {
        if self.is_limited() {
            return vec![Field::Date, Field::Category, Field::Description];
        }
        match self.kind {
            AddKind::Transfer => vec![Field::Kind, Field::Date, Field::Account, Field::ToAccount, Field::Amount, Field::Description],
            AddKind::Buy | AddKind::Sell => {
                vec![Field::Kind, Field::Date, Field::Account, Field::Asset, Field::Quantity, Field::Amount, Field::Description]
            }
            _ => vec![Field::Kind, Field::Date, Field::Account, Field::Amount, Field::Category, Field::Description],
        }
    }

    /// The field fixed by an imported leg (shown dimmed).
    pub fn is_locked(&self, field: Field) -> bool {
        let Some(imp) = self.imported() else { return false };
        match field {
            Field::Date => true,
            Field::Amount => !self.is_limited(),
            Field::Account => !self.is_limited() && !(self.kind == AddKind::Transfer && imp.qty > Decimal::ZERO),
            Field::ToAccount => self.kind == AddKind::Transfer && imp.qty > Decimal::ZERO,
            _ => false,
        }
    }

    pub fn current_field(&self) -> Field {
        let fields = self.fields();
        fields[self.field.min(fields.len() - 1)]
    }

    fn focus(&mut self, field: Field) {
        if let Some(i) = self.fields().iter().position(|f| *f == field) {
            self.field = i;
        }
    }

    /// Next editable field, wrapping.
    fn move_focus(&mut self, forward: bool) {
        let fields = self.fields();
        let n = fields.len();
        for _ in 0..n {
            self.field = if forward { (self.field + 1) % n } else { (self.field + n - 1) % n };
            if !self.is_locked(fields[self.field]) {
                return;
            }
        }
    }

    /// The list for the Category field.
    fn category_options(&self) -> Vec<String> {
        if self.is_limited() {
            self.categories.same_kind.clone()
        } else if self.kind == AddKind::Income {
            self.categories.income.clone()
        } else {
            self.categories.expense.clone()
        }
    }

    fn text_mut(&mut self) -> Option<&mut String> {
        if self.is_locked(self.current_field()) {
            return None;
        }
        match self.current_field() {
            Field::Date => Some(&mut self.date),
            Field::Amount => Some(&mut self.amount),
            Field::Quantity => Some(&mut self.quantity),
            Field::Description => Some(&mut self.description),
            _ => None,
        }
    }

    /// Kinds the form may switch to: an edited trade stays a trade and an edited expense, income
    /// or transfer stays one of those; an imported leg's sign is fixed by the bank; Buy/Sell need
    /// a broker account and an ETF.
    fn kind_allowed(&self, kind: AddKind) -> bool {
        if let Some(e) = &self.editing {
            if (e.kind == CategoryKind::Trade) != kind.is_trade() {
                return false;
            }
        }
        if kind.is_trade() && (self.brokers.is_empty() || self.etfs.is_empty()) {
            return false;
        }
        match self.imported() {
            Some(imp) if imp.qty < Decimal::ZERO => kind != AddKind::Income,
            Some(_) => kind != AddKind::Expense,
            None => true,
        }
    }

    fn cycle(&mut self, forward: bool) {
        let field = self.current_field();
        if self.is_locked(field) {
            return;
        }
        let n = self.accounts.len();
        let step = |i: usize| if forward { (i + 1) % n } else { (i + n - 1) % n };
        match field {
            Field::Kind => {
                let next = |k: AddKind| {
                    let i = KIND_ORDER.iter().position(|x| *x == k).unwrap_or(0);
                    let n = KIND_ORDER.len();
                    KIND_ORDER[if forward { (i + 1) % n } else { (i + n - 1) % n }]
                };
                let mut kind = next(self.kind);
                while !self.kind_allowed(kind) {
                    kind = next(kind);
                }
                self.set_kind(kind);
            }
            Field::Account if self.kind.is_trade() => {
                let i = self.brokers.iter().position(|b| *b == self.account).unwrap_or(0);
                let n = self.brokers.len();
                self.account = self.brokers[if forward { (i + 1) % n } else { (i + n - 1) % n }];
            }
            Field::Account => self.account = step(self.account),
            Field::Asset if !self.etfs.is_empty() => {
                let n = self.etfs.len();
                self.asset = if forward { (self.asset + 1) % n } else { (self.asset + n - 1) % n };
            }
            Field::ToAccount => {
                self.to_account = match self.to_account {
                    // "?" sits between the last and the first account
                    None => Some(if forward { 0 } else { n - 1 }),
                    Some(i) if self.other_side_optional() && ((forward && i == n - 1) || (!forward && i == 0)) => None,
                    Some(i) => Some(step(i)),
                }
            }
            _ => {}
        }
    }

    /// Change the kind; an imported incoming leg moves between the Account and To fields.
    fn set_kind(&mut self, kind: AddKind) {
        let incoming = self.imported().filter(|i| i.qty > Decimal::ZERO).map(|i| i.account.clone());
        if let Some(bank_account) = incoming {
            let idx = self.accounts.iter().position(|a| *a == bank_account).unwrap_or(0);
            if kind == AddKind::Transfer {
                self.to_account = Some(idx);
                if self.account == idx {
                    self.account = (idx + 1) % self.accounts.len();
                }
            } else {
                self.account = idx;
            }
        }
        if kind == AddKind::Transfer && self.to_account.is_none() && !self.other_side_optional() {
            self.to_account = Some((self.account + 1) % self.accounts.len());
        }
        if kind.is_trade() && !self.brokers.contains(&self.account) {
            self.account = self.default_broker.or(self.brokers.first().copied()).unwrap_or(self.account);
        }
        if kind != self.kind && (kind == AddKind::Transfer || self.kind == AddKind::Transfer || kind.is_trade() || self.kind.is_trade()) {
            self.category.clear();
        }
        self.kind = kind;
    }

    /// A key for the form. Returns true when the form asks to be saved.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if let Some(mut picker) = self.picker.take() {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    if let Some(choice) = picker.current() {
                        self.category = choice;
                        self.error = None;
                        self.move_focus(true);
                    } else {
                        self.picker = Some(picker);
                    }
                }
                _ => {
                    picker.key(key);
                    self.picker = Some(picker);
                }
            }
            return false;
        }
        match key.code {
            KeyCode::Enter if self.current_field() == Field::Category => self.open_picker(None),
            KeyCode::Enter => return true,
            KeyCode::Down | KeyCode::Tab => self.move_focus(true),
            KeyCode::Up | KeyCode::BackTab => self.move_focus(false),
            KeyCode::Right => self.cycle(true),
            KeyCode::Left => self.cycle(false),
            KeyCode::Char(c) if self.current_field() == Field::Category => self.open_picker(Some(c)),
            KeyCode::Char(' ') if self.text_mut().is_none() => self.cycle(true),
            KeyCode::Backspace => {
                if let Some(t) = self.text_mut() {
                    t.pop();
                }
            }
            KeyCode::Char(c) => {
                if let Some(t) = self.text_mut() {
                    t.push(c);
                }
            }
            _ => {}
        }
        self.field = self.field.min(self.fields().len() - 1);
        false
    }

    fn open_picker(&mut self, first: Option<char>) {
        let mut picker = Picker::new("Category", self.category_options());
        if let Some(i) = picker.options.iter().position(|o| *o == self.category).filter(|_| first.is_none()) {
            picker.selected = i;
        }
        if let Some(c) = first {
            picker.input.push(c);
        }
        self.picker = Some(picker);
    }

    /// The transaction to write, or what is wrong with the form.
    pub fn build(&self) -> std::result::Result<NewTransaction, String> {
        let date = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d").map_err(|_| "date must be YYYY-MM-DD".to_string())?;
        let description = self.description.trim().to_string();
        let split = |c: &str| -> std::result::Result<(String, String), String> {
            let (a, b) = c.split_once('/').ok_or_else(|| "choose a category (⏎ on Category)".to_string())?;
            Ok((a.to_string(), b.to_string()))
        };
        let delta = self.editing.as_ref().map(|e| date - e.original_date).unwrap_or_default();

        if let Some(e) = self.editing.as_ref().filter(|e| e.limited) {
            let (category, subcategory) = split(&self.category)?;
            let legs = e
                .legs
                .iter()
                .map(|l| NewLeg {
                    account: l.account.clone(),
                    asset: l.asset.clone(),
                    date: l.date + delta,
                    qty: l.qty.to_decimal(),
                    import_ref: l.import_ref.clone(),
                })
                .collect();
            return Ok(NewTransaction { category, subcategory, kind: e.kind, description, status: e.status, source: e.source.clone(), legs });
        }

        if self.kind.is_trade() {
            return self.build_trade(date, description);
        }

        let imported = self.imported();
        let amount = match imported {
            Some(imp) => imp.qty.abs(),
            None => Decimal::from_str(self.amount.trim().replace(',', ".").as_str()).map_err(|_| "amount is not a number".to_string())?,
        };
        if amount <= Decimal::ZERO {
            return Err("amount must be positive (the kind sets the sign)".to_string());
        }
        // date of a side: its original date moved like the form date, else the form date
        let original = |positive: bool| {
            self.editing.as_ref().and_then(|e| e.legs.iter().find(|l| (l.qty.minor > 0) == positive).map(|l| l.date + delta))
        };
        let new_leg = |account: &str, qty: Decimal| {
            let positive = qty > Decimal::ZERO;
            match imported.filter(|i| i.account == account && (i.qty > Decimal::ZERO) == positive) {
                Some(imp) => NewLeg { account: imp.account.clone(), asset: "EUR".to_string(), date: imp.date, qty: imp.qty, import_ref: Some(imp.import_ref.clone()) },
                None => NewLeg::new(account, "EUR", original(positive).unwrap_or(date), qty),
            }
        };
        let source = self.editing.as_ref().map(|e| e.source.clone()).unwrap_or_else(|| "manual".to_string());
        let from = &self.accounts[self.account];
        let txn = match self.kind {
            AddKind::Transfer => {
                let (category, subcategory) = match self.editing.as_ref().filter(|e| e.kind == CategoryKind::Transfer) {
                    Some(e) => split(&e.category)?,
                    None => ("Transfer".to_string(), "Internal".to_string()),
                };
                let (legs, status) = match self.to_account {
                    Some(to) => {
                        let to = &self.accounts[to];
                        if to == from {
                            return Err("choose two different accounts".to_string());
                        }
                        let mut legs = vec![new_leg(from, -amount), new_leg(to, amount)];
                        // keep the original leg order (legs are updated in place)
                        if self.editing.as_ref().is_some_and(|e| e.legs.first().is_some_and(|l| l.qty.minor > 0)) {
                            legs.reverse();
                        }
                        (legs, TxnStatus::Ok)
                    }
                    None => {
                        // unmatched: only the known side
                        let leg = match imported {
                            Some(imp) => new_leg(&imp.account, imp.qty),
                            None => {
                                let e = self.editing.as_ref().ok_or("choose the other account")?;
                                let l = &e.legs[0];
                                let qty = if l.qty.minor < 0 { -amount } else { amount };
                                NewLeg::new(&self.accounts[self.account], "EUR", l.date + delta, qty)
                            }
                        };
                        (vec![leg], TxnStatus::Unmatched)
                    }
                };
                NewTransaction { category, subcategory, kind: CategoryKind::Transfer, description, status, source, legs }
            }
            kind => {
                let (category, subcategory) = split(&self.category)?;
                let qty = if kind == AddKind::Expense { -amount } else { amount };
                // a flow keeps the date of the leg it came from
                let leg = match imported {
                    Some(imp) => new_leg(&imp.account, imp.qty),
                    None => {
                        let first = self.editing.as_ref().and_then(|e| e.legs.first()).map(|l| l.date + delta);
                        NewLeg::new(from, "EUR", first.unwrap_or(date), qty)
                    }
                };
                NewTransaction { category, subcategory, kind: CategoryKind::Flow, description, status: TxnStatus::Ok, source, legs: vec![leg] }
            }
        };
        Ok(txn)
    }
}

impl TxnForm {
    fn parse_amount(text: &str, what: &str) -> std::result::Result<Decimal, String> {
        let v = Decimal::from_str(text.trim().replace(',', ".").as_str()).map_err(|_| format!("{what} is not a number"))?;
        if v <= Decimal::ZERO {
            return Err(format!("{what} must be positive"));
        }
        Ok(v)
    }

    pub fn current_etf(&self) -> Option<&EtfChoice> {
        self.etfs.get(self.asset)
    }

    /// Buy: EUR −total and ETF +quantity; Sell: the reverse. One account, one date.
    fn build_trade(&self, date: NaiveDate, description: String) -> std::result::Result<NewTransaction, String> {
        let etf = self.current_etf().ok_or("no ETF to trade")?;
        let qty = Self::parse_amount(&self.quantity, "quantity")?;
        let total = Self::parse_amount(&self.amount, "total")?;
        let account = &self.accounts[self.account];
        let buy = self.kind == AddKind::Buy;
        let asset_leg = NewLeg::new(account, &etf.code, date, if buy { qty } else { -qty });
        let eur_leg = NewLeg::new(account, "EUR", date, if buy { -total } else { total });
        // keep the original leg order when editing (legs are updated in place)
        let eur_first = self.editing.as_ref().is_some_and(|e| e.legs.first().is_some_and(|l| l.asset == "EUR"));
        let legs = if eur_first { vec![eur_leg, asset_leg] } else { vec![asset_leg, eur_leg] };
        Ok(NewTransaction {
            category: "Trade".to_string(),
            subcategory: if buy { "Buy" } else { "Sell" }.to_string(),
            kind: CategoryKind::Trade,
            description,
            status: TxnStatus::Ok,
            source: self.editing.as_ref().map(|e| e.source.clone()).unwrap_or_else(|| "manual".to_string()),
            legs,
        })
    }

    /// Check lines under a Buy/Sell form: (text, warning).
    pub fn trade_preview(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        let (Some(ctx), true) = (&self.trade, self.kind.is_trade()) else { return out };
        let qty = Self::parse_amount(&self.quantity, "quantity").ok();
        let total = Self::parse_amount(&self.amount, "total").ok();
        let buy = self.kind == AddKind::Buy;
        let price_text = ctx.price.map(|(d, c)| format!("last price {} on {}", crate::fmt::eur(c), d.format("%d/%m/%Y")));
        match (qty, total) {
            (Some(q), Some(t)) => {
                let unit = (t / q).round_dp(2);
                let off = ctx.price.is_some_and(|(_, c)| c > Decimal::ZERO && ((unit - c) / c).abs() > Decimal::new(2, 1));
                let text = match &price_text {
                    Some(p) => format!("= {} € per unit · {p}", crate::fmt::eur(unit)),
                    None => format!("= {} € per unit · no price on record", crate::fmt::eur(unit)),
                };
                out.push((if off { format!("{text}  (more than 20% off: check)") } else { text }, off));
            }
            _ => out.push((price_text.unwrap_or_else(|| "no price on record".to_string()), false)),
        }
        let account = &self.accounts[self.account];
        let cash = ctx.cash + total.map(|t| if buy { -t } else { t }).unwrap_or_default();
        out.push((format!("{account} cash after: {} €", crate::fmt::eur(cash)), cash < Decimal::ZERO));
        if !buy {
            let held = ctx.held.normalize();
            match qty {
                Some(q) if q > ctx.held => out.push((format!("{account} holds {held}: cannot sell {}", q.normalize()), true)),
                Some(q) => {
                    let realized = match (total, ctx.avg_cost) {
                        (Some(t), Some(avg)) => format!(" · realized ≈ {} at average cost {}", crate::fmt::signed2(t - avg * q), crate::fmt::eur(avg)),
                        _ => String::new(),
                    };
                    out.push((format!("held {held}{realized}"), false));
                }
                None => out.push((format!("held {held}"), false)),
            }
        }
        out
    }
}

/// The EUR leg and the ETF leg of a two-leg ETF trade on one account and date.
fn etf_trade<'a>(t: &'a Transaction, etfs: &[EtfChoice]) -> Option<(&'a Leg, &'a Leg)> {
    if t.kind != CategoryKind::Trade || t.legs.len() != 2 {
        return None;
    }
    let eur = t.legs.iter().find(|l| l.asset == "EUR")?;
    let asset = t.legs.iter().find(|l| l.asset != "EUR")?;
    let opposite = (eur.qty.minor < 0) == (asset.qty.minor > 0) && eur.qty.minor != 0;
    let ok = opposite && eur.account == asset.account && eur.date == asset.date && etfs.iter().any(|e| e.code == asset.asset);
    ok.then_some((eur, asset))
}

/// "Hype" from "import:hype"; the account name when unknown.
fn bank_name(source: &str, account: &str) -> String {
    match source.strip_prefix("import:") {
        Some(p) => {
            let mut c = p.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
        None => account.to_string(),
    }
}
