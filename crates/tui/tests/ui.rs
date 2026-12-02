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
    keys(&mut app, "groc food");
    let screen = render(&mut app, 160, 45);
    assert!(screen.contains("Groceries/Food"), "{screen}");
    press(&mut app, KeyCode::Enter);
    let txn = app.db.transaction(id).unwrap();
    assert_eq!((txn.category.as_str(), txn.subcategory.as_str()), ("Groceries", "Food"));
    assert!(app.status.as_ref().is_some_and(|s| !s.error));
    // Esc leaves the category unchanged
    keys(&mut app, "e");
    keys(&mut app, "bills");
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
    let Some(Modal::Add(form)) = &app.modal else { panic!("form open") };
    assert_eq!(form.date, "2025-02-28", "a past month: its last day");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Right); // March, the current month
    keys(&mut app, "n");
    let Some(Modal::Add(form)) = &app.modal else { panic!("form open") };
    assert_eq!(form.date, TODAY, "current month: today");
    // focus starts on the amount
    keys(&mut app, "12,5");
    press(&mut app, KeyCode::Down);
    keys(&mut app, "groc");
    press(&mut app, KeyCode::Right); // complete to the first match
    press(&mut app, KeyCode::Down);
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
    keys(&mut app, "Bills/Rent");
    press(&mut app, KeyCode::Enter);
    let err = match &app.modal { Some(Modal::Add(f)) => f.error.clone(), _ => None };
    assert_eq!(err.as_deref(), Some("year 2024 is closed"));
    assert!(render(&mut app, 120, 40).contains("year 2024 is closed"));
    // unknown category is refused before writing
    keys(&mut app, "x");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Add(f)) if f.error.as_deref().is_some_and(|e| e.contains("unknown category"))));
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
    press(&mut app, KeyCode::Left); // Expense -> Transfer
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
    assert!(render(&mut app, 160, 45).contains("Link transfer"));
    press(&mut app, KeyCode::Enter);
    assert!(app.db.unmatched_transfers().unwrap().is_empty());
    assert!(render(&mut app, 160, 45).contains("every transfer has both sides"));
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
