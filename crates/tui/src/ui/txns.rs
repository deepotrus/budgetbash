//! Transactions tab: filterable list; change category, delete, add.

use budgetbash_core::importer::UNCATEGORIZED;
use budgetbash_core::{CategoryKind, Transaction, TxnStatus};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};
use ratatui::Frame;
use rust_decimal::Decimal;

use super::*;
use crate::app::App;
use crate::fmt::{self, month_name};

pub const WIDTHS: [Constraint; 6] = [
    Constraint::Length(6),
    Constraint::Length(10),
    Constraint::Length(20),
    Constraint::Length(12),
    Constraint::Length(24),
    Constraint::Min(10),
];

pub fn header() -> Row<'static> {
    let dim = Style::default().fg(DIM);
    Row::new([
        Cell::from("#").style(dim),
        Cell::from("date").style(dim),
        Cell::from("account").style(dim),
        Cell::from(Line::from("amount").right_aligned()).style(dim),
        Cell::from("category").style(dim),
        Cell::from("description").style(dim),
    ])
}

/// EUR total of a transaction as shown: the moved amount for transfers, the signed sum otherwise.
fn shown_amount(t: &Transaction) -> (String, Color) {
    let eur: Vec<_> = t.legs.iter().filter(|l| l.asset == "EUR").collect();
    match t.kind {
        CategoryKind::Transfer => {
            let moved: i64 = t.legs.iter().filter(|l| l.qty.minor > 0).map(|l| l.qty.minor).sum::<i64>()
                .max(t.legs.iter().filter(|l| l.qty.minor < 0).map(|l| -l.qty.minor).sum());
            let unit = t.legs.first().map(|l| l.qty.unit).unwrap_or(100);
            (fmt::amount(budgetbash_core::Amount::new(moved, unit)), BLUE)
        }
        _ if !eur.is_empty() => {
            let sum: i64 = eur.iter().map(|l| l.qty.minor).sum();
            let color = if t.kind == CategoryKind::Trade { CYAN } else if sum > 0 { GREEN } else { TEXT };
            (fmt::amount(budgetbash_core::Amount::new(sum, 100)), color)
        }
        _ => {
            let l = &t.legs[0];
            (format!("{} {}", l.qty, l.asset), CYAN)
        }
    }
}

/// "Hype → Revolut" for transfers, the account(s) otherwise.
fn accounts(t: &Transaction) -> String {
    let mut out: Vec<&str> = t.legs.iter().filter(|l| l.qty.minor < 0).map(|l| l.account.as_str()).collect();
    let mut into: Vec<&str> = t.legs.iter().filter(|l| l.qty.minor > 0).map(|l| l.account.as_str()).collect();
    out.dedup();
    into.dedup();
    if t.kind == CategoryKind::Transfer {
        let from = if out.is_empty() { "?".to_string() } else { out.join("+") };
        let to = if into.is_empty() { "?".to_string() } else { into.join("+") };
        format!("{from} → {to}")
    } else {
        let mut all: Vec<&str> = t.legs.iter().map(|l| l.account.as_str()).collect();
        all.dedup();
        all.join("+")
    }
}

pub fn txn_cells(t: &Transaction) -> Vec<Cell<'static>> {
    let (amount, color) = shown_amount(t);
    let uncategorized = t.category == UNCATEGORIZED;
    let unmatched = t.status == TxnStatus::Unmatched;
    let category = if uncategorized { "⚑ Uncategorized".to_string() } else { format!("{}/{}", t.category, t.subcategory) };
    let mut description = t.description.replace(|c: char| c.is_control(), " ");
    if t.kind == CategoryKind::Trade {
        let assets: Vec<String> = t.legs.iter().filter(|l| l.asset != "EUR").map(|l| format!("{} {}", l.qty, l.asset)).collect();
        description = format!("{}  {}", assets.join(", "), description);
    }
    vec![
        Cell::from(t.id.to_string()).style(Style::default().fg(DIM)),
        Cell::from(t.date().map(|d| d.format("%d/%m/%Y").to_string()).unwrap_or_default()).style(Style::default().fg(TEXT)),
        Cell::from(accounts(t)).style(Style::default().fg(if unmatched { YELLOW } else { TEXT })),
        Cell::from(Line::from(amount).right_aligned()).style(Style::default().fg(color)),
        Cell::from(category).style(Style::default().fg(if uncategorized { YELLOW } else { TEXT })),
        Cell::from(if unmatched { format!("⚠ other side missing  {description}") } else { description })
            .style(Style::default().fg(if unmatched { YELLOW } else { DIM })),
    ]
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    let [filters, table_area, totals] = Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area);

    let v = &app.txns;
    let period = if v.by_month { format!("{} {}", month_name(app.month), app.year) } else { app.year.to_string() };
    let chip = |label: &str, value: String, key: &str, active: bool| {
        vec![
            Span::styled(format!(" {label} "), Style::default().fg(DIM)),
            Span::styled(value, if active { Style::default().fg(Color::Black).bg(GOLD).bold() } else { Style::default().fg(TEXT) }),
            Span::styled(format!(" {key} "), Style::default().fg(FAINT)),
        ]
    };
    let mut spans = Vec::new();
    spans.extend(chip("period", period, "m", false));
    spans.extend(chip("account", v.account.clone().unwrap_or_else(|| "all".to_string()), "a", v.account.is_some()));
    let category = if v.only_uncategorized { "Uncategorized".to_string() } else { v.category.clone().unwrap_or_else(|| "all".to_string()) };
    spans.extend(chip("category", category, "c u", v.category.is_some() || v.only_uncategorized));
    let search = if v.searching { format!("{}▏", v.search) } else if v.search.is_empty() { "-".to_string() } else { v.search.clone() };
    spans.extend(chip("search", search, "/", v.searching || !v.search.is_empty()));
    frame.render_widget(Paragraph::new(Line::from(spans)), filters);

    let rows: Vec<Row> = v.rows.iter().map(|t| Row::new(txn_cells(t))).collect();
    let uncategorized = v.rows.iter().filter(|t| t.category == UNCATEGORIZED).count();
    let title = if uncategorized > 0 && !v.only_uncategorized {
        format!("Transactions  ·  {}  ·  ⚑ {uncategorized} uncategorized (u)", v.rows.len())
    } else {
        format!("Transactions  ·  {}", v.rows.len())
    };
    let table = Table::new(rows, WIDTHS)
        .header(header())
        .block(panel(title))
        .row_highlight_style(Style::default().bg(FAINT).bold())
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(table, table_area, &mut app.txns.state);

    // totals of the flows in the list
    let (mut inflow, mut outflow) = (0i64, 0i64);
    for t in app.txns.rows.iter().filter(|t| t.kind == CategoryKind::Flow) {
        for l in t.legs.iter().filter(|l| l.asset == "EUR") {
            if l.qty.minor > 0 {
                inflow += l.qty.minor;
            } else {
                outflow -= l.qty.minor;
            }
        }
    }
    let d = |m: i64| Decimal::new(m, 2);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" income ", Style::default().fg(DIM)),
            Span::styled(fmt::eur(d(inflow)), Style::default().fg(GREEN)),
            Span::styled("   expenses ", Style::default().fg(DIM)),
            Span::styled(fmt::eur(d(outflow)), Style::default().fg(RED)),
            Span::styled("   net ", Style::default().fg(DIM)),
            Span::styled(fmt::eur(d(inflow - outflow)), Style::default().fg(TEXT).bold()),
            Span::styled("   (transfers and trades excluded)", Style::default().fg(FAINT)),
        ])),
        totals,
    );
}
