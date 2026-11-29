//! Splitwise's CSV export of a group: Date, Description, Category, Cost, Currency, then one
//! column per member with what that member lent (positive) or owes (negative), and a closing
//! "Total balance" line.
//!
//! The export carries no ids, so its lines are matched to what the account holds already by
//! amount: the same day first, then within a week, then within `FAR_DAYS` when the description
//! shares a word with the row (purchases are often dated by the purchase in Ledgerly and by the
//! entry in Splitwise). Lines left without a row are added only from the last matched line on:
//! history before it was usually recorded another way (settlements, older imports), and adding
//! it would count it twice. Added lines get no import id, so a later Splitwise import through the
//! API takes them over like rows typed by hand.

use super::read_csv_text;
use crate::db::{Db, NewTx, TRANSFER};
use crate::ids::OccurrenceCounter;
use crate::money::parse_cents;
use crate::splitwise::PaymentLabels;
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use rusqlite::params;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const SOURCE: &str = "splitwise-csv";
const FIXED: [&str; 5] = ["date", "description", "category", "cost", "currency"];
const NEAR_DAYS: i64 = 7;
const FAR_DAYS: i64 = 45;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub date: NaiveDate,
    pub description: String,
    pub category: String,
    pub cost_cents: i64,
    pub currency: String,
    /// Per member, in `Export::members` order.
    pub shares: Vec<i64>,
}

impl Line {
    pub fn is_payment(&self) -> bool {
        self.category.trim().eq_ignore_ascii_case("payment")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Export {
    pub members: Vec<String>,
    pub lines: Vec<Line>,
    /// The "Total balance" line, per member.
    pub totals: Option<Vec<i64>>,
}

/// A line as it concerns one member: their side of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub date: NaiveDate,
    pub payee: String,
    pub category: String,
    pub amount_cents: i64,
    pub payment: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub new: Vec<Entry>,
    /// Lines without a row dated before the last matched one: left out.
    pub older: Vec<Entry>,
    /// Lines that are in the account already: (line, the row's id, the row's date).
    pub matched: Vec<(Entry, String, String)>,
    /// Lines in another currency than most of the file, left out.
    pub other_currency: usize,
    /// Rows of the account dated within the file's period that no line matched.
    pub rows_without_line: usize,
}

pub fn parse_file(path: &Path) -> Result<Export> {
    parse_str(&read_csv_text(path)?)
}

pub fn parse_str(text: &str) -> Result<Export> {
    let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(text.as_bytes());
    let header: Vec<String> = reader.headers()?.iter().map(|h| h.trim().to_string()).collect();
    ensure!(
        header.len() > FIXED.len() && header.iter().zip(FIXED).all(|(h, f)| h.eq_ignore_ascii_case(f)),
        "not a Splitwise export (its columns start Date, Description, Category, Cost, Currency)"
    );
    let members: Vec<String> = header[FIXED.len()..].to_vec();
    let mut out = Export { members, ..Export::default() };
    for (n, rec) in reader.records().enumerate() {
        let r = rec?;
        let ctx = || format!("line {}", n + 2);
        if r.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        let field = |i: usize| r.get(i).unwrap_or("").trim().to_string();
        let shares = (0..out.members.len()).map(|i| parse_cents(&field(FIXED.len() + i))).collect::<Result<Vec<_>>>().with_context(ctx)?;
        if field(1).eq_ignore_ascii_case("total balance") && field(2).is_empty() {
            out.totals = Some(shares);
            continue;
        }
        out.lines.push(Line {
            date: NaiveDate::parse_from_str(&field(0), "%Y-%m-%d").with_context(ctx)?,
            description: field(1),
            category: field(2),
            cost_cents: parse_cents(&field(3)).with_context(ctx)?,
            currency: field(4),
            shares,
        });
    }
    Ok(out)
}

/// The currency most lines are in.
fn main_currency(export: &Export) -> String {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for l in &export.lines {
        *count.entry(l.currency.as_str()).or_default() += 1;
    }
    count.into_iter().max_by_key(|(c, n)| (*n, std::cmp::Reverse(*c))).map(|(c, _)| c.to_string()).unwrap_or_default()
}

/// Member `me`'s side of every line in the main currency they take part in, and how many lines
/// were in another currency.
pub fn entries(export: &Export, me: usize, labels: &PaymentLabels) -> (Vec<Entry>, usize) {
    let currency = main_currency(export);
    let mut other = 0;
    let mut out = Vec::new();
    for l in &export.lines {
        if l.currency != currency {
            other += 1;
            continue;
        }
        let amount_cents = l.shares.get(me).copied().unwrap_or(0);
        if amount_cents == 0 {
            continue;
        }
        let payment = l.is_payment();
        let payee = match (payment, amount_cents > 0) {
            (true, true) => labels.sent.clone(),
            (true, false) => labels.received.clone(),
            (false, _) => l.description.clone(),
        };
        out.push(Entry { date: l.date, payee, category: l.category.clone(), amount_cents, payment });
    }
    (out, other)
}

/// A stored row the lines are matched against.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: String,
    pub date: NaiveDate,
    pub amount_cents: i64,
    pub text: String,
}

fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 3).map(str::to_lowercase).collect()
}

/// Pairs entries with rows (each row at most once): see the module comment. Returns, per entry,
/// the index of its row.
pub fn match_rows(entries: &[Entry], rows: &[Row]) -> Vec<Option<usize>> {
    let mut by_amount: HashMap<i64, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        by_amount.entry(r.amount_cents).or_default().push(i);
    }
    let mut taken = vec![false; rows.len()];
    let mut out = vec![None; entries.len()];
    let entry_words: Vec<HashSet<String>> = entries.iter().map(|e| words(&e.payee)).collect();
    for pass in 0..3 {
        for (k, e) in entries.iter().enumerate() {
            if out[k].is_some() {
                continue;
            }
            let window = [0, NEAR_DAYS, FAR_DAYS][pass];
            let best = by_amount
                .get(&e.amount_cents)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&i| !taken[i])
                .map(|i| (i, (rows[i].date - e.date).num_days().abs()))
                .filter(|&(i, gap)| gap <= window && (pass < 2 || e.payment || !entry_words[k].is_disjoint(&words(&rows[i].text))))
                .min_by_key(|&(i, gap)| (gap, rows[i].date, i));
            if let Some((i, _)) = best {
                taken[i] = true;
                out[k] = Some(i);
            }
        }
    }
    out
}

/// The member column that is the user: the one whose amounts the account already holds most
/// often (the first column when the account is empty).
pub fn pick_member(export: &Export, rows: &[Row], labels: &PaymentLabels) -> usize {
    (0..export.members.len())
        .max_by_key(|&m| {
            let (e, _) = entries(export, m, labels);
            let hits = match_rows(&e, rows).iter().filter(|x| x.is_some()).count();
            (hits, std::cmp::Reverse(m))
        })
        .unwrap_or(0)
}

impl Db {
    /// The account's rows the lines are matched against (split parts left out: their parent
    /// holds the amount).
    pub fn rows_for_matching(&self, account: &str) -> Result<Vec<Row>> {
        let id = self.find_account(account)?;
        let mut stmt = self.conn.prepare("SELECT id, date, amount_cents, payee || ' ' || memo FROM transactions WHERE account_id = ?1 AND split_of IS NULL")?;
        let rows = stmt.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)))?;
        let mut out = Vec::new();
        for r in rows {
            let (id, date, amount_cents, text) = r?;
            if let Ok(date) = NaiveDate::parse_from_str(&date, "%Y-%m-%d") {
                out.push(Row { id, date, amount_cents, text });
            }
        }
        Ok(out)
    }

    /// What importing `entries` into `account` would do.
    pub fn plan_splitwise_csv(&self, account: &str, entries: Vec<Entry>, other_currency: usize) -> Result<Plan> {
        let rows = self.rows_for_matching(account)?;
        let matches = match_rows(&entries, &rows);
        let mut plan = Plan { other_currency, ..Plan::default() };
        let used: HashSet<usize> = matches.iter().flatten().copied().collect();
        if let (Some(first), Some(last)) = (entries.iter().map(|e| e.date).min(), entries.iter().map(|e| e.date).max()) {
            plan.rows_without_line =
                rows.iter().enumerate().filter(|(i, r)| !used.contains(i) && r.amount_cents != 0 && r.date >= first && r.date <= last).count();
        }
        let from = entries.iter().zip(&matches).filter(|(_, m)| m.is_some()).map(|(e, _)| e.date).max();
        for (e, m) in entries.into_iter().zip(matches) {
            match m {
                Some(i) => plan.matched.push((e, rows[i].id.clone(), rows[i].date.to_string())),
                None if from.is_some_and(|f| e.date < f) => plan.older.push(e),
                None => plan.new.push(e),
            }
        }
        Ok(plan)
    }

    /// Adds the lines no row matched: settle-ups as Transfer, the rest uncategorised. Returns how
    /// many were added.
    pub fn apply_splitwise_csv(&mut self, account: &str, new: &[Entry]) -> Result<usize> {
        let mut ids = OccurrenceCounter::default();
        let txs: Vec<NewTx> = new
            .iter()
            .map(|e| {
                let date = e.date.to_string();
                NewTx {
                    id: ids.derived_id(SOURCE, &[account, &date, &e.payee, &e.amount_cents.to_string()]),
                    source: SOURCE.into(),
                    account: account.to_string(),
                    date,
                    payee: e.payee.clone(),
                    category: if e.payment { TRANSFER.into() } else { String::new() },
                    memo: String::new(),
                    amount_cents: e.amount_cents,
                    external_id: String::new(),
                }
            })
            .collect();
        self.import_new(&txs)
    }
}

/// "casey-sam-shared-expenses" for "Casey Sam Shared Expenses": how Splitwise names the
/// export file of a group.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The group slug of an export file name: "casey-sam_2026-11-27_export.csv" -> "casey-sam".
pub fn file_slug(path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = stem.strip_suffix("_export").unwrap_or(&stem);
    match stem.rsplit_once('_') {
        Some((group, date)) if NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() => group.to_string(),
        _ => stem.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "Date,Description,Category,Cost,Currency,Sam Smith,Casey\n\
\n\
2026-05-15,Car insurance,Insurance,250.00,CAD,125.00,-125.00\n\
2026-05-16,Casey paid Sam S.,Payment,160.00,CAD,-160.00,160.00\n\
2026-05-19,\"Heater, rental\",General,30.00,CAD,15.00,-15.00\n\
2026-05-20,Hotel,General,100.00,USD,50.00,-50.00\n\
2026-06-01,Pool pass,Kids,40.00,CAD,-20.00,20.00\n\
2026-06-02,Lunch for Casey,General,12.00,CAD,0.00,0.00\n\
\n\
2026-11-27,Total balance, , ,CAD,-40.00,40.00\n";

    fn labels() -> PaymentLabels {
        PaymentLabels { sent: "Paid".into(), received: "Got paid".into() }
    }

    #[test]
    fn reads_members_lines_and_the_total() {
        let e = parse_str(FILE).unwrap();
        assert_eq!(e.members, ["Sam Smith", "Casey"]);
        assert_eq!(e.lines.len(), 6);
        assert_eq!(e.lines[2].description, "Heater, rental");
        assert_eq!(e.totals, Some(vec![-4_000, 4_000]));
        assert!(parse_str("Date,Payee,Amount\n2026-01-01,x,1\n").is_err());
        let (entries, other) = entries(&e, 0, &labels());
        assert_eq!(other, 1, "the USD line is left out");
        assert_eq!(entries.iter().map(|x| (x.payee.as_str(), x.amount_cents)).collect::<Vec<_>>(), [
            ("Car insurance", 12_500),
            ("Got paid", -16_000),
            ("Heater, rental", 1_500),
            ("Pool pass", -2_000),
        ]);
    }

    fn row(id: &str, date: &str, cents: i64, text: &str) -> Row {
        Row { id: id.into(), date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(), amount_cents: cents, text: text.into() }
    }

    #[test]
    fn matches_by_amount_then_date_then_words() {
        let e = parse_str(FILE).unwrap();
        let (entries, _) = entries(&e, 0, &labels());
        let rows = vec![
            row("ins", "2026-05-15", 12_500, "Insurance"),
            row("pay", "2026-05-20", -16_000, "Pagou"),
            row("heat-far", "2026-04-10", 1_500, "Heater rental April"),
            row("pool-far", "2026-04-20", -2_000, "Swimming"),
        ];
        let m = match_rows(&entries, &rows);
        assert_eq!(m, [Some(0), Some(1), Some(2), None], "a far date needs a shared word");
        assert_eq!(pick_member(&e, &rows, &labels()), 0);
        let flipped: Vec<Row> = rows.iter().map(|r| Row { amount_cents: -r.amount_cents, ..r.clone() }).collect();
        assert_eq!(pick_member(&e, &flipped, &labels()), 1, "the other column when the signs say so");
    }

    #[test]
    fn imports_only_what_is_missing_and_once() {
        let mut db = Db::open_in_memory().unwrap();
        db.replace_source(
            "t",
            &[NewTx {
                id: "ins".into(),
                source: "t".into(),
                account: "Casey".into(),
                date: "2026-05-14".into(),
                payee: "Insurance".into(),
                category: String::new(),
                memo: String::new(),
                amount_cents: 12_500,
                external_id: String::new(),
            }],
        )
        .unwrap();
        let e = parse_str(FILE).unwrap();
        let (entries, other) = entries(&e, 0, &labels());
        let plan = db.plan_splitwise_csv("Casey", entries.clone(), other).unwrap();
        assert_eq!((plan.matched.len(), plan.new.len()), (1, 3));
        assert_eq!(db.apply_splitwise_csv("Casey", &plan.new).unwrap(), 3);
        let again = db.plan_splitwise_csv("Casey", entries.clone(), other).unwrap();
        assert!(again.new.is_empty(), "a second import adds nothing");
        let balance = db.accounts().unwrap().into_iter().find(|a| a.name == "Casey").unwrap().balance_cents;
        assert_eq!(balance, 12_500 - 16_000 + 1_500 - 2_000);
        let pay = db.all_transactions().unwrap().into_iter().find(|t| t.payee == "Got paid").unwrap();
        assert_eq!(pay.category, "Transfer");
        // A line older than the last match is left out: that history was recorded another way.
        let mut late = entries;
        late.push(Entry { date: NaiveDate::from_ymd_opt(2026, 7, 1).unwrap(), payee: "Late".into(), category: String::new(), amount_cents: 500, payment: false });
        late.push(Entry { date: NaiveDate::from_ymd_opt(2026, 7, 2).unwrap(), payee: "Later".into(), category: String::new(), amount_cents: 1_500, payment: false });
        db.replace_source("t2", &[NewTx { id: "x".into(), source: "t2".into(), account: "Casey".into(), date: "2026-07-02".into(), payee: "Later".into(), category: String::new(), memo: String::new(), amount_cents: 1_500, external_id: String::new() }]).unwrap();
        let plan = db.plan_splitwise_csv("Casey", late, other).unwrap();
        assert_eq!((plan.new.len(), plan.older.iter().map(|e| e.payee.as_str()).collect::<Vec<_>>()), (0, vec!["Late"]));
    }

    #[test]
    fn file_names_give_the_group() {
        assert_eq!(slug("Casey Sam Shared Expenses"), "casey-sam-shared-expenses");
        assert_eq!(slug("Zé & Lú"), "zé-lú");
        assert_eq!(file_slug(Path::new("/x/casey-sam_2026-11-27_export.csv")), "casey-sam");
        assert_eq!(file_slug(Path::new("other.csv")), "other");
    }
}
