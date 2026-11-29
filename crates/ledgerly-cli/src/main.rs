use anyhow::{Result, bail};
use ledgerly_core::{Db, ImportStats, import, paths};
use std::path::PathBuf;

const USAGE: &str = "usage:
  ledgerly spike-load [--ynab <Register.csv> | --ynab4 <budget.ynab4 folder> [--until YYYY-MM-DD]]
                     [--ynab-name <budget name>] [--sheet <register.csv>]
                     [--manual <entries.csv>]... [--merges <merges.csv>] [--overrides <overrides.csv>]...
      Loads the database (~/.local/share/ledgerly/ledgerly.db). --ynab4 reads the budget
      folder itself (snapshot plus change files); --until leaves out later rows. Rerunning
      replaces the transactions of each source; categories, renames and archive flags are kept.
      Manual entries load as source manual:<file name>; then merges, then overrides apply
      (see ledgerly_core::import::corrections for the file formats).
  ledgerly apply-overrides <overrides.csv>...
      Applies correction files to the database as it is, without reloading the sources (the
      same files go to spike-load --overrides so a reload keeps them).
  ledgerly sheet-ids <register.csv>
      Stores the spreadsheet's Transaction IDs on the rows loaded from it, without reloading
      anything, so bank imports recognise what the spreadsheet already has.
  ledgerly link-account <bank account id> <account>
      Links the account a bank file names (its ACCTID) to a Ledgerly account.
  ledgerly ofx-check <file.ofx|.qfx>...
      Shows what importing the files would add, changing nothing.
  ledgerly splitwise-csv-check <export.csv> <account>
      Shows how a Splitwise group export matches the account and what importing it would add,
      changing nothing.
  ledgerly budget-load [--kinds <kinds.csv>] [--plans <plans.csv>] [--bills <bills.csv>] [--order <file.csv>]
                      [--shared <shared.csv>]
      Sets category kinds (fixed/variable/income/off) and rollover, budget plans and notes,
      scheduled bills (updated by name), and the order of groups and categories (the order
      of the `category` column of any such file), and the categories shared through an
      account such as a Splitwise one (`account,category,usual`). Safe to repeat. Formats: see
      ledgerly_core::import::corrections.";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("spike-load") => spike_load(&args[1..]),
        Some("budget-load") => budget_load(&args[1..]),
        Some("apply-overrides") => apply_overrides(&args[1..]),
        Some("sheet-ids") => sheet_ids(&args[1..]),
        Some("link-account") => link_account(&args[1..]),
        Some("ofx-check") => ofx_check(&args[1..]),
        Some("splitwise-csv-check") => splitwise_csv_check(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn spike_load(args: &[String]) -> Result<()> {
    let (mut ynab, mut ynab4, mut until, mut ynab_name, mut sheet) = (None, None, None, "My Budget".to_string(), None);
    let (mut manual, mut merges, mut overrides) = (Vec::new(), None, Vec::new());
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| anyhow::anyhow!("{flag} needs a value"));
        match flag.as_str() {
            "--ynab" => ynab = Some(PathBuf::from(value()?)),
            "--ynab4" => ynab4 = Some(PathBuf::from(value()?)),
            "--until" => until = Some(chrono::NaiveDate::parse_from_str(&value()?, "%Y-%m-%d")?),
            "--ynab-name" => ynab_name = value()?,
            "--sheet" => sheet = Some(PathBuf::from(value()?)),
            "--manual" => manual.push(PathBuf::from(value()?)),
            "--merges" => merges = Some(PathBuf::from(value()?)),
            "--overrides" => overrides.push(PathBuf::from(value()?)),
            other => bail!("unknown option {other}\n{USAGE}"),
        }
    }
    let db_path = paths::database()?;
    let mut db = Db::open(&db_path)?;
    if let Some(path) = ynab {
        let source = format!("ynab4:{ynab_name}");
        let txs = import::ynab_csv::parse_file(&path, &source)?;
        report(&source, &txs, &db.replace_source(&source, &txs)?);
    }
    if let Some(dir) = ynab4 {
        let source = format!("ynab4:{ynab_name}");
        let txs = import::ynab4::parse_budget(&dir, &source, until)?;
        report(&source, &txs, &db.replace_source(&source, &txs)?);
    }
    if let Some(path) = sheet {
        let txs = import::sheet_csv::parse_file(&path)?;
        report("sheet", &txs, &db.replace_source(import::sheet_csv::SOURCE, &txs)?);
    }
    for path in &manual {
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let source = format!("manual:{stem}");
        let txs = import::corrections::manual_entries(path, &source)?;
        report(&source, &txs, &db.replace_source(&source, &txs)?);
    }
    if let Some(path) = merges {
        for (from, into) in import::corrections::merges(&path)? {
            if db.merge_account(&from, &into)? {
                println!("merged account \"{from}\" into \"{into}\"");
            }
        }
    }
    for path in overrides {
        let list = import::corrections::overrides(&path)?;
        for o in &list {
            db.apply_override(o)?;
        }
        println!("applied {} overrides", list.len());
    }
    let cats = db.categories()?;
    println!(
        "total {} rows, {} categories ({} archived) in {}",
        db.all_transactions()?.len(),
        cats.len(),
        cats.iter().filter(|c| c.archived).count(),
        db_path.display()
    );
    Ok(())
}

fn report(source: &str, txs: &[ledgerly_core::NewTx], stats: &ImportStats) {
    let min = txs.iter().map(|t| t.date.as_str()).min().unwrap_or("-");
    let max = txs.iter().map(|t| t.date.as_str()).max().unwrap_or("-");
    println!("{source}: {} rows ({min} -> {max})", stats.inserted);
    for (given, stored) in &stats.case_variants {
        println!("  \"{given}\" filed under \"{stored}\" (same name, different case)");
    }
}

/// Loads budget plans and notes, category kinds and bills from files; safe to repeat (plans and
/// notes are set, bills are matched by name and updated).
fn budget_load(args: &[String]) -> Result<()> {
    let (mut plans, mut kinds, mut bills, mut order, mut shared) = (None, None, None, None, None);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| anyhow::anyhow!("{flag} needs a value"));
        match flag.as_str() {
            "--plans" => plans = Some(PathBuf::from(value()?)),
            "--kinds" => kinds = Some(PathBuf::from(value()?)),
            "--bills" => bills = Some(PathBuf::from(value()?)),
            "--order" => order = Some(PathBuf::from(value()?)),
            "--shared" => shared = Some(PathBuf::from(value()?)),
            other => bail!("unknown option {other}\n{USAGE}"),
        }
    }
    let mut db = Db::open(&paths::database()?)?;
    if let Some(path) = kinds {
        let rows = import::corrections::budget_kinds(&path)?;
        let ids: std::collections::HashMap<String, i64> =
            db.budget_categories()?.into_iter().map(|c| (c.name.to_lowercase(), c.id)).collect();
        for (category, kind, rollover) in &rows {
            db.set_budget_kind(category, *kind)?;
            if let Some(id) = ids.get(&category.to_lowercase()) {
                db.set_rollover(*id, *rollover)?;
            }
        }
        println!("{}: {} categories", path.display(), rows.len());
    }
    if let Some(path) = plans {
        let lines = import::corrections::budget_lines(&path)?;
        let ids: std::collections::HashMap<String, i64> =
            db.budget_categories()?.into_iter().map(|c| (c.name.to_lowercase(), c.id)).collect();
        let (mut planned, mut notes, mut unknown) = (Vec::new(), 0, Vec::new());
        for l in &lines {
            let id = if l.category.is_empty() {
                0
            } else {
                match ids.get(&l.category.to_lowercase()) {
                    Some(id) => *id,
                    None => {
                        unknown.push(l.category.clone());
                        continue;
                    }
                }
            };
            if let Some(cents) = l.planned_cents.filter(|_| id != 0) {
                planned.push((l.month, id, cents));
            }
            if !l.note.is_empty() {
                db.set_note(l.month, id, &l.note)?;
                notes += 1;
            }
        }
        for (m, id, cents) in &planned {
            db.set_plan(*m, *id, *cents)?;
        }
        unknown.sort();
        unknown.dedup();
        println!("{}: {} plans, {notes} notes", path.display(), planned.len());
        for u in unknown {
            println!("  unknown category: {u}");
        }
    }
    if let Some(path) = order {
        let names = import::corrections::category_order(&path)?;
        db.set_order(&names)?;
        println!("{}: order of {} categories", path.display(), names.len());
    }
    if let Some(path) = bills {
        let list = import::corrections::bills(&path)?;
        let existing = db.bills()?;
        for b in &list {
            let id = existing.iter().find(|e| e.name.eq_ignore_ascii_case(b.name.trim())).map(|e| e.id);
            db.save_bill(id, b)?;
        }
        println!("{}: {} bills", path.display(), list.len());
    }
    if let Some(path) = shared {
        let rows = import::corrections::shared_categories(&path)?;
        let ids: std::collections::HashMap<String, i64> =
            db.budget_categories()?.into_iter().map(|c| (c.name.to_lowercase(), c.id)).collect();
        let mut by_account: std::collections::BTreeMap<String, Vec<(i64, Option<i64>)>> = Default::default();
        for (account, category, usual) in &rows {
            let id = *ids.get(&category.to_lowercase()).ok_or_else(|| anyhow::anyhow!("unknown category {category:?}"))?;
            by_account.entry(account.clone()).or_default().push((id, *usual));
        }
        for (account, list) in &by_account {
            db.set_shared_categories(account, list)?;
        }
        println!("{}: {} shared categories", path.display(), rows.len());
    }
    Ok(())
}

fn apply_overrides(files: &[String]) -> Result<()> {
    if files.is_empty() {
        bail!("name at least one overrides file
{USAGE}");
    }
    let mut db = Db::open(&paths::database()?)?;
    for f in files {
        let list = import::corrections::overrides(std::path::Path::new(f))?;
        for o in &list {
            db.apply_override(o)?;
        }
        println!("{f}: applied {} overrides", list.len());
    }
    Ok(())
}

fn sheet_ids(args: &[String]) -> Result<()> {
    let [path] = args else { bail!("name the Sheet's register CSV
{USAGE}") };
    let txs = import::sheet_csv::parse_file(std::path::Path::new(path))?;
    let mut db = Db::open(&paths::database()?)?;
    let pairs: Vec<(String, String)> = txs.into_iter().filter(|t| !t.external_id.is_empty()).map(|t| (t.id, t.external_id)).collect();
    let n = db.set_external_ids(&pairs)?;
    println!("{path}: {n} rows given their Transaction ID ({} in the file have one)", pairs.len());
    Ok(())
}

fn link_account(args: &[String]) -> Result<()> {
    let [acctid, account] = args else { bail!("give the bank account id and the account
{USAGE}") };
    Db::open(&paths::database()?)?.set_account_link(acctid, account)?;
    println!("linked {acctid} to {account}");
    Ok(())
}

fn ofx_check(files: &[String]) -> Result<()> {
    let db = Db::open(&paths::database()?)?;
    for f in files {
        let st = import::ofx::parse_file(std::path::Path::new(f))?;
        let Some(account) = db.account_link(&st.acctid)? else {
            println!("{f}: bank account {} is not linked yet ({} transactions)", st.acctid, st.transactions.len());
            continue;
        };
        let have = db.external_ids(&account)?;
        let new: Vec<_> = st.transactions.iter().filter(|t| !have.contains(&t.fitid)).collect();
        println!("{f}: {account}, {} transactions, {} new", st.transactions.len(), new.len());
        for t in new.iter().take(30) {
            println!("  new {} {:>10} {} | {}", t.date, ledgerly_core::money::format_cents(t.amount_cents), t.payee, t.memo);
        }
        let now = db.accounts()?.into_iter().find(|a| a.name == account).map_or(0, |a| a.balance_cents);
        let after = now + new.iter().map(|t| t.amount_cents).sum::<i64>();
        if let Some((bank, on)) = st.balance {
            println!("  bank balance {} on {on}; Ledgerly after import {}", ledgerly_core::money::format_cents(bank), ledgerly_core::money::format_cents(after));
        }
    }
    Ok(())
}

fn splitwise_csv_check(args: &[String]) -> Result<()> {
    use import::splitwise_csv as sw;
    let [file, account] = args else { bail!("{USAGE}") };
    let db = Db::open(&paths::database()?)?;
    let export = sw::parse_file(std::path::Path::new(file))?;
    let labels = db.payment_labels()?;
    let rows = db.rows_for_matching(account)?;
    let me = sw::pick_member(&export, &rows, &labels);
    let (entries, other) = sw::entries(&export, me, &labels);
    let plan = db.plan_splitwise_csv(account, entries, other)?;
    println!("{} lines; you are {}; {} in another currency left out", export.lines.len(), export.members[me], plan.other_currency);
    println!("matched {} · new {} · older without a match (left out) {} · rows in {account} without a line (same period) {}", plan.matched.len(), plan.new.len(), plan.older.len(), plan.rows_without_line);
    let far = plan.matched.iter().filter(|(e, _, d)| e.date.to_string() != *d).count();
    println!("matched on another day: {far}");
    for e in &plan.new {
        println!("  new  {} {:>10} {}", e.date, ledgerly_core::money::format_cents(e.amount_cents), e.payee);
    }
    let balance = db.accounts()?.into_iter().find(|a| a.name == *account).map_or(0, |a| a.balance_cents);
    let after = balance + plan.new.iter().map(|e| e.amount_cents).sum::<i64>();
    if let Some(t) = export.totals.as_ref().and_then(|t| t.get(me)) {
        println!("Splitwise total {} · Ledgerly now {} · after import {}", ledgerly_core::money::format_cents(*t), ledgerly_core::money::format_cents(balance), ledgerly_core::money::format_cents(after));
    }
    Ok(())
}
