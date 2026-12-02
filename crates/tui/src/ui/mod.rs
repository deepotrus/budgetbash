//! Drawing. Each tab has its own module; this one holds the frame (tabs, footer), the dialogs and
//! the small drawing helpers shared by the tabs.

mod accounts;
mod month;
mod txns;
mod year;

use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::app::{AddKind, App, Field, Modal, Picker, Tab};
use crate::fmt::{self, month_name};

pub use txns::txn_cells;

// Palette (dark background terminals; every color also has a text label next to it).
pub const GOLD: Color = Color::Rgb(224, 175, 104); // net worth
pub const BLUE: Color = Color::Rgb(122, 162, 247); // liquidity
pub const PURPLE: Color = Color::Rgb(187, 154, 247); // investments
pub const GREEN: Color = Color::Rgb(158, 206, 106); // income, gains
pub const RED: Color = Color::Rgb(247, 118, 142); // expenses, losses
pub const CYAN: Color = Color::Rgb(125, 207, 255); // invested
pub const YELLOW: Color = Color::Rgb(255, 199, 119); // attention
pub const DIM: Color = Color::Rgb(106, 114, 150);
pub const FAINT: Color = Color::Rgb(59, 66, 97);
pub const TEXT: Color = Color::Rgb(192, 202, 245);

pub const MIN_WIDTH: u16 = 80;
pub const MIN_HEIGHT: u16 = 24;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        let msg = format!("terminal too small: {}x{} (need {MIN_WIDTH}x{MIN_HEIGHT})", area.width, area.height);
        frame.render_widget(Paragraph::new(msg).alignment(Alignment::Center), area);
        return;
    }
    let [header, body, footer] = Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(area);
    draw_header(frame, app, header);
    match app.tab {
        Tab::Year => year::draw(frame, app, body),
        Tab::Month => month::draw(frame, app, body),
        Tab::Transactions => txns::draw(frame, app, body),
        Tab::Accounts => accounts::draw(frame, app, body),
    }
    draw_footer(frame, app, footer);
    if let Some(modal) = &app.modal {
        draw_modal(frame, app, modal, area);
    }
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let period = match app.tab {
        Tab::Year => format!("◀ {} ▶", app.year),
        Tab::Transactions if !app.txns.by_month => format!("◀ {} ▶", app.year),
        Tab::Accounts => format!("today {}", app.today.format("%d/%m/%Y")),
        _ => format!("◀ {} {} ▶", month_name(app.month), app.year),
    };
    let networth = app.accounts_data.as_ref().map(|a| fmt::eur(a.networth.total())).unwrap_or_default();
    let right = Line::from(vec![
        Span::styled(period, Style::default().fg(TEXT).bold()),
        Span::styled("   net worth ", Style::default().fg(DIM)),
        Span::styled(networth, Style::default().fg(GOLD).bold()),
        Span::raw(" "),
    ]);
    let right_width = right.width() as u16;
    let [left, right_area] = Layout::horizontal([Constraint::Min(0), Constraint::Length(right_width)]).areas(area);
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .enumerate()
        .map(|(i, t)| Line::from(vec![Span::styled(format!("{}", i + 1), Style::default().fg(DIM)), Span::raw(format!(" {}", t.title()))]))
        .collect();
    let tabs = Tabs::new(titles)
        .select(Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0))
        .style(Style::default().fg(DIM))
        .highlight_style(Style::default().fg(GOLD).bold())
        .divider(Span::styled("│", Style::default().fg(FAINT)));
    let [brand, tabs_area] = Layout::horizontal([Constraint::Length(12), Constraint::Min(0)]).areas(left);
    frame.render_widget(Paragraph::new(Line::from(Span::styled(" BudgetBash", Style::default().fg(GOLD).bold()))), brand);
    frame.render_widget(tabs, tabs_area);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), right_area);
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    if let Some(status) = &app.status {
        let style = if status.error { Style::default().fg(RED).bold() } else { Style::default().fg(GREEN) };
        frame.render_widget(Paragraph::new(Line::from(Span::styled(format!(" {}", status.text), style))), area);
        return;
    }
    let keys: &[(&str, &str)] = match app.tab {
        Tab::Year => &[("←→", "year"), ("↑↓", "category"), ("⏎", "its transactions"), ("a", "asset class")],
        Tab::Month => &[("←→", "month")],
        Tab::Transactions if app.txns.searching => &[("type", "search"), ("⏎", "done"), ("esc", "clear")],
        Tab::Transactions => &[
            ("←→", "period"),
            ("m", "month/year"),
            ("/", "search"),
            ("a", "account"),
            ("c", "category"),
            ("u", "uncategorized"),
            ("x", "clear"),
            ("e", "category"),
            ("d", "delete"),
            ("n", "new"),
        ],
        Tab::Accounts => &[("↑↓", "transfer"), ("l", "link"), ("n", "new"), ("p", "update prices")],
    };
    let mut spans = vec![Span::raw(" ")];
    for (k, what) in keys.iter().chain([("?", "help"), ("q", "quit")].iter()) {
        spans.push(Span::styled(*k, Style::default().fg(GOLD)));
        spans.push(Span::styled(format!(" {what}  "), Style::default().fg(DIM)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ---------------------------------------------------------------------------------- helpers

/// A bordered panel with a title.
pub fn panel(title: impl Into<String>) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(FAINT))
        .title(Span::styled(format!(" {} ", title.into()), Style::default().fg(TEXT).bold()))
}

/// A bordered panel with a styled title.
pub fn panel_line(title: Line<'static>) -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(Style::default().fg(FAINT)).title(title)
}

/// Horizontal bar cells with 1/8 precision: `width` cells for `value` of `max`.
pub fn bar_text(value: f64, max: f64, width: usize) -> String {
    const PARTS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    if max <= 0.0 || value <= 0.0 || width == 0 {
        return String::new();
    }
    let eighths = ((value / max).min(1.0) * width as f64 * 8.0).round() as usize;
    let mut out = "█".repeat(eighths / 8);
    out.push_str(PARTS[eighths % 8]);
    if out.is_empty() {
        out.push('▏'); // something visible for tiny values
    }
    out
}

/// Pad or cut to exactly `width` characters.
pub fn fit(text: &str, width: usize) -> String {
    let t = fmt::truncate(text, width);
    format!("{t:<width$}")
}

pub fn rfit(text: &str, width: usize) -> String {
    let t = fmt::truncate(text, width);
    format!("{t:>width$}")
}

/// Evenly spaced y-axis bounds and labels around the data.
pub fn y_axis(values: impl Iterator<Item = f64>, zero_based: bool) -> ([f64; 2], Vec<Span<'static>>) {
    let (mut lo, mut hi) = values.fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    if lo > hi {
        (lo, hi) = (0.0, 1.0);
    }
    if zero_based {
        lo = lo.min(0.0);
    }
    let pad = ((hi - lo) * 0.08).max(1.0);
    let lo = if zero_based && lo >= 0.0 { 0.0 } else { lo - pad };
    let hi = hi + pad;
    let labels = (0..=2)
        .map(|i| Span::styled(fmt::compact(lo + (hi - lo) * i as f64 / 2.0), Style::default().fg(DIM)))
        .collect();
    ([lo, hi], labels)
}

/// A centered rectangle of at most `w` x `h`.
fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let [v] = Layout::vertical([Constraint::Length(h.min(area.height))]).flex(Flex::Center).areas(area);
    let [r] = Layout::horizontal([Constraint::Length(w.min(area.width))]).flex(Flex::Center).areas(v);
    r
}

// ---------------------------------------------------------------------------------- dialogs

fn draw_modal(frame: &mut Frame, app: &App, modal: &Modal, area: Rect) {
    match modal {
        Modal::Help => draw_help(frame, area),
        Modal::ConfirmDelete { summary, .. } => {
            let r = centered(area, 70, 6);
            frame.render_widget(Clear, r);
            let text = vec![
                Line::from(Span::styled(fmt::truncate(summary, 64), Style::default().fg(TEXT))),
                Line::raw(""),
                Line::from(vec![
                    Span::styled("y", Style::default().fg(RED).bold()),
                    Span::raw(" delete    "),
                    Span::styled("n", Style::default().fg(GOLD).bold()),
                    Span::raw(" keep"),
                ]),
            ];
            frame.render_widget(Paragraph::new(text).block(panel("Delete transaction?").border_style(Style::default().fg(RED))), r);
        }
        Modal::Recategorize { txn_id, picker } => {
            let txn = app.txns.rows.iter().find(|t| t.id == *txn_id);
            let subtitle = txn.map(|t| format!("#{} {} — now {}/{}", t.id, fmt::truncate(&t.description, 36), t.category, t.subcategory));
            draw_picker(frame, area, picker, subtitle);
        }
        Modal::FilterAccount(p) | Modal::FilterCategory(p) => draw_picker(frame, area, p, None),
        Modal::Link { leg, candidates, selected } => {
            let r = centered(area, 84, candidates.len() as u16 + 7);
            frame.render_widget(Clear, r);
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("this side   ", Style::default().fg(DIM)),
                    Span::raw(format!("{}  {:<10} {:>10}  {}", leg.date, leg.account, fmt::amount(leg.qty), fmt::truncate(&leg.description, 34))),
                ]),
                Line::raw(""),
                Line::from(Span::styled("other side (opposite amount, nearest date first):", Style::default().fg(DIM))),
            ];
            for (i, c) in candidates.iter().enumerate() {
                let text = format!(
                    "{}  {:<10} {:>10}  {:>2}d  {}",
                    c.leg.date,
                    c.leg.account,
                    fmt::amount(c.leg.qty),
                    c.days_apart,
                    fmt::truncate(&c.leg.description, 30)
                );
                let style = if i == *selected { Style::default().fg(Color::Black).bg(GOLD) } else { Style::default().fg(TEXT) };
                lines.push(Line::from(Span::styled(format!(" {text} "), style)));
            }
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled("⏎ link   esc cancel", Style::default().fg(DIM))));
            frame.render_widget(Paragraph::new(lines).block(panel("Link transfer")), r);
        }
        Modal::Add(form) => {
            let fields = form.fields();
            let r = centered(area, 72, fields.len() as u16 + 7);
            frame.render_widget(Clear, r);
            let mut lines = Vec::new();
            for (i, field) in fields.iter().enumerate() {
                let active = i == form.field.min(fields.len() - 1);
                let (label, value, choice) = match field {
                    Field::Kind => ("Kind", match form.kind { AddKind::Expense => "Expense", AddKind::Income => "Income", AddKind::Transfer => "Transfer" }.to_string(), true),
                    Field::Date => ("Date", form.date.clone(), false),
                    Field::Account => (if form.kind == AddKind::Transfer { "From" } else { "Account" }, form.accounts[form.account].clone(), true),
                    Field::ToAccount => ("To", form.accounts[form.to_account].clone(), true),
                    Field::Amount => ("Amount €", form.amount.clone(), false),
                    Field::Category => ("Category", form.category.clone(), false),
                    Field::Description => ("Description", form.description.clone(), false),
                };
                let mut spans = vec![
                    Span::styled(if active { "› " } else { "  " }, Style::default().fg(GOLD)),
                    Span::styled(format!("{label:<12}"), Style::default().fg(if active { GOLD } else { DIM })),
                ];
                let value_style = if active { Style::default().fg(TEXT).add_modifier(Modifier::BOLD) } else { Style::default().fg(TEXT) };
                if choice {
                    spans.push(Span::styled(format!("◂ {value} ▸"), value_style));
                } else {
                    spans.push(Span::styled(value, value_style));
                    if active {
                        spans.push(Span::styled("▏", Style::default().fg(GOLD)));
                    }
                }
                if *field == Field::Category {
                    if let Some(s) = form.suggestion().filter(|s| **s != form.category) {
                        spans.push(Span::styled(format!("   → {s}"), Style::default().fg(DIM)));
                    }
                }
                lines.push(Line::from(spans));
            }
            lines.push(Line::raw(""));
            match &form.error {
                Some(e) => lines.push(Line::from(Span::styled(fmt::truncate(e, 68), Style::default().fg(RED)))),
                None => lines.push(Line::raw("")),
            }
            lines.push(Line::from(Span::styled("↑↓ field   ←→ choose / complete   ⏎ save   esc cancel", Style::default().fg(DIM))));
            frame.render_widget(Paragraph::new(lines).block(panel("New transaction (EUR)")), r);
        }
    }
}

fn draw_picker(frame: &mut Frame, area: Rect, picker: &Picker, subtitle: Option<String>) {
    let matches = picker.matches();
    let visible = 14usize;
    let r = centered(area, 60, (visible as u16) + 6);
    frame.render_widget(Clear, r);
    let mut lines = Vec::new();
    if let Some(s) = subtitle {
        lines.push(Line::from(Span::styled(fmt::truncate(&s, 56), Style::default().fg(DIM))));
    }
    lines.push(Line::from(vec![
        Span::styled("› ", Style::default().fg(GOLD)),
        Span::styled(picker.input.clone(), Style::default().fg(TEXT).bold()),
        Span::styled("▏", Style::default().fg(GOLD)),
    ]));
    let start = picker.selected.saturating_sub(visible - 1);
    for (i, option) in matches.iter().enumerate().skip(start).take(visible) {
        let style = if i == picker.selected { Style::default().fg(Color::Black).bg(GOLD) } else { Style::default().fg(TEXT) };
        lines.push(Line::from(Span::styled(format!(" {} ", fmt::truncate(option, 54)), style)));
    }
    if matches.is_empty() {
        lines.push(Line::from(Span::styled(" no match", Style::default().fg(RED))));
    }
    frame.render_widget(Paragraph::new(lines).block(panel(picker.title.clone())), r);
}

fn draw_help(frame: &mut Frame, area: Rect) {
    let r = centered(area, 74, 26);
    frame.render_widget(Clear, r);
    let rows: &[(&str, &str)] = &[
        ("1-4  tab", "switch tab (also Tab / Shift-Tab)"),
        ("←→   h l", "previous / next year or month"),
        ("r", "reload from the database"),
        ("q    esc", "quit"),
        ("", ""),
        ("Year", ""),
        ("↑↓", "select expense category (subcategories follow)"),
        ("⏎", "show that category's transactions"),
        ("a  A", "next / previous asset class for the investments panel"),
        ("", ""),
        ("Transactions", ""),
        ("m", "month or whole year"),
        ("/", "search description and category"),
        ("a  c  u  x", "filter account / category / only Uncategorized / clear"),
        ("e  ⏎", "change category"),
        ("d", "delete (open years only)"),
        ("n", "new transaction"),
        ("", ""),
        ("Accounts", ""),
        ("↑↓  l", "select an unmatched transfer, link it to the other side"),
        ("p", "update prices (network)"),
    ];
    let lines: Vec<Line> = rows
        .iter()
        .map(|(k, v)| {
            if v.is_empty() {
                Line::from(Span::styled(k.to_string(), Style::default().fg(TEXT).bold()))
            } else {
                Line::from(vec![Span::styled(format!("  {k:<12}"), Style::default().fg(GOLD)), Span::styled(v.to_string(), Style::default().fg(TEXT))])
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(panel("Keys  (any key closes)")), r);
}
