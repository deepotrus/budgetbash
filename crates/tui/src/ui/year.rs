//! Year tab: net worth growth, monthly cashflow, expenses by category and subcategory,
//! investments by asset class.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Bar, BarChart, BarGroup, Chart, Dataset, GraphType, LegendPosition, Paragraph};
use ratatui::Frame;
use rust_decimal::Decimal;

use super::*;
use crate::app::{App, YearData};
use crate::fmt::{eur0, f64_of, pct, pct0, signed0};

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let Some(data) = &app.year_data else { return };
    let [kpi, top, bottom] =
        Layout::vertical([Constraint::Length(1), Constraint::Percentage(52), Constraint::Min(0)]).areas(area);
    draw_kpis(frame, data, kpi);
    let [nw, cash] = Layout::horizontal([Constraint::Percentage(56), Constraint::Min(0)]).areas(top);
    draw_networth(frame, data, nw);
    draw_cashflow(frame, app, data, cash);
    let [exp, sub, inv] =
        Layout::horizontal([Constraint::Percentage(28), Constraint::Percentage(24), Constraint::Min(0)]).areas(bottom);
    draw_expenses(frame, app, data, exp);
    draw_subexpenses(frame, app, data, sub);
    draw_investments(frame, app, data, inv);
}

fn draw_kpis(frame: &mut Frame, data: &YearData, area: Rect) {
    let start = data.start.total();
    let end = data.end_point.total();
    let growth = end - start;
    let income = data.total_income().to_decimal();
    let expense = data.total_expense().to_decimal();
    let saved = income - expense;
    let label = |t: &str| Span::styled(t.to_string(), Style::default().fg(DIM));
    let sep = || Span::styled("  │  ", Style::default().fg(FAINT));
    let mut spans = vec![
        Span::raw(" "),
        label("net worth "),
        Span::styled(eur0(start), Style::default().fg(TEXT)),
        label(" → "),
        Span::styled(eur0(end), Style::default().fg(GOLD).bold()),
        Span::raw("  "),
        Span::styled(signed0(growth), Style::default().fg(if growth >= Decimal::ZERO { GREEN } else { RED }).bold()),
    ];
    if start > Decimal::ZERO {
        spans.push(label(&format!(" ({})", pct(growth / start))));
    }
    spans.extend([
        sep(),
        label("income "),
        Span::styled(eur0(income), Style::default().fg(GREEN)),
        sep(),
        label("expenses "),
        Span::styled(eur0(expense), Style::default().fg(RED)),
        sep(),
        label("saved "),
        Span::styled(eur0(saved), Style::default().fg(TEXT)),
    ]);
    if income > Decimal::ZERO {
        spans.push(label(&format!(" ({})", pct0(saved / income))));
    }
    spans.extend([sep(), label("invested "), Span::styled(eur0(data.total_invested().to_decimal()), Style::default().fg(CYAN))]);
    if !data.realized.is_zero() {
        let color = if data.realized > Decimal::ZERO { GREEN } else { RED };
        spans.extend([sep(), label("realized "), Span::styled(signed0(data.realized), Style::default().fg(color))]);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_networth(frame: &mut Frame, data: &YearData, area: Rect) {
    let h = &data.history;
    if h.is_empty() {
        frame.render_widget(Paragraph::new("no data").block(panel("Net worth")), area);
        return;
    }
    let pts = |f: &dyn Fn(&budgetbash_core::reports::NetworthPoint) -> Decimal| -> Vec<(f64, f64)> {
        h.iter().enumerate().map(|(i, p)| (i as f64, f64_of(f(p)))).collect()
    };
    let total = pts(&|p| p.total());
    let liquidity = pts(&|p| p.liquidity);
    let investments = pts(&|p| p.investments);
    let checkpoints: Vec<(f64, f64)> =
        h.iter().enumerate().filter(|(_, p)| data.checkpoints.contains(&p.date)).map(|(i, p)| (i as f64, f64_of(p.total()))).collect();
    let (bounds, ylabels) = y_axis(total.iter().chain(&liquidity).chain(&investments).map(|p| p.1), true);

    // the selected year as a window between two vertical lines
    let start_x = h.iter().position(|p| p.date >= data.start.date).unwrap_or(0) as f64;
    let end_x = h.iter().rposition(|p| p.date <= data.end).unwrap_or(h.len() - 1) as f64;
    let left = [(start_x, bounds[0]), (start_x, bounds[1])];
    let right = [(end_x, bounds[0]), (end_x, bounds[1])];

    let n = h.len().max(2) - 1;
    let xlabels: Vec<Span> = (0..=4)
        .map(|k| {
            let p = &h[(k * n / 4).min(h.len() - 1)];
            Span::styled(format!("{} {:02}", fmt::month_name(chrono::Datelike::month(&p.date)), chrono::Datelike::year(&p.date) % 100), Style::default().fg(DIM))
        })
        .collect();
    let datasets = vec![
        Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(FAINT)).data(&left),
        Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(FAINT)).data(&right),
        Dataset::default().name("liquidity").marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(BLUE)).data(&liquidity),
        Dataset::default().name("investments").marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(PURPLE)).data(&investments),
        Dataset::default().name("net worth").marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(GOLD)).data(&total),
        Dataset::default().name("verified 31/12").marker(Marker::Dot).graph_type(GraphType::Scatter).style(Style::default().fg(GREEN).bold()).data(&checkpoints),
    ];
    let title = format!("Net worth since {}  ·  {} highlighted", h[0].date.format("%b %Y"), data.year);
    let chart = Chart::new(datasets)
        .block(panel(title))
        .x_axis(Axis::default().bounds([0.0, n as f64]).labels(xlabels).style(Style::default().fg(FAINT)))
        .y_axis(Axis::default().bounds(bounds).labels(ylabels).style(Style::default().fg(FAINT)))
        .legend_position(Some(LegendPosition::TopLeft))
        .hidden_legend_constraints((Constraint::Ratio(1, 1), Constraint::Ratio(1, 1)));
    frame.render_widget(chart, area);
}

fn draw_cashflow(frame: &mut Frame, app: &App, data: &YearData, area: Rect) {
    let title = Line::from(vec![
        Span::styled(format!(" Cashflow {}  ", data.year), Style::default().fg(TEXT).bold()),
        Span::styled("■", Style::default().fg(GREEN)),
        Span::styled(" in ", Style::default().fg(DIM)),
        Span::styled("■", Style::default().fg(RED)),
        Span::styled(" out ", Style::default().fg(DIM)),
        Span::styled("■", Style::default().fg(CYAN)),
        Span::styled(" invested ", Style::default().fg(DIM)),
    ]);
    let block = panel_line(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // one column per month, shared by the bars and the numbers under them; the numbers need
    // 5 characters per month and are left out on narrow terminals
    let show_table = inner.width >= 6 + 12 * 5;
    let [bars_area, table_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(if show_table { 4 } else { 0 })]).areas(inner);
    let lw: u16 = if show_table { 6 } else { 0 };
    let cw = (inner.width.saturating_sub(lw) / 12).max(3);
    let bar_width = ((cw - 1) / 3).max(1);
    let group_gap = cw.saturating_sub(3 * bar_width);
    let bars_area = Rect { x: bars_area.x + lw, width: (cw * 12).min(bars_area.width.saturating_sub(lw)), ..bars_area };

    let euros = |a: budgetbash_core::Amount| (a.minor.max(0) / 100) as u64;
    let max = data.cashflow.iter().map(|m| euros(m.income).max(euros(m.expense)).max(euros(m.invested))).max().unwrap_or(1).max(1);
    let mut chart = BarChart::default().bar_width(bar_width).bar_gap(0).group_gap(group_gap).max(max);
    let groups: Vec<Vec<Bar>> = data
        .cashflow
        .iter()
        .map(|m| {
            vec![
                Bar::default().value(euros(m.income)).style(Style::default().fg(GREEN)).text_value(String::new()),
                Bar::default().value(euros(m.expense)).style(Style::default().fg(RED)).text_value(String::new()),
                Bar::default().value(euros(m.invested)).style(Style::default().fg(CYAN)).text_value(String::new()),
            ]
        })
        .collect();
    for (m, bars) in data.cashflow.iter().zip(&groups) {
        let label = fmt::month_name(m.month)[..if cw >= 4 { 3 } else { 1 }].to_string();
        chart = chart.data(BarGroup::default().label(Line::from(Span::styled(label, Style::default().fg(DIM)))).bars(bars));
    }
    frame.render_widget(chart, bars_area);

    let (cw, lw) = (cw as usize, lw as usize);
    let current = (data.year, app.today.year_month());
    let future = |m: u32| (current.0, m) > (current.1 .0, current.1 .1);
    let row = |name: &str, color, f: &dyn Fn(&budgetbash_core::reports::MonthCashflow) -> String| {
        let mut spans = vec![Span::styled(fit(name, lw), Style::default().fg(DIM))];
        for m in &data.cashflow {
            let text = if future(m.month) { "·".to_string() } else { f(m) };
            spans.push(Span::styled(fit(&text, cw), Style::default().fg(color)));
        }
        Line::from(spans)
    };
    let k = |a: budgetbash_core::Amount| if a.is_zero() { "-".to_string() } else { fmt::compact(f64_of(a.to_decimal())) };
    let lines = vec![
        row("in", GREEN, &|m| k(m.income)),
        row("out", RED, &|m| k(m.expense)),
        row("inv", CYAN, &|m| k(m.invested)),
        row("saved", TEXT, &|m| m.saving_rate().map(pct0).unwrap_or_else(|| "-".to_string())),
    ];
    frame.render_widget(Paragraph::new(lines), table_area);
}

trait YearMonth {
    fn year_month(&self) -> (i32, u32);
}
impl YearMonth for chrono::NaiveDate {
    fn year_month(&self) -> (i32, u32) {
        (chrono::Datelike::year(self), chrono::Datelike::month(self))
    }
}

/// Category bars: name, bar, amount, share. The selected row is marked.
pub(super) fn bar_lines(items: &[(String, Decimal)], selected: Option<usize>, width: usize, height: usize, color: ratatui::style::Color) -> Vec<Line<'static>> {
    let total: Decimal = items.iter().map(|(_, v)| *v).sum();
    let max = items.iter().map(|(_, v)| f64_of(*v)).fold(0.0, f64::max);
    let name_w = 12.min(width / 3);
    let num_w = 7;
    let pct_w = 4;
    let bar_w = width.saturating_sub(name_w + num_w + pct_w + 4);
    let start = selected.map(|s| s.saturating_sub(height.saturating_sub(1))).unwrap_or(0);
    items
        .iter()
        .enumerate()
        .skip(start)
        .take(height)
        .map(|(i, (name, value))| {
            let is_sel = selected == Some(i);
            let name_style = if is_sel { Style::default().fg(GOLD).bold() } else { Style::default().fg(TEXT) };
            let share = if total > Decimal::ZERO { pct0(*value / total) } else { String::new() };
            Line::from(vec![
                Span::styled(if is_sel { "▶" } else { " " }, Style::default().fg(GOLD)),
                Span::styled(fit(name, name_w), name_style),
                Span::raw(" "),
                Span::styled(fit(&bar_text(f64_of(*value), max, bar_w), bar_w), Style::default().fg(if is_sel { GOLD } else { color })),
                Span::raw(" "),
                Span::styled(rfit(&eur0(*value), num_w), Style::default().fg(TEXT)),
                Span::styled(rfit(&share, pct_w + 1), Style::default().fg(DIM)),
            ])
        })
        .collect()
}

fn draw_expenses(frame: &mut Frame, app: &App, data: &YearData, area: Rect) {
    let total: Decimal = data.expenses.iter().map(|e| e.total.to_decimal()).sum();
    let block = panel(format!("Expenses {}  ·  {}", data.year, eur0(total)));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let items: Vec<(String, Decimal)> = data.expenses.iter().map(|e| (e.name.clone(), e.total.to_decimal())).collect();
    if items.is_empty() {
        frame.render_widget(Paragraph::new(Span::styled(" no expenses", Style::default().fg(DIM))), inner);
        return;
    }
    let lines = bar_lines(&items, Some(app.expense_selected), inner.width as usize, inner.height as usize, RED);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_subexpenses(frame: &mut Frame, app: &App, data: &YearData, area: Rect) {
    let Some(cat) = data.expenses.get(app.expense_selected) else {
        frame.render_widget(panel("Subcategories"), area);
        return;
    };
    let block = panel(format!("{} ▸ subcategories", cat.name));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let items: Vec<(String, Decimal)> = data.subexpenses.iter().map(|e| (e.name.clone(), e.total.to_decimal())).collect();
    let [list, foot] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    frame.render_widget(Paragraph::new(bar_lines(&items, None, list.width as usize, list.height as usize, PURPLE)), list);
    let months = if data.year == app.today.year_month().0 { app.today.year_month().1 } else { 12 };
    let per_month = cat.total.to_decimal() / Decimal::from(months.max(1));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ≈ ", Style::default().fg(DIM)),
            Span::styled(eur0(per_month), Style::default().fg(TEXT)),
            Span::styled(" / month", Style::default().fg(DIM)),
        ])),
        foot,
    );
}

fn draw_investments(frame: &mut Frame, app: &App, data: &YearData, area: Rect) {
    let (label, _) = &app.asset_filters[app.asset_filter];
    let title = Line::from(vec![
        Span::styled(" Investments ", Style::default().fg(TEXT).bold()),
        Span::styled("◂ ", Style::default().fg(DIM)),
        Span::styled(label.clone(), Style::default().fg(PURPLE).bold()),
        Span::styled(" ▸ ", Style::default().fg(DIM)),
        Span::styled("(a)  ", Style::default().fg(DIM)),
        Span::styled("━", Style::default().fg(PURPLE)),
        Span::styled(" value ", Style::default().fg(DIM)),
        Span::styled("━", Style::default().fg(DIM)),
        Span::styled(" paid in ", Style::default().fg(DIM)),
    ]);
    let block = panel_line(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = data.holdings.len() as u16 + u16::from(!data.realized.is_zero());
    let [chart_area, table_area] = Layout::vertical([Constraint::Min(4), Constraint::Length(rows + 2)]).areas(inner);

    let value: Vec<(f64, f64)> = data.investments.iter().enumerate().map(|(i, p)| (i as f64, f64_of(p.value))).collect();
    let cost: Vec<(f64, f64)> = data.investments.iter().enumerate().map(|(i, p)| (i as f64, f64_of(p.cost_basis))).collect();
    if value.len() >= 2 {
        let (bounds, ylabels) = y_axis(value.iter().chain(&cost).map(|p| p.1), false);
        let n = (value.len() - 1) as f64;
        let first = &data.investments[0].date;
        let last = &data.investments[data.investments.len() - 1].date;
        let xlabels = vec![
            Span::styled(first.format("%b %y").to_string(), Style::default().fg(DIM)),
            Span::styled(last.format("%b %y").to_string(), Style::default().fg(DIM)),
        ];
        let chart = Chart::new(vec![
            Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(DIM)).data(&cost),
            Dataset::default().marker(Marker::Braille).graph_type(GraphType::Line).style(Style::default().fg(PURPLE)).data(&value),
        ])
        .x_axis(Axis::default().bounds([0.0, n]).labels(xlabels).style(Style::default().fg(FAINT)))
        .y_axis(Axis::default().bounds(bounds).labels(ylabels).style(Style::default().fg(FAINT)));
        frame.render_widget(chart, chart_area);
    } else {
        frame.render_widget(Paragraph::new(Span::styled(" not enough month ends yet", Style::default().fg(DIM))), chart_area);
    }

    // holdings at the end of the period
    let w = table_area.width as usize;
    let nw = if w >= 60 { 10 } else { 8 };
    let name_w = w.saturating_sub(4 * nw + 1).clamp(5, 26);
    let head = Line::from(Span::styled(
        format!(
            "{}{}{}{}{}",
            fit(&format!(" at {}", data.end.format("%d/%m/%Y")), name_w + 1),
            rfit("value", nw),
            rfit("paid", nw),
            rfit("gain", nw),
            rfit("return", nw)
        ),
        Style::default().fg(DIM),
    ));
    let mut lines = vec![head];
    let (mut tv, mut tc) = (Decimal::ZERO, Decimal::ZERO);
    for h in &data.holdings {
        let value = h.value.unwrap_or_default();
        tv += value;
        tc += h.cost_basis;
        let name = if h.kind == budgetbash_core::AssetKind::Crypto || h.name == h.asset { &h.asset } else { &h.name };
        lines.push(holding_line(&format!(" {name}"), Some(value), h.cost_basis, name_w + 1, nw));
    }
    lines.push(holding_line(" total", Some(tv), tc, name_w + 1, nw).bold());
    if !data.realized.is_zero() {
        let color = if data.realized > Decimal::ZERO { GREEN } else { RED };
        lines.push(Line::from(vec![
            Span::styled(fit(&format!(" realized in {} (sells, average cost)", data.year), name_w + 1 + 2 * nw), Style::default().fg(DIM)),
            Span::styled(rfit(&signed0(data.realized), nw), Style::default().fg(color)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), table_area);
}

fn holding_line(name: &str, value: Option<Decimal>, cost: Decimal, name_w: usize, nw: usize) -> Line<'static> {
    let value = value.unwrap_or_default();
    let gain = value - cost;
    let ret = if cost > Decimal::ZERO { pct(gain / cost) } else { "-".to_string() };
    let color = if gain >= Decimal::ZERO { GREEN } else { RED };
    Line::from(vec![
        Span::styled(fit(name, name_w), Style::default().fg(TEXT)),
        Span::styled(rfit(&eur0(value), nw), Style::default().fg(PURPLE)),
        Span::styled(rfit(&eur0(cost), nw), Style::default().fg(DIM)),
        Span::styled(rfit(&signed0(gain), nw), Style::default().fg(color)),
        Span::styled(rfit(&ret, nw), Style::default().fg(color)),
    ])
}
