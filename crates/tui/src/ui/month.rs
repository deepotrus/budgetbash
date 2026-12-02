//! Month tab: daily spending, cumulative spending against the 12-month average pace, each
//! category against its 12-month average, and the month's transactions.

use chrono::Datelike;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Bar, BarChart, BarGroup, Chart, Dataset, GraphType, LegendPosition, Paragraph, Row, Table};
use ratatui::Frame;
use rust_decimal::Decimal;

use super::*;
use crate::app::{App, MonthData};
use crate::fmt::{eur0, f64_of, pct, pct0};

/// `3.535` -> `+354%`.
fn signed_pct0(ratio: Decimal) -> String {
    let p = pct0(ratio);
    if ratio > Decimal::ZERO { format!("+{p}") } else { p }
}

const MUTED_RED: Color = Color::Rgb(150, 92, 112);

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let Some(data) = &app.month_data else { return };
    let [kpi, top, bottom] =
        Layout::vertical([Constraint::Length(1), Constraint::Percentage(58), Constraint::Min(0)]).areas(area);
    draw_kpis(frame, data, kpi);
    let [left, right] = Layout::horizontal([Constraint::Percentage(55), Constraint::Min(0)]).areas(top);
    let [daily, cumulative] = Layout::vertical([Constraint::Percentage(50), Constraint::Min(0)]).areas(left);
    draw_daily(frame, data, daily);
    draw_cumulative(frame, data, cumulative);
    draw_vs_average(frame, data, right);
    draw_transactions(frame, data, bottom);
}

fn draw_kpis(frame: &mut Frame, data: &MonthData, area: Rect) {
    let income = data.cashflow.income.to_decimal();
    let expense = data.cashflow.expense.to_decimal();
    let average = data.average_total().to_decimal();
    let label = |t: &str| Span::styled(t.to_string(), Style::default().fg(DIM));
    let sep = || Span::styled("  │  ", Style::default().fg(FAINT));
    let mut spans = vec![
        Span::raw(" "),
        label("income "),
        Span::styled(eur0(income), Style::default().fg(GREEN)),
        sep(),
        label("expenses "),
        Span::styled(eur0(expense), Style::default().fg(RED).bold()),
    ];
    if average > Decimal::ZERO {
        let change = (expense - average) / average;
        spans.push(label(&format!(" (avg {}, ", eur0(average))));
        spans.push(Span::styled(pct(change), Style::default().fg(if change > Decimal::ZERO { RED } else { GREEN })));
        spans.push(label(")"));
    }
    spans.extend([sep(), label("saved "), Span::styled(eur0(income - expense), Style::default().fg(TEXT))]);
    if let Some(rate) = data.cashflow.saving_rate() {
        spans.push(label(&format!(" ({})", pct0(rate))));
    }
    spans.extend([sep(), label("invested "), Span::styled(eur0(data.cashflow.invested.to_decimal()), Style::default().fg(CYAN))]);
    if let Some((day, amount)) = data.daily.iter().max_by_key(|(_, a)| a.minor).filter(|(_, a)| a.minor > 0) {
        spans.extend([sep(), label("top day "), Span::styled(format!("{} {}", day.format("%d/%m"), eur0(amount.to_decimal())), Style::default().fg(TEXT))]);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_daily(frame: &mut Frame, data: &MonthData, area: Rect) {
    let days = data.daily.len().max(1);
    let avg_day = f64_of(data.average_total().to_decimal()) / days as f64;
    let block = panel(format!("Daily spending  ·  {} {}", fmt::month_name(data.month), data.year)).title_bottom(Line::from(vec![
        Span::styled(" ■", Style::default().fg(RED)),
        Span::styled(format!(" above the average day ({}) ", eur0(Decimal::from_f64_retain(avg_day).unwrap_or_default())), Style::default().fg(DIM)),
    ]));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let gap = if w >= days * 3 { 1 } else { 0 };
    let bar_width = ((w + gap) / days).saturating_sub(gap).max(1) as u16;
    let max = data.daily.iter().map(|(_, a)| (a.minor.max(0) / 100) as u64).max().unwrap_or(1).max(1);
    let bars: Vec<Bar> = data
        .daily
        .iter()
        .map(|(d, a)| {
            let euros = a.minor.max(0) as f64 / 100.0;
            let color = if *d > data.last_day { FAINT } else if euros > avg_day { RED } else { MUTED_RED };
            let day = d.day();
            let label = if bar_width >= 2 && (day == 1 || day.is_multiple_of(5)) { day.to_string() } else { String::new() };
            Bar::default()
                .value(euros.round() as u64)
                .style(Style::default().fg(color))
                .text_value(String::new())
                .label(Line::from(Span::styled(label, Style::default().fg(DIM))))
        })
        .collect();
    let used = (days as u16 * (bar_width + gap as u16)).saturating_sub(gap as u16).min(inner.width);
    let area = Rect { x: inner.x + (inner.width - used) / 2, width: used, ..inner };
    let chart = BarChart::default().data(BarGroup::default().bars(&bars)).bar_width(bar_width).bar_gap(gap as u16).max(max);
    frame.render_widget(chart, area);
}

fn draw_cumulative(frame: &mut Frame, data: &MonthData, area: Rect) {
    let days = data.daily.len() as f64;
    let mut sum = 0.0;
    let actual: Vec<(f64, f64)> = std::iter::once((0.0, 0.0))
        .chain(data.daily.iter().filter(|(d, _)| *d <= data.last_day).map(|(d, a)| {
            sum += a.minor as f64 / 100.0;
            (d.day() as f64, sum)
        }))
        .collect();
    let avg = f64_of(data.average_total().to_decimal());
    let pace = [(0.0, 0.0), (days, avg)];
    let (bounds, ylabels) = y_axis(actual.iter().chain(&pace).map(|p| p.1), true);
    let xlabels: Vec<Span> = ["1", "8", "15", "22"]
        .iter()
        .map(|s| s.to_string())
        .chain([format!("{}", data.daily.len())])
        .map(|s| Span::styled(s, Style::default().fg(DIM)))
        .collect();
    let chart = Chart::new(vec![
        Dataset::default().name("12-month average pace").marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(DIM)).data(&pace),
        Dataset::default().name("this month").marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(RED)).data(&actual),
    ])
    .block(panel(format!("Cumulative spending  ·  {} so far", eur0(Decimal::from_f64_retain(sum).unwrap_or_default().round_dp(2)))))
    .x_axis(Axis::default().bounds([0.0, days]).labels(xlabels).style(Style::default().fg(FAINT)))
    .y_axis(Axis::default().bounds(bounds).labels(ylabels).style(Style::default().fg(FAINT)))
    .legend_position(Some(LegendPosition::TopLeft))
    .hidden_legend_constraints((Constraint::Ratio(1, 1), Constraint::Ratio(1, 1)));
    frame.render_widget(chart, area);
}

fn draw_vs_average(frame: &mut Frame, data: &MonthData, area: Rect) {
    let block = panel("Categories vs 12-month average").title_bottom(Line::from(vec![
        Span::styled(" █", Style::default().fg(RED)),
        Span::styled(" above  ", Style::default().fg(DIM)),
        Span::styled("█", Style::default().fg(GREEN)),
        Span::styled(" below  ", Style::default().fg(DIM)),
        Span::styled("┃", Style::default().fg(TEXT)),
        Span::styled(" average ", Style::default().fg(DIM)),
    ]));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let name_w = 12.min(w / 3);
    let num_w = 7;
    let chg_w = 8;
    let bar_w = w.saturating_sub(name_w + 2 * num_w + chg_w + 3);
    let max = data
        .vs_average
        .iter()
        .map(|c| c.this_month.minor.max(c.average.minor))
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let mut lines = vec![Line::from(Span::styled(
        format!("{}{}{}{}", " ".repeat(name_w + bar_w + 2), rfit("month", num_w), rfit("avg", num_w), rfit("change", chg_w)),
        Style::default().fg(DIM),
    ))];
    for c in data.vs_average.iter().take(inner.height.saturating_sub(1) as usize) {
        let this = c.this_month.minor as f64;
        let avg = c.average.minor as f64;
        let color = if this > avg { RED } else { GREEN };
        let filled = ((this / max) * bar_w as f64).round() as usize;
        let marker = (((avg / max) * bar_w as f64).round() as usize).min(bar_w.saturating_sub(1));
        let mut spans = vec![Span::styled(format!(" {}", fit(&c.category, name_w)), Style::default().fg(TEXT)), Span::raw(" ")];
        for i in 0..bar_w {
            if avg > 0.0 && i == marker {
                spans.push(Span::styled("┃", Style::default().fg(TEXT).bold()));
            } else if i < filled {
                spans.push(Span::styled("█", Style::default().fg(color)));
            } else {
                spans.push(Span::styled("·", Style::default().fg(FAINT)));
            }
        }
        let change = c.change().map(signed_pct0).unwrap_or_else(|| "new".to_string());
        spans.extend([
            Span::styled(rfit(&eur0(c.this_month.to_decimal()), num_w), Style::default().fg(TEXT)),
            Span::styled(rfit(&eur0(c.average.to_decimal()), num_w), Style::default().fg(DIM)),
            Span::styled(rfit(&change, chg_w), Style::default().fg(color)),
        ]);
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_transactions(frame: &mut Frame, data: &MonthData, area: Rect) {
    let rows: Vec<Row> = data.transactions.iter().map(|t| Row::new(txn_cells(t))).collect();
    let table = Table::new(rows, txns::WIDTHS)
        .header(txns::header())
        .block(panel(format!("Transactions  ·  {}  (tab 3 to edit)", data.transactions.len())));
    frame.render_widget(table, area);
}
