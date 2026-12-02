//! `bb`: command-line checks on the BudgetBash database.
//!
//!   bb [--db PATH] check                     reconcile closed years, balances today, unmatched transfers, price ages
//!   bb [--db PATH] balances [YYYY-MM-DD]     balances per account/asset at a date (default today)
//!   bb [--db PATH] networth [YEAR]           net worth at each month end of a year (default current)
//!   bb [--db PATH] prices update             fetch missing month-end prices and today's quotes (network)
//!   bb [--db PATH] export YEAR [DIR]         per-year CSV export (default DIR: <db dir>/exports)
//!   bb [--db PATH] import hype FILE... [--profile PATH] [--apply]
//!                                            bank CSV import; a dry run unless --apply
//!                                            (profile default: ~/.config/budgetbash/imports/hype.toml)
//!   bb [--db PATH] recategorize              list Uncategorized transactions in open years (with IDs)
//!   bb [--db PATH] recategorize ID CATEGORY SUBCATEGORY [--new]
//!                                            change a transaction's category; --new allows a category
//!                                            that does not exist yet (otherwise a typo is refused)

use std::path::PathBuf;
use std::process::ExitCode;

use budgetbash_core::prices::{JustEtfSource, PriceSource, YahooSource};
use budgetbash_core::{Db, Result};
use chrono::{Datelike, Local, NaiveDate};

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
    let command: Vec<&str> = args.iter().map(String::as_str).collect();
    let today = Local::now().date_naive();

    let result = Db::open(&db_path).and_then(|mut db| match command.as_slice() {
        ["import", bank, rest @ ..] => import(&mut db, bank, rest),
        ["recategorize"] => list_uncategorized(&db),
        ["recategorize", id, category, subcategory] => recategorize(&mut db, id, category, subcategory, false),
        ["recategorize", id, category, subcategory, "--new"] => recategorize(&mut db, id, category, subcategory, true),
        ["check"] => check(&db, today),
        ["balances"] => balances(&db, today),
        ["balances", date] => match NaiveDate::parse_from_str(date, "%Y-%m-%d") {
            Ok(d) => balances(&db, d),
            Err(_) => Err(budgetbash_core::Error::Invalid(format!("bad date {date:?}"))),
        },
        ["networth"] => networth(&db, today.year(), today),
        ["networth", year] => networth(&db, year.parse().unwrap_or(today.year()), today),
        ["prices", "update"] => prices_update(&mut db, today),
        ["export", year] => export(&db, year, None),
        ["export", year, dir] => export(&db, year, Some(PathBuf::from(dir))),
        _ => {
            eprintln!(
                "usage: bb [--db PATH] check | balances [DATE] | networth [YEAR] | prices update | export YEAR [DIR]\n       \
                 bb [--db PATH] import hype FILE... [--profile PATH] [--apply]\n       \
                 bb [--db PATH] recategorize [ID CATEGORY SUBCATEGORY [--new]]"
            );
            Err(budgetbash_core::Error::Invalid("unknown command".to_string()))
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn check(db: &Db, today: NaiveDate) -> Result<()> {
    println!("database: {}", db.path().display());
    let mut failed = 0;
    let opening = db.opening_year()?;
    for (year, closed) in db.years()? {
        if !closed || Some(year) == opening {
            continue;
        }
        let gaps = db.reconcile(year)?;
        if gaps.is_empty() {
            println!("  {year}: reconciled, 0 gaps");
        } else {
            failed += 1;
            println!("  {year}: {} gap(s)", gaps.len());
            for g in gaps {
                println!("      {} {}: computed {} checkpoint {} (diff {})", g.account, g.asset, g.computed, g.checkpoint, g.diff());
            }
        }
    }
    balances(db, today)?;
    let unmatched = db.unmatched_transfers()?;
    println!("unmatched transfer legs: {}", unmatched.len());
    for leg in unmatched.iter().take(10) {
        println!("  {} {} {} [{}] {}", leg.date, leg.account, leg.qty, leg.subcategory, leg.description);
    }
    println!("prices (newest per held asset):");
    for h in db.holdings(today, &budgetbash_core::reports::AssetFilter::All)? {
        match h.price {
            Some((date, close)) => println!("  {:14} {} ({} days old) close {}", h.asset, date, (today - date).num_days(), close),
            None => println!("  {:14} NO PRICE", h.asset),
        }
    }
    println!("CHECK: {}", if failed == 0 { "PASS" } else { "FAIL" });
    if failed > 0 {
        return Err(budgetbash_core::Error::Invalid(format!("{failed} year(s) do not reconcile")));
    }
    Ok(())
}

fn balances(db: &Db, date: NaiveDate) -> Result<()> {
    println!("balances at {date}:");
    for b in db.balances_at(date)? {
        if !b.qty.is_zero() {
            println!("  {:10} {:14} {:>16}", b.account, b.asset, b.qty.to_string());
        }
    }
    let nw = db.networth_at(date)?;
    println!(
        "net worth {:.2} = liquidity {:.2} + investments {:.2}{}",
        nw.total(),
        nw.liquidity,
        nw.investments,
        if nw.missing_prices.is_empty() { String::new() } else { format!(" (no price: {})", nw.missing_prices.join(", ")) }
    );
    Ok(())
}

fn networth(db: &Db, year: i32, today: NaiveDate) -> Result<()> {
    let from = NaiveDate::from_ymd_opt(year, 1, 1).expect("valid date");
    let to = NaiveDate::from_ymd_opt(year, 12, 31).expect("valid date").min(today);
    println!("{:<12} {:>12} {:>12} {:>12}", "month end", "liquidity", "investments", "net worth");
    for p in db.networth_monthly(from, to)? {
        println!("{:<12} {:>12.2} {:>12.2} {:>12.2}", p.date.to_string(), p.liquidity, p.investments, p.total());
    }
    let now = db.networth_at(today)?;
    println!("{:<12} {:>12.2} {:>12.2} {:>12.2}", "today", now.liquidity, now.investments, now.total());
    Ok(())
}

fn prices_update(db: &mut Db, today: NaiveDate) -> Result<()> {
    let yahoo = YahooSource::new();
    let justetf = JustEtfSource::new();
    let sources: [&dyn PriceSource; 2] = [&yahoo, &justetf];
    let report = db.update_prices(&sources, today)?;
    let total: usize = report.inserted.values().sum();
    for (asset, n) in &report.inserted {
        println!("  {asset:14} +{n} price(s)");
    }
    for (asset, dates) in &report.still_missing {
        println!("  {asset:14} still missing: {}", dates.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "));
    }
    for (asset, reason) in &report.failed {
        println!("  {asset:14} FAILED: {reason}");
    }
    for (asset, date) in &report.newest {
        println!("  {asset:14} newest price {date}");
    }
    println!("PRICES: {total} inserted, {} failed", report.failed.len());
    Ok(())
}

fn export(db: &Db, year: &str, dir: Option<PathBuf>) -> Result<()> {
    let year: i32 = year.parse().map_err(|_| budgetbash_core::Error::Invalid(format!("bad year {year:?}")))?;
    let dir = dir.unwrap_or_else(|| db.path().parent().map(|p| p.join("exports")).unwrap_or_else(|| PathBuf::from("exports")));
    for path in db.export_year(year, dir)? {
        println!("written: {}", path.display());
    }
    Ok(())
}

fn import(db: &mut Db, bank: &str, rest: &[&str]) -> Result<()> {
    use budgetbash_core::importer::{hype, Action, ImportProfile, Target};
    let invalid = |m: String| budgetbash_core::Error::Invalid(m);

    let mut files = Vec::new();
    let mut apply = false;
    let mut profile_path = ImportProfile::default_path(bank);
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--apply" => apply = true,
            "--profile" => {
                i += 1;
                profile_path = PathBuf::from(rest.get(i).ok_or_else(|| invalid("--profile needs a path".to_string()))?);
            }
            file => files.push(PathBuf::from(file)),
        }
        i += 1;
    }
    if files.is_empty() {
        return Err(invalid("import needs at least one file".to_string()));
    }
    let parser = match bank {
        "hype" => hype::parse,
        other => return Err(invalid(format!("no importer for {other:?} (supported: hype)"))),
    };
    let profile = ImportProfile::load(bank, &profile_path)?;
    let mut rows = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file)?;
        rows.extend(parser(&text).map_err(|e| invalid(format!("{}: {e}", file.display())))?);
    }

    let plan = db.plan_import(&profile, &rows)?;
    println!("import {bank} -> account {} (profile {}, window ±{} days)", plan.account, profile_path.display(), plan.match_window_days);
    for p in &plan.rows {
        let r = &p.row;
        let what = match &p.action {
            Action::New { target: Some(Target::Category { category, subcategory }), .. } => format!("NEW       -> {category}/{subcategory}"),
            Action::New { target: Some(Target::Transfer { account }), .. } => format!("NEW       -> transfer {}", if r.amount.is_sign_negative() { format!("to {account}") } else { format!("from {account}") }),
            Action::New { target: None, .. } => "UNMAPPED  -> Uncategorized".to_string(),
            Action::MatchesExisting { date, description, .. } => format!("EXISTING  = {date} {description:?}"),
            Action::AlreadyImported { .. } => "IMPORTED  (already)".to_string(),
            Action::Skip { reason } => format!("SKIP      {reason}"),
        };
        println!("  {} {:>9}  {:<44} {}", r.date, r.amount.to_string(), truncate(&r.display_description(), 44), what);
    }
    let new = plan.count(|a| matches!(a, Action::New { .. }));
    let unmapped = plan.unmapped();
    println!(
        "plan: {new} new ({} unmapped), {} match hand-entered rows, {} already imported, {} skipped",
        unmapped.len(),
        plan.count(|a| matches!(a, Action::MatchesExisting { .. })),
        plan.count(|a| matches!(a, Action::AlreadyImported { .. })),
        plan.count(|a| matches!(a, Action::Skip { .. })),
    );
    if !unmapped.is_empty() {
        let mut names: Vec<&str> = unmapped.iter().map(|r| r.name.as_str()).collect();
        names.sort();
        names.dedup();
        println!("unmapped names; add rules to {} if you want them categorized, e.g.:", profile_path.display());
        for name in names.iter().take(5) {
            println!("  [[rule]]\n  name = \"^{}$\"\n  category = \"?\"\n  subcategory = \"?\"", escape_regex(name));
        }
    }

    if new == 0 && plan.count(|a| matches!(a, Action::MatchesExisting { .. })) == 0 {
        println!("IMPORT: nothing to write");
        return Ok(());
    }
    if !apply {
        println!("DRY RUN: nothing written. Run again with --apply (a backup is made first).");
        return Ok(());
    }
    let backup = db.backup(db.path().parent().map(|p| p.join("backups")).unwrap_or_else(|| PathBuf::from("backups")))?;
    println!("backup: {}", backup.display());
    let result = db.apply_import(&plan)?;
    for file in &files {
        println!("archived: {}", db.archive_import_file(bank, file)?.display());
    }
    println!(
        "IMPORT: {} inserted ({} uncategorized), {} matched hand-entered rows, {} transfers linked, {} transfers waiting for the other side",
        result.inserted, result.unmapped, result.adopted, result.linked, result.unmatched_transfers
    );
    Ok(())
}

fn list_uncategorized(db: &Db) -> Result<()> {
    use budgetbash_core::importer::UNCATEGORIZED;
    use budgetbash_core::reports::TxnFilter;
    let filter = TxnFilter { category: Some(UNCATEGORIZED.to_string()), ..Default::default() };
    let mut n = 0;
    for (year, closed) in db.years()? {
        if closed {
            continue;
        }
        for t in db.transactions(budgetbash_core::Period::Year(year), &filter)? {
            for leg in &t.legs {
                println!("  {:>6}  {}  {:10} {:>10}  {}", t.id, leg.date, leg.account, leg.qty.to_string(), truncate(&t.description, 60));
            }
            n += 1;
        }
    }
    println!("{n} uncategorized transaction(s). Fix one with: bb recategorize ID CATEGORY SUBCATEGORY");
    Ok(())
}

fn recategorize(db: &mut Db, id: &str, category: &str, subcategory: &str, allow_new: bool) -> Result<()> {
    let invalid = |m: String| budgetbash_core::Error::Invalid(m);
    let id: i64 = id.parse().map_err(|_| invalid(format!("bad transaction id {id:?}")))?;
    let before = db.transaction(id)?;
    let exists = db.categories()?.iter().any(|(c, s, _)| c == category && s == subcategory);
    if !exists && !allow_new {
        let similar: Vec<String> = db
            .categories()?
            .into_iter()
            .filter(|(c, s, k)| *k == before.kind && (c.eq_ignore_ascii_case(category) || s.eq_ignore_ascii_case(subcategory)))
            .map(|(c, s, _)| format!("{c}/{s}"))
            .collect();
        return Err(invalid(format!(
            "category {category}/{subcategory} does not exist (add --new to create it){}",
            if similar.is_empty() { String::new() } else { format!("; similar: {}", similar.join(", ")) }
        )));
    }
    db.update_category(id, category, subcategory)?;
    println!(
        "transaction {id} ({}, {}): {}/{} -> {category}/{subcategory}",
        before.date().map(|d| d.to_string()).unwrap_or_default(),
        truncate(&before.description, 40),
        before.category,
        before.subcategory
    );
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    }
}

fn escape_regex(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
