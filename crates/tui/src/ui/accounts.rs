//! Accounts tab: balances today, holdings, unmatched transfers, price ages.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use rust_decimal::Decimal;

use super::*;
use crate::app::{App, AccountsData, LINK_WINDOW_DAYS};
use crate::fmt::{eur, eur0, pct, signed0};

/// A price older than this is shown as stale.
const STALE_DAYS: i64 = 35;

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let Some(data) = &app.accounts_data else { return };
    let [left, right] = Layout::horizontal([Constraint::Percentage(48), Constraint::Min(0)]).areas(area);
    let unmatched_h = (data.unmatched.len() as u16 + 5).clamp(6, 14);
    let [balances, unmatched] = Layout::vertical([Constraint::Min(0), Constraint::Length(unmatched_h)]).areas(left);
    let n = data.holdings.len() as u16;
    let [holdings, allocation, prices] =
        Layout::vertical([Constraint::Length(n + 4 + u16::from(!data.realized.is_zero())), Constraint::Min(0), Constraint::Length((n + 2).max(3))]).areas(right);
    draw_balances(frame, app, data, balances);
    draw_unmatched(frame, app, data, unmatched);
    draw_holdings(frame, data, holdings);
    draw_allocation(frame, data, allocation);
    draw_prices(frame, app, data, prices);
}

fn draw_balances(frame: &mut Frame, app: &App, data: &AccountsData, area: Rect) {
    let block = panel(format!("Balances  ·  {}", app.today.format("%d/%m/%Y")));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let total = data.networth.total();
    let mut lines = vec![Line::from(Span::styled(
        format!(" {:<12}{:<14}{:>16}{:>14}{:>7}", "account", "asset", "quantity", "value €", "share"),
        Style::default().fg(DIM),
    ))];
    let mut last_account = "";
    for b in &data.balances {
        let account = if b.account == last_account { "" } else { b.account.as_str() };
        last_account = &b.account;
        let value = b.value.map(eur).unwrap_or_else(|| "no price".to_string());
        let share = match b.value {
            Some(v) if total > Decimal::ZERO => format!("{:.0}%", (v / total * Decimal::from(100)).round()),
            _ => String::new(),
        };
        let color = if b.asset == "EUR" { BLUE } else { PURPLE };
        lines.push(Line::from(vec![
            Span::styled(format!(" {}", fit(account, 12)), Style::default().fg(TEXT).bold()),
            Span::styled(fit(&b.asset, 14), Style::default().fg(DIM)),
            Span::styled(rfit(&if b.asset == "EUR" { String::new() } else { b.qty.to_string() }, 16), Style::default().fg(TEXT)),
            Span::styled(rfit(&value, 14), Style::default().fg(color)),
            Span::styled(rfit(&share, 7), Style::default().fg(DIM)),
        ]));
    }
    lines.push(Line::raw(""));
    let nw = &data.networth;
    for (label, value, color) in [("liquidity", nw.liquidity, BLUE), ("investments", nw.investments, PURPLE), ("net worth", nw.total(), GOLD)] {
        lines.push(Line::from(vec![
            Span::styled(format!(" {:<42}", label), Style::default().fg(DIM)),
            Span::styled(rfit(&eur(value), 14), Style::default().fg(color).bold()),
        ]));
    }
    if !nw.missing_prices.is_empty() {
        lines.push(Line::from(Span::styled(format!(" no price for {} (valued 0)", nw.missing_prices.join(", ")), Style::default().fg(YELLOW))));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_unmatched(frame: &mut Frame, app: &App, data: &AccountsData, area: Rect) {
    let color = if data.unmatched.is_empty() { FAINT } else { YELLOW };
    let block = panel(format!("Unmatched transfers  ·  {}", data.unmatched.len())).border_style(Style::default().fg(color));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if data.unmatched.is_empty() {
        frame.render_widget(Paragraph::new(Span::styled(" every transfer has both sides ✓", Style::default().fg(GREEN))), inner);
        return;
    }
    let mut lines = Vec::new();
    let visible = inner.height.saturating_sub(2) as usize;
    let start = app.unmatched_selected.saturating_sub(visible.saturating_sub(1));
    for (i, leg) in data.unmatched.iter().enumerate().skip(start).take(visible) {
        let text = format!(" {}  {:<9} {:>10}  {}", leg.date.format("%d/%m/%Y"), leg.account, fmt::amount(leg.qty), fmt::truncate(&leg.description, 30));
        let style = if i == app.unmatched_selected { Style::default().fg(Color::Black).bg(GOLD) } else { Style::default().fg(TEXT) };
        lines.push(Line::from(Span::styled(text, style)));
    }
    lines.push(Line::raw(""));
    let hint = match data.candidates.len() {
        0 => format!(" no other side within ±{LINK_WINDOW_DAYS} days: l to add it on another account"),
        n => format!(" {n} possible other side(s): l to link"),
    };
    lines.push(Line::from(Span::styled(hint, Style::default().fg(GREEN))));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_holdings(frame: &mut Frame, data: &AccountsData, area: Rect) {
    let block = panel("Holdings");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let name_w = (inner.width as usize).saturating_sub(1 + 12 + 11 + 10 + 10 + 9 + 9).clamp(6, 24);
    let mut lines = vec![Line::from(Span::styled(
        format!(" {}{:>12}{:>11}{:>10}{:>10}{:>9}{:>9}", fit("asset", name_w), "quantity", "price", "value", "paid", "gain", "return"),
        Style::default().fg(DIM),
    ))];
    let (mut tv, mut tc) = (Decimal::ZERO, Decimal::ZERO);
    for h in &data.holdings {
        let value = h.value.unwrap_or_default();
        tv += value;
        tc += h.cost_basis;
        let gain = value - h.cost_basis;
        let color = if gain >= Decimal::ZERO { GREEN } else { RED };
        let name = if h.kind == budgetbash_core::AssetKind::Crypto || h.name == h.asset { h.asset.clone() } else { h.name.clone() };
        lines.push(Line::from(vec![
            Span::styled(format!(" {}", fit(&name, name_w)), Style::default().fg(TEXT)),
            Span::styled(rfit(&h.qty.to_string(), 12), Style::default().fg(TEXT)),
            Span::styled(rfit(&h.price.map(|(_, c)| eur(c)).unwrap_or_else(|| "-".to_string()), 11), Style::default().fg(DIM)),
            Span::styled(rfit(&eur0(value), 10), Style::default().fg(PURPLE)),
            Span::styled(rfit(&eur0(h.cost_basis), 10), Style::default().fg(DIM)),
            Span::styled(rfit(&signed0(gain), 9), Style::default().fg(color)),
            Span::styled(rfit(&h.return_pct().map(pct).unwrap_or_else(|| "-".to_string()), 9), Style::default().fg(color)),
        ]));
    }
    let gain = tv - tc;
    let color = if gain >= Decimal::ZERO { GREEN } else { RED };
    lines.push(Line::from(vec![
        Span::styled(format!(" {}", fit("total", name_w + 23)), Style::default().fg(TEXT).bold()),
        Span::styled(rfit(&eur0(tv), 10), Style::default().fg(PURPLE).bold()),
        Span::styled(rfit(&eur0(tc), 10), Style::default().fg(DIM)),
        Span::styled(rfit(&signed0(gain), 9), Style::default().fg(color).bold()),
        Span::styled(rfit(&if tc > Decimal::ZERO { pct(gain / tc) } else { "-".to_string() }, 9), Style::default().fg(color).bold()),
    ]));
    if !data.realized.is_zero() {
        let color = if data.realized > Decimal::ZERO { GREEN } else { RED };
        lines.push(Line::from(vec![
            Span::styled(format!(" {}", fit("realized by sells so far (average cost)", name_w + 23 + 20)), Style::default().fg(DIM)),
            Span::styled(rfit(&signed0(data.realized), 9), Style::default().fg(color)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Where the money is: by account and by asset class.
fn draw_allocation(frame: &mut Frame, data: &AccountsData, area: Rect) {
    let block = panel("Allocation");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 3 {
        return;
    }
    let mut by_account: Vec<(String, Decimal)> = Vec::new();
    for b in &data.balances {
        let v = b.value.unwrap_or_default();
        match by_account.iter_mut().find(|(a, _)| *a == b.account) {
            Some((_, total)) => *total += v,
            None => by_account.push((b.account.clone(), v)),
        }
    }
    by_account.retain(|(_, v)| *v > Decimal::ZERO);
    by_account.sort_by_key(|x| std::cmp::Reverse(x.1));
    let mut by_class: Vec<(String, Decimal)> = vec![("Cash & banks".to_string(), data.networth.liquidity)];
    for kind in [budgetbash_core::AssetKind::Etf, budgetbash_core::AssetKind::Crypto] {
        let v: Decimal = data.holdings.iter().filter(|h| h.kind == kind).filter_map(|h| h.value).sum();
        if v > Decimal::ZERO {
            by_class.push((if kind == budgetbash_core::AssetKind::Etf { "ETF" } else { "Crypto" }.to_string(), v));
        }
    }
    by_class.sort_by_key(|x| std::cmp::Reverse(x.1));
    let [left, right] = Layout::horizontal([Constraint::Percentage(55), Constraint::Min(0)]).areas(inner);
    let head = |t: &str| Line::from(Span::styled(format!(" {t}"), Style::default().fg(DIM)));
    let mut l = vec![head("by account")];
    l.extend(super::year::bar_lines(&by_account, None, left.width as usize, left.height as usize - 1, BLUE));
    frame.render_widget(Paragraph::new(l), left);
    let mut r = vec![head("by class")];
    r.extend(super::year::bar_lines(&by_class, None, right.width as usize, right.height as usize - 1, PURPLE));
    frame.render_widget(Paragraph::new(r), right);
}

fn draw_prices(frame: &mut Frame, app: &App, data: &AccountsData, area: Rect) {
    let block = panel("Price dates  ·  p updates (network)");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut lines = Vec::new();
    for h in &data.holdings {
        let line = match h.price {
            Some((date, close)) => {
                let age = (app.today - date).num_days();
                let color = if age > STALE_DAYS { RED } else if age > 7 { YELLOW } else { GREEN };
                Line::from(vec![
                    Span::styled(format!(" {}", fit(&h.asset, 14)), Style::default().fg(TEXT)),
                    Span::styled(format!("{}  ", date.format("%d/%m/%Y")), Style::default().fg(DIM)),
                    Span::styled(rfit(&format!("{age} days"), 9), Style::default().fg(color)),
                    Span::styled(rfit(&eur(close), 12), Style::default().fg(TEXT)),
                ])
            }
            None => Line::from(Span::styled(format!(" {}  no price", fit(&h.asset, 14)), Style::default().fg(RED))),
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}
