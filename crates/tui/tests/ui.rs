//! The interface driven with key presses on the core library's sample data
//! (see crates/core/tests/common/mod.rs for the data and hand-computed figures).

#[path = "../../core/tests/common/mod.rs"]
mod common;

use budgetbash_core::{Db, Period};
use budgetbash_tui::app::{Modal, Tab};
use budgetbash_tui::{fmt, ui, App};
use common::*;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;

const TODAY: &str = "2025-03-15";

fn app_with(db: Db) -> App {
    App::new(db, d(TODAY)).unwrap()
}

fn render(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer().clone();
    (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>() + "\n").collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

#[test]
fn year_tab_shows_the_core_figures() {
    let mut app = app_with(sample());
    assert_eq!((app.tab, app.year, app.month), (Tab::Year, 2025, 2), "starts at the newest activity");
    let screen = render(&mut app, 160, 45);
    // opening 1000 + 2 SOL x 180 = 1360; today 4300 + 225 + 2 ETF x 140 + 2 SOL x 150 = 5105
    for expected in ["1 360", "5 105", "+3 745", "income 4 000", "expenses 200", "saved 3 800 (95%)", "invested 275"] {
        assert!(screen.contains(expected), "missing {expected:?} in\n{screen}");
    }
    // expenses: Bills 100 (50%), Groceries 80 (40%), Leisure 20 (10%), largest first, first selected
    let bills = screen.lines().find(|l| l.contains("▶Bills")).expect("Bills selected");
    assert!(bills.contains("100") && bills.contains("50%"));
    assert!(screen.contains("Bills ▸ subcategories") && screen.contains("Rent"));
    // header net worth = core
    let nw = app.db.networth_at(d(TODAY)).unwrap().total();
    assert!(screen.contains(&fmt::eur(nw)), "header shows {}", fmt::eur(nw));

    // ↓ selects Groceries and its subcategories
    press(&mut app, KeyCode::Down);
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Groceries ▸ subcategories") && screen.contains("Food") && screen.contains("Diet"));
    // asset class filter: Crypto shows only SOL
    keys(&mut app, "aa");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("◂ Crypto ▸"));
    assert!(screen.contains(" SOL ") && !screen.contains("Vanguard"), "{screen}");
    // ⏎ opens the selected category's transactions for the year
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.tab, Tab::Transactions);
    assert_eq!(app.txns.rows.len(), 2, "two Groceries rows in 2025");
}

#[test]
fn month_tab_compares_with_the_average() {
    let mut app = app_with(sample());
    keys(&mut app, "2");
    let screen = render(&mut app, 160, 45);
    // February: Rent 100; previous 12 months: Groceries 80 in January -> average 6.67/month
    assert!(screen.contains("expenses 100"), "{screen}");
    let bills = screen.lines().find(|l| l.contains(" Bills ")).unwrap();
    assert!(bills.contains("new"), "no history for Bills: {bills}");
    let groceries = screen.lines().find(|l| l.contains(" Groceries ")).unwrap();
    assert!(groceries.contains("-100%") && groceries.contains("  7 "), "{groceries}");
    assert!(screen.contains("Hype → Directa"), "transfer shown as one row with both accounts");
}

#[test]
fn period_navigation_stays_within_the_data() {
    let mut app = app_with(sample());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.year, 2025, "no future year");
    press(&mut app, KeyCode::Left);
    assert_eq!(app.year, 2025, "nothing before the first year after the opening balance");
    keys(&mut app, "2");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.month, 3, "March is the current month");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.month, 3, "no future month");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    assert_eq!((app.year, app.month), (2025, 1));
}

#[test]
fn change_category_with_the_picker() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    press(&mut app, KeyCode::Left); // January
    assert_eq!(app.txns.rows[0].subcategory, "Coffee", "newest first");
    let id = app.txns.rows[0].id;
    keys(&mut app, "e");
    assert!(render(&mut app, 160, 45).contains("Edit #"));
    press(&mut app, KeyCode::Up); // from Description to Category
    press(&mut app, KeyCode::Enter); // open the list
    keys(&mut app, "groc food");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Groceries/Food") && screen.contains("expenses, most used first"), "{screen}");
    press(&mut app, KeyCode::Enter); // pick
    press(&mut app, KeyCode::Enter); // save
    let txn = app.db.transaction(id).unwrap();
    assert_eq!((txn.category.as_str(), txn.subcategory.as_str()), ("Groceries", "Food"));
    assert_eq!(txn.legs[0].qty.minor, -2000, "amount unchanged");
    assert!(app.status.as_ref().is_some_and(|s| !s.error && s.text.contains("saved")));
    // Esc closes the list, a second Esc the form: nothing changes
    keys(&mut app, "e");
    press(&mut app, KeyCode::Up);
    keys(&mut app, "bills");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(&app.modal, Some(Modal::Form(f)) if f.picker.is_none()));
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(app.db.transaction(id).unwrap().category, "Groceries");
}

#[test]
fn delete_asks_first() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    let before = app.txns.rows.len();
    keys(&mut app, "d");
    assert!(render(&mut app, 120, 40).contains("Delete transaction?"));
    keys(&mut app, "n");
    assert_eq!(app.txns.rows.len(), before, "n keeps it");
    keys(&mut app, "d");
    keys(&mut app, "y");
    assert_eq!(app.txns.rows.len(), before - 1);
}

#[test]
fn add_form_writes_and_reports_errors() {
    let mut app = app_with(sample());
    keys(&mut app, "3n");
    let Some(Modal::Form(form)) = &app.modal else { panic!("form open") };
    assert_eq!(form.date, "2025-02-28", "a past month: its last day");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Right); // March, the current month
    keys(&mut app, "n");
    let Some(Modal::Form(form)) = &app.modal else { panic!("form open") };
    assert_eq!(form.date, TODAY, "current month: today");
    // focus starts on the amount
    keys(&mut app, "12,5");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "groc"); // typing on Category opens the list, filtered
    press(&mut app, KeyCode::Enter); // first match; focus moves to Description
    keys(&mut app, "test");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "saved");
    assert_eq!(app.db.balance("Hype", "EUR", d(TODAY)).unwrap().to_string(), "4287.50");
    let added = app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap();
    assert_eq!((added[0].category.as_str(), added[0].subcategory.as_str(), added[0].description.as_str()), ("Groceries", "Diet", "test"));

    // a date in the closed opening year: the form stays open and shows the error
    keys(&mut app, "n");
    press(&mut app, KeyCode::Up); // account
    press(&mut app, KeyCode::Up); // date
    for _ in 0..10 {
        press(&mut app, KeyCode::Backspace);
    }
    keys(&mut app, "2024-06-01");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    keys(&mut app, "1");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "bills rent");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let err = match &app.modal { Some(Modal::Form(f)) => f.error.clone(), _ => None };
    assert_eq!(err.as_deref(), Some("year 2024 is closed"));
    assert!(render(&mut app, 120, 40).contains("year 2024 is closed"));
    // no category chosen: refused before writing
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "n");
    keys(&mut app, "5");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Form(f)) if f.error.as_deref().is_some_and(|e| e.contains("choose a category"))));
}

#[test]
fn transfer_between_own_accounts_from_the_form() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    press(&mut app, KeyCode::Right); // March
    keys(&mut app, "n");
    for _ in 0..3 {
        press(&mut app, KeyCode::Up); // to "Kind"
    }
    press(&mut app, KeyCode::Right); // Expense -> Income
    press(&mut app, KeyCode::Right); // -> Transfer
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down); // amount
    keys(&mut app, "40");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let t = &app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap()[0];
    assert_eq!(t.legs.len(), 2);
    assert_eq!(t.legs.iter().map(|l| l.qty.minor).sum::<i64>(), 0);
}

#[test]
fn search_and_filters() {
    let mut app = app_with(sample());
    keys(&mut app, "3m"); // whole year
    assert_eq!(app.txns.rows.len(), 8);
    keys(&mut app, "/rent");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.txns.rows.len(), 1);
    keys(&mut app, "x");
    keys(&mut app, "a");
    keys(&mut app, "direct");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.txns.account.as_deref(), Some("Directa"));
    assert_eq!(app.txns.rows.len(), 2, "transfer in and the trade");
    let screen = render(&mut app, 160, 40);
    assert!(screen.contains("2.000000 IE00BK5BQT80"), "trade shows the asset bought");
}

#[test]
fn unmatched_transfer_is_linked_from_the_accounts_tab() {
    let mut db = sample();
    unmatched_transfer(&mut db, "2025-03-01", "Hype", "-75", "ToBBVA");
    unmatched_transfer(&mut db, "2025-03-03", "BBVA", "75", "FromHype");
    let mut app = app_with(db);
    keys(&mut app, "4");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Unmatched transfers  ·  2") && screen.contains("1 possible other side"), "{screen}");
    keys(&mut app, "l");
    assert!(render(&mut app, 160, 45).contains("Resolve unmatched transfer"));
    press(&mut app, KeyCode::Enter);
    assert!(app.db.unmatched_transfers().unwrap().is_empty());
    assert!(render(&mut app, 160, 45).contains("every transfer has both sides"));
}

#[test]
fn missing_other_side_is_added_from_the_link_dialog() {
    let mut db = sample();
    db.add_account("Revolut", budgetbash_core::AccountKind::Bank, None).unwrap();
    for (date, qty) in [("2025-03-05", "-75"), ("2025-03-12", "-80")] {
        db.add_transaction(&budgetbash_core::NewTransaction {
            category: "Transfer".to_string(),
            subcategory: "Internal".to_string(),
            kind: budgetbash_core::CategoryKind::Transfer,
            description: "Revolut**8590* Dublin".to_string(),
            status: budgetbash_core::TxnStatus::Unmatched,
            source: "import:hype".to_string(),
            legs: vec![leg("Hype", "EUR", date, qty)],
        })
        .unwrap();
    }
    let hype_before = eur_balance(&db, "Hype");
    let mut app = app_with(db);
    keys(&mut app, "4");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Unmatched transfers  ·  2") && screen.contains("l to add it on another account"), "{screen}");

    // no candidate: the dialog opens on the "add" row with the account named in the description
    keys(&mut app, "l");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("◀ Revolut ▶") && screen.contains("Hype → Revolut  75.00  on 05/03/2025"), "{screen}");
    // ← → change the account, Esc writes nothing
    press(&mut app, KeyCode::Right);
    assert!(!render(&mut app, 160, 45).contains("◀ Revolut ▶"));
    press(&mut app, KeyCode::Left);
    keys(&mut app, "l"); // l again does not change the account
    assert!(render(&mut app, 160, 45).contains("◀ Revolut ▶"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.db.unmatched_transfers().unwrap().len(), 2);

    keys(&mut app, "l");
    press(&mut app, KeyCode::Enter);
    let left = app.db.unmatched_transfers().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].date, d("2025-03-12"), "the next one is now selected");
    keys(&mut app, "l");
    press(&mut app, KeyCode::Enter);
    assert!(app.db.unmatched_transfers().unwrap().is_empty());
    assert!(render(&mut app, 160, 45).contains("every transfer has both sides"));

    assert_eq!(eur_balance(&app.db, "Hype"), hype_before, "Hype legs untouched");
    assert_eq!(app.db.balance("Revolut", "EUR", d("2025-12-31")).unwrap().minor, 15500);
    let screen = { keys(&mut app, "3"); render(&mut app, 160, 45) };
    assert!(!screen.contains("Hype → ?"), "{screen}");
}

fn eur_balance(db: &Db, account: &str) -> i64 {
    db.balance(account, "EUR", d("2025-12-31")).unwrap().minor
}

#[test]
fn small_terminal_and_every_tab_render() {
    let mut app = app_with(sample());
    assert!(render(&mut app, 60, 20).contains("terminal too small"));
    for tab in ["1", "2", "3", "4", "?"] {
        keys(&mut app, tab);
        for (w, h) in [(80, 24), (120, 36), (200, 60)] {
            render(&mut app, w, h); // must not panic
        }
        press(&mut app, KeyCode::Esc);
        app.quit = false;
    }
}

#[test]
fn empty_database_renders() {
    let mut db = Db::create_in_memory().unwrap();
    db.add_asset("EUR", budgetbash_core::AssetKind::Currency, 2, "Euro").unwrap();
    let mut app = app_with(db);
    for tab in ["1", "2", "3", "4"] {
        keys(&mut app, tab);
        render(&mut app, 120, 36);
    }
}

/// Every tab on a copy of the real database (skipped when there is none).
#[test]
fn real_database_copy_renders_with_core_figures() {
    let real = Db::default_path();
    if !real.exists() {
        eprintln!("skipped: no {}", real.display());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("budget.db");
    std::fs::copy(&real, &copy).unwrap();
    let today = chrono::Local::now().date_naive();
    let mut app = App::new(Db::open(&copy).unwrap(), today).unwrap();
    let screen = render(&mut app, 160, 45);
    let nw = app.db.networth_at(today).unwrap().total();
    assert!(screen.contains(&fmt::eur(nw)));
    let filters = app.asset_filters.len();
    for _ in 0..filters {
        keys(&mut app, "a");
        render(&mut app, 160, 45);
    }
    for tab in ["2", "3", "4"] {
        keys(&mut app, tab);
        for _ in 0..14 {
            press(&mut app, KeyCode::Left);
            render(&mut app, 140, 40);
        }
    }
}

fn select(app: &mut App, id: i64) {
    let i = app.txns.rows.iter().position(|t| t.id == id).expect("row shown");
    app.txns.state.select(Some(i));
}

#[test]
fn category_list_puts_the_most_used_first() {
    let mut db = sample();
    for day in ["2025-03-01", "2025-03-02"] {
        flow(&mut db, day, "Hype", "-5", "Leisure", "Coffee");
    }
    let mut app = app_with(db);
    keys(&mut app, "3n");
    press(&mut app, KeyCode::Down); // Category
    press(&mut app, KeyCode::Enter);
    let Some(Modal::Form(form)) = &app.modal else { panic!("form open") };
    let options = &form.picker.as_ref().expect("list open").options;
    assert_eq!(options[0], "Leisure/Coffee", "3 uses");
    assert!(!options.iter().any(|o| o.starts_with("Income/")) || options.iter().position(|o| o == "Income/Salary") > Some(3));
    // Income lists the income categories first
    press(&mut app, KeyCode::Esc);
    for _ in 0..4 {
        press(&mut app, KeyCode::Up);
    }
    press(&mut app, KeyCode::Right); // Expense -> Income
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    let Some(Modal::Form(form)) = &app.modal else { panic!("form open") };
    assert_eq!(form.picker.as_ref().unwrap().options[0], "Income/Salary");
}

#[test]
fn edit_changes_amount_account_and_date_of_an_expense() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    let rent = app.txns.rows.iter().find(|t| t.subcategory == "Rent").unwrap().id;
    select(&mut app, rent);
    keys(&mut app, "e");
    let Some(Modal::Form(form)) = &app.modal else { panic!("form open") };
    assert_eq!((form.date.as_str(), form.amount.as_str(), form.category.as_str()), ("2025-02-03", "100.00", "Bills/Rent"));
    press(&mut app, KeyCode::Up); // Category
    press(&mut app, KeyCode::Up); // Amount
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace); // "100.00"
    }
    keys(&mut app, "110,5");
    press(&mut app, KeyCode::Up); // Account
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Up); // Date
    press(&mut app, KeyCode::Backspace);
    keys(&mut app, "5");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let t = app.db.transaction(rent).unwrap();
    assert_eq!((t.legs.len(), t.legs[0].date, t.legs[0].qty.minor), (1, d("2025-02-05"), -11050));
    assert_ne!(t.legs[0].account, "Hype");
    assert_eq!((t.category.as_str(), t.subcategory.as_str()), ("Bills", "Rent"));
}

#[test]
fn edit_moves_both_dates_of_a_transfer() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    let transfer = app.txns.rows.iter().find(|t| t.description == "to broker").unwrap().id;
    select(&mut app, transfer);
    keys(&mut app, "e");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("◂ Hype ▸") && screen.contains("◂ Directa ▸"), "{screen}");
    // unchanged date: both dates kept (04 and 05)
    press(&mut app, KeyCode::Enter);
    let t = app.db.transaction(transfer).unwrap();
    assert_eq!(t.legs.iter().map(|l| l.date).collect::<Vec<_>>(), vec![d("2025-02-04"), d("2025-02-05")]);
    // date +2 days: both move
    keys(&mut app, "e");
    for _ in 0..4 {
        press(&mut app, KeyCode::Up); // Description -> Date
    }
    press(&mut app, KeyCode::Backspace);
    keys(&mut app, "6");
    press(&mut app, KeyCode::Enter);
    let t = app.db.transaction(transfer).unwrap();
    assert_eq!(t.legs.iter().map(|l| l.date).collect::<Vec<_>>(), vec![d("2025-02-06"), d("2025-02-07")]);
    assert_eq!(t.legs.iter().map(|l| l.qty.minor).sum::<i64>(), 0);
}

#[test]
fn edit_of_an_imported_row_keeps_the_bank_fields() {
    let mut db = sample();
    let mut bank = leg("Hype", "EUR", "2025-03-03", "-12.40");
    bank.import_ref = Some("hype:row1".to_string());
    let mut txn = budgetbash_core::NewTransaction::flow("Uncategorized", "Uncategorized", "AMAZON", bank);
    txn.source = "import:hype".to_string();
    let id = db.add_transaction(&txn).unwrap();
    let mut app = app_with(db);
    keys(&mut app, "3");
    press(&mut app, KeyCode::Right); // March
    select(&mut app, id);
    keys(&mut app, "e");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("from Hype import"), "{screen}");
    // Uncategorized: focus is on Category
    press(&mut app, KeyCode::Enter);
    keys(&mut app, "groc food");
    press(&mut app, KeyCode::Enter);
    // focus skips the locked date, account and amount
    let field = |app: &App| match &app.modal {
        Some(Modal::Form(f)) => f.current_field(),
        _ => panic!("form open"),
    };
    use budgetbash_tui::app::Field;
    assert_eq!(field(&app), Field::Description);
    keys(&mut app, " order");
    press(&mut app, KeyCode::Up);
    assert_eq!(field(&app), Field::Category);
    press(&mut app, KeyCode::Up);
    assert_eq!(field(&app), Field::Kind);
    press(&mut app, KeyCode::Up);
    assert_eq!(field(&app), Field::Description, "wraps past the locked fields");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let t = app.db.transaction(id).unwrap();
    assert_eq!((t.category.as_str(), t.subcategory.as_str(), t.source.as_str()), ("Groceries", "Food", "import:hype"));
    assert_eq!((t.legs[0].date, t.legs[0].qty.minor, t.legs[0].import_ref.as_deref()), (d("2025-03-03"), -1240, Some("hype:row1")));
    assert_eq!(t.description, "AMAZON order");

    // turning it into a transfer keeps the bank leg and adds the other side
    keys(&mut app, "e");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(field(&app), Field::Kind);
    press(&mut app, KeyCode::Right); // Expense -> Transfer (Income is not allowed for a bank debit)
    press(&mut app, KeyCode::Enter);
    let t = app.db.transaction(id).unwrap();
    assert_eq!((t.kind, t.legs.len()), (budgetbash_core::CategoryKind::Transfer, 2));
    assert_eq!(t.legs[0].import_ref.as_deref(), Some("hype:row1"));
}

#[test]
fn edit_in_a_closed_year_is_read_only() {
    // the closed opening year: a message, no form
    let db = sample();
    db.conn().execute("UPDATE years SET closed = 1 WHERE year = 2025", []).unwrap();
    let mut app = app_with(db);
    keys(&mut app, "3e");
    assert!(app.modal.is_none());
    assert!(app.status.as_ref().is_some_and(|s| s.text.contains("year 2025 is closed")));
}

fn form(app: &App) -> &budgetbash_tui::app::TxnForm {
    match &app.modal {
        Some(Modal::Form(f)) => f,
        _ => panic!("form open, status {:?}", app.status.as_ref().map(|s| &s.text)),
    }
}

/// From the amount (where `n` starts) to Kind, then `right` presses on Kind, then down to Quantity.
fn new_trade(app: &mut App, right: usize) {
    keys(app, "n");
    for _ in 0..3 {
        press(app, KeyCode::Up);
    }
    for _ in 0..right {
        press(app, KeyCode::Right);
    }
    for _ in 0..4 {
        press(app, KeyCode::Down); // Date, Account, ETF, Quantity
    }
}

#[test]
fn buy_and_sell_an_etf_from_the_form() {
    let mut app = app_with(sample());
    keys(&mut app, "3");
    press(&mut app, KeyCode::Right); // March
    new_trade(&mut app, 3); // Expense -> Income -> Transfer -> Buy
    assert_eq!(form(&app).kind, budgetbash_tui::app::AddKind::Buy);
    assert_eq!(form(&app).accounts[form(&app).account], "Directa", "the broker holding ETFs");
    assert_eq!(form(&app).current_field(), budgetbash_tui::app::Field::Quantity);
    keys(&mut app, "1");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "150");
    let screen = render(&mut app, 160, 45);
    for expected in ["Vanguard FTSE All-World (IE00BK5BQT80)", "= 150.00 € per unit · last price 140.00 on 28/02/2025", "Directa cash after: 75.00 €"] {
        assert!(screen.contains(expected), "missing {expected:?}\n{screen}");
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let buy = &app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap()[0];
    assert_eq!((buy.category.as_str(), buy.subcategory.as_str(), buy.kind), ("Trade", "Buy", budgetbash_core::CategoryKind::Trade));
    let legs: Vec<(&str, &str, i64)> = buy.legs.iter().map(|l| (l.account.as_str(), l.asset.as_str(), l.qty.minor)).collect();
    assert_eq!(legs, vec![("Directa", "IE00BK5BQT80", 1_000_000), ("Directa", "EUR", -15000)]);
    let etf = &app.db.holdings(d(TODAY), &budgetbash_core::reports::AssetFilter::Kind(budgetbash_core::AssetKind::Etf)).unwrap()[0];
    assert_eq!((etf.qty.to_string(), etf.cost_basis), ("3.000000".to_string(), dec("425")));

    // selling more than held: shown in the form and refused on save
    new_trade(&mut app, 4); // -> Sell
    keys(&mut app, "5");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "700");
    assert!(render(&mut app, 160, 45).contains("Directa holds 3: cannot sell 5"));
    press(&mut app, KeyCode::Enter);
    assert!(form(&app).error.as_deref().is_some_and(|e| e.contains("cannot sell")), "{:?}", form(&app).error);
    press(&mut app, KeyCode::Esc);

    // a valid sell: realized at average cost 425 / 3
    new_trade(&mut app, 4);
    keys(&mut app, "1");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "160");
    assert!(render(&mut app, 160, 45).contains("held 3 · realized ≈ +18.33 at average cost 141.67"));
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let sales = app.db.sales(Period::Year(2025)).unwrap();
    assert_eq!((sales.len(), sales[0].gain.round_dp(2)), (1, dec("18.33")));
    keys(&mut app, "4");
    assert!(render(&mut app, 160, 45).contains("realized by sells so far"), "accounts tab");
    keys(&mut app, "1");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("realized +18"), "{screen}");
}

#[test]
fn edit_of_a_buy_opens_the_trade_form_and_crypto_stays_limited() {
    let mut db = sample();
    let swap = db
        .add_transaction(&budgetbash_core::NewTransaction {
            category: "Trade".to_string(),
            subcategory: "Buy".to_string(),
            kind: budgetbash_core::CategoryKind::Trade,
            description: "sol".to_string(),
            status: budgetbash_core::TxnStatus::Ok,
            source: "test".to_string(),
            legs: vec![leg("Bitget", "EUR", "2025-02-12", "0"), leg("Bitget", "SOL", "2025-02-12", "0.5")],
        })
        .unwrap();
    let mut app = app_with(db);
    keys(&mut app, "3");
    let trade = app.txns.rows.iter().find(|t| t.description == "Vanguard FTSE All-World").unwrap().id;
    select(&mut app, trade);
    keys(&mut app, "e");
    let f = form(&app);
    assert_eq!((f.kind, f.quantity.as_str(), f.amount.as_str()), (budgetbash_tui::app::AddKind::Buy, "2", "275.00"));
    // kind only switches between Buy and Sell
    for _ in 0..6 {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(form(&app).current_field(), budgetbash_tui::app::Field::Kind);
    press(&mut app, KeyCode::Right);
    assert_eq!(form(&app).kind, budgetbash_tui::app::AddKind::Sell);
    press(&mut app, KeyCode::Right);
    assert_eq!(form(&app).kind, budgetbash_tui::app::AddKind::Buy);
    // total 275 -> 280
    for _ in 0..5 {
        press(&mut app, KeyCode::Down); // Date, Account, ETF, Quantity, Total
    }
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace);
    }
    keys(&mut app, "280");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none(), "{:?}", app.status.as_ref().map(|s| &s.text));
    let t = app.db.transaction(trade).unwrap();
    assert_eq!(t.legs.iter().find(|l| l.asset == "EUR").unwrap().qty.minor, -28000);
    assert_eq!(t.legs.len(), 2);

    // a crypto trade keeps the limited form
    select(&mut app, swap);
    keys(&mut app, "e");
    assert!(form(&app).is_limited());
}

const HYPE_CSV: &str = "\u{feff}Data operazione,Data contabile,Iban,Tipologia,Nome,Descrizione,Importo ( € )
02/03/2025,02/03/2025,IT00X0000000000000000000000,Bonifico ordinario,ACME S.r.l.,ACCREDITO COMPETENZE MESE DI FEBBRAIO 2025,1811.00
03/03/2025,05/03/2025,IT00X0000000000000000000000,Pagamento,Lidl,LIDL 2502 TORINO,-35.33
04/03/2025,04/03/2025,IT00X0000000000000000000000,Bonifico ordinario,BBVA,GIROCONTO,-200
06/03/2025,08/03/2025,IT00X0000000000000000000000,Pagamento,Rimborso Shop,RIMBORSO ORDINE,12.50
";

const HYPE_PROFILE: &str = r#"
account = "Hype"
match_window_days = 3

[[rule]]
name = "^BBVA$"
transfer = "BBVA"

[[rule]]
description = "^ACCREDITO COMPETENZE"
direction = "in"
category = "Income"
subcategory = "Salary"

[[rule]]
name = "^lidl"
category = "Groceries"
subcategory = "Food"
"#;

/// The sample data in a database file (backups need a file), a Downloads folder with a Hype
/// export and another CSV, and a profile.
fn app_for_import() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let db_file = sample().backup(dir.path()).unwrap();
    let db = Db::open(&db_file).unwrap();
    let downloads = dir.path().join("Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("other.csv"), "a,b\n1,2\n").unwrap();
    std::fs::write(downloads.join("Lista movimenti Marzo.csv"), HYPE_CSV).unwrap();
    std::fs::write(dir.path().join("hype.toml"), HYPE_PROFILE).unwrap();
    let mut app = app_with(db);
    app.downloads = downloads;
    app.import_profile = dir.path().join("hype.toml");
    (dir, app)
}

#[test]
fn import_a_hype_csv_from_the_interface() {
    let (dir, mut app) = app_for_import();
    let before = app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap().len();
    keys(&mut app, "i");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Lista movimenti Marzo.csv") && screen.contains("Hype · 4 rows · 02/03–06/03/2025"), "{screen}");
    assert!(screen.contains("other.csv") && screen.contains("not a Hype export"), "{screen}");
    // the other file cannot be imported
    keys(&mut app, "other");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::ImportFile(f)) if f.error.as_deref().is_some_and(|e| e.contains("not a Hype export"))));
    for _ in 0..5 {
        press(&mut app, KeyCode::Backspace);
    }
    keys(&mut app, "marzo");
    press(&mut app, KeyCode::Enter);

    // the dry run: nothing written yet
    let screen = render(&mut app, 160, 45);
    for expected in ["4 new (1 uncategorized)", "NEW → Income/Salary", "NEW → transfer to BBVA", "UNMAPPED → Uncategorized", "→ account Hype"] {
        assert!(screen.contains(expected), "missing {expected:?}\n{screen}");
    }
    assert_eq!(app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap().len(), before);
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap().len(), before, "Esc writes nothing");

    // ⏎ ⏎ imports: rows written, backup made, file archived
    keys(&mut app, "i");
    keys(&mut app, "marzo");
    press(&mut app, KeyCode::Enter);
    let new = match &app.modal {
        Some(Modal::ImportPlan(r)) => r.count(|a| matches!(a, budgetbash_core::importer::Action::New { .. })),
        _ => panic!("dry run open"),
    };
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    let status = app.status.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    assert!(status.starts_with(&format!("imported {new}")) && status.contains("backup budget-"), "{status}");
    assert_eq!(app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap().len(), before + new);
    assert!(std::fs::read_dir(dir.path().join("backups")).unwrap().count() >= 1);
    let archived: Vec<_> = std::fs::read_dir(dir.path().join("imports/hype")).unwrap().collect();
    assert_eq!(archived.len(), 1);

    // the same file again: nothing to write
    keys(&mut app, "i");
    keys(&mut app, "marzo");
    press(&mut app, KeyCode::Enter);
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("nothing to write") && screen.contains("IMPORTED (already)"), "{screen}");
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(app.db.transactions(Period::Month(2025, 3), &Default::default()).unwrap().len(), before + new);
}

#[test]
fn import_by_typed_path_and_profile_errors() {
    let (dir, mut app) = app_for_import();
    let elsewhere = dir.path().join("elsewhere.csv");
    std::fs::write(&elsewhere, HYPE_CSV).unwrap();
    keys(&mut app, "i");
    keys(&mut app, &elsewhere.display().to_string());
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::ImportPlan(_))), "typed path accepted");
    press(&mut app, KeyCode::Esc);

    // a missing profile is reported in the dialog
    app.import_profile = dir.path().join("missing.toml");
    keys(&mut app, "i");
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&app.modal, Some(Modal::ImportFile(f)) if f.error.as_deref().is_some_and(|e| e.contains("missing.toml"))),
        "{:?}",
        app.modal.as_ref().map(|_| ())
    );
}
