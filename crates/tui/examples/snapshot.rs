//! Render tabs to text without a terminal (for checking layouts):
//!   cargo run -p budgetbash --example snapshot -- --db PATH [--size 160x45] [--date YYYY-MM-DD] [--downloads DIR] [KEYS]
//! KEYS are typed before the snapshot, one tab per "|", e.g. "1|2|3|4" or "3u|3e".
//! With --html FILE the snapshots are also written as a colored HTML page.

use budgetbash_core::Db;
use budgetbash_tui::{ui, App};
use chrono::NaiveDate;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
    let db = Db::open(get("--db").expect("--db PATH")).expect("open db");
    let (w, h) = get("--size").map(|s| {
        let (w, h) = s.split_once('x').expect("WxH");
        (w.parse().unwrap(), h.parse().unwrap())
    }).unwrap_or((160, 45));
    let today = get("--date").map(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d").unwrap()).unwrap_or_else(|| chrono::Local::now().date_naive());
    let script = args.last().filter(|a| !a.starts_with("--") && args.len() % 2 == 1).cloned().unwrap_or_else(|| "1|2|3|4".to_string());
    let mut app = App::new(db, today).expect("app");
    if let Some(dir) = get("--downloads") {
        app.downloads = dir.into();
    }
    let mut html = String::from("<!doctype html><meta charset=utf-8><title>BudgetBash screens</title><body style='background:#1a1b26;color:#c0caf5;font-family:DejaVu Sans Mono,monospace;font-size:13px'>");
    for keys in script.split('|') {
        for c in keys.chars() {
            let code = match c {
                '<' => KeyCode::Left,
                '>' => KeyCode::Right,
                'v' => KeyCode::Down,
                '^' => KeyCode::Up,
                '\n' | '=' => KeyCode::Enter,
                '~' => KeyCode::Esc,
                c => KeyCode::Char(c),
            };
            app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        }
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        html.push_str(&format!("<h3 style='font-family:sans-serif'>keys {keys:?}</h3><pre style='line-height:1.15;margin:0 0 24px'>{}</pre>", to_html(buf)));
        println!("===== keys {keys:?}");
        for y in 0..h {
            let line: String = (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect();
            println!("{}", line.trim_end());
        }
    }
    if let Some(path) = get("--html") {
        html.push_str("</body>");
        std::fs::write(&path, html).expect("write html");
        eprintln!("written {path}");
    }
}

fn css(c: Color) -> Option<String> {
    Some(match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Black => "#000".into(),
        Color::Reset => return None,
        other => format!("{other}").to_lowercase(),
    })
}

fn to_html(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            let mut style = String::new();
            if let Some(fg) = css(cell.fg) {
                style.push_str(&format!("color:{fg};"));
            }
            if let Some(bg) = css(cell.bg) {
                style.push_str(&format!("background:{bg};"));
            }
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str("font-weight:bold;");
            }
            let sym = match cell.symbol() {
                "<" => "&lt;",
                ">" => "&gt;",
                "&" => "&amp;",
                s => s,
            };
            if style.is_empty() {
                out.push_str(sym);
            } else {
                out.push_str(&format!("<span style='{style}'>{sym}</span>"));
            }
        }
        out.push('\n');
    }
    out
}
