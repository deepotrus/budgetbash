//! `budgetbash [--db PATH]`: the terminal interface.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use budgetbash_core::Db;
use budgetbash_tui::{ui, App};
use chrono::Local;
use ratatui::crossterm::event::{self, Event};

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut db_path = Db::default_path();
    if let Some(pos) = args.iter().position(|a| a == "--db") {
        if pos + 1 >= args.len() {
            eprintln!("--db needs a path");
            return ExitCode::from(2);
        }
        db_path = PathBuf::from(args.remove(pos + 1));
        args.remove(pos);
    }
    if !args.is_empty() {
        eprintln!("usage: budgetbash [--db PATH]");
        return ExitCode::from(2);
    }
    // open before touching the terminal, so errors print normally
    let app = Db::open(&db_path).and_then(|db| App::new(db, Local::now().date_naive()));
    let mut app = match app {
        Ok(app) => app,
        Err(e) => {
            eprintln!("error: {e} ({})", db_path.display());
            return ExitCode::FAILURE;
        }
    };
    let mut terminal = ratatui::init(); // also restores the terminal on panic
    let result = run(&mut terminal, &mut app);
    ratatui::restore();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    while !app.quit {
        terminal.draw(|frame| ui::draw(frame, app))?;
        if app.price_update_pending {
            app.run_pending();
            continue;
        }
        if event::poll(Duration::from_millis(500))? {
            if let Event::Key(key) = event::read()? {
                app.on_key(key);
            }
        }
    }
    Ok(())
}
