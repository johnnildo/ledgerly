//! Files that sit next to the imports and correct them, kept outside the database so a rebuild
//! from the sources gives the same result:
//!
//! - manual entries (`date,account,payee,category,amount,memo,evidence`): transactions no source
//!   holds, such as a closed bank account reconstructed from statements. `evidence` names the
//!   documents behind each row; it stays in the file until attachments exist.
//! - merges (`from,into`): accounts that are one account under two names.
//! - overrides (`account,date,amount,payee_contains,source,action,category,payee,new_amount,memo`):
//!   corrections to single imported rows; `action` is `set` or `exclude`.
//! - budget plans and notes (`month,category,planned,note`), category kinds
//!   (`category,kind,rollover`) and bills (`name,account,category,amount,every,interval,start,until,match`).

use super::read_csv_text;
use crate::{NewTx, Override, OverrideAction, ids::OccurrenceCounter, money::parse_cents};
use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use std::path::Path;

fn records(path: &Path) -> Result<(csv::StringRecord, Vec<csv::StringRecord>)> {
    let text = read_csv_text(path)?;
    let mut reader = csv::ReaderBuilder::new().comment(Some(b'#')).trim(csv::Trim::All).from_reader(text.as_bytes());
    let headers = reader.headers()?.clone();
    let rows = reader.records().collect::<Result<Vec<_>, _>>().with_context(|| format!("reading {}", path.display()))?;
    Ok((headers, rows))
}

fn column(headers: &csv::StringRecord, name: &str) -> Result<usize> {
    headers.iter().position(|h| h == name).with_context(|| format!("missing column {name:?}"))
}

fn date(s: &str) -> Result<String> {
    Ok(NaiveDate::parse_from_str(s, "%Y-%m-%d").with_context(|| format!("bad date {s:?}"))?.to_string())
}

fn optional(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

pub fn manual_entries(path: &Path, source: &str) -> Result<Vec<NewTx>> {
    let (h, rows) = records(path)?;
    let (c_date, c_account, c_payee, c_category, c_amount, c_memo) =
        (column(&h, "date")?, column(&h, "account")?, column(&h, "payee")?, column(&h, "category")?, column(&h, "amount")?, column(&h, "memo")?);
    let mut ids = OccurrenceCounter::default();
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let ctx = || format!("{} row {}", path.display(), i + 2);
            let date = date(&r[c_date]).with_context(ctx)?;
            let amount_cents = parse_cents(&r[c_amount]).with_context(ctx)?;
            let id = ids.derived_id(source, &[&r[c_account], &date, &r[c_payee], &amount_cents.to_string()]);
            Ok(NewTx {
                id,
                source: source.to_string(),
                account: r[c_account].to_string(),
                date,
                payee: r[c_payee].to_string(),
                category: r[c_category].to_string(),
                memo: r[c_memo].to_string(),
                amount_cents,
                external_id: String::new(),
            })
        })
        .collect()
}

/// The `evidence` column of a manual entries file, one string per row, in the same order as
/// [`manual_entries`] returns the rows.
pub fn manual_evidence(path: &Path) -> Result<Vec<String>> {
    let (h, rows) = records(path)?;
    let c = column(&h, "evidence")?;
    Ok(rows.iter().map(|r| r[c].to_string()).collect())
}

pub fn merges(path: &Path) -> Result<Vec<(String, String)>> {
    let (h, rows) = records(path)?;
    let (c_from, c_into) = (column(&h, "from")?, column(&h, "into")?);
    Ok(rows.iter().map(|r| (r[c_from].to_string(), r[c_into].to_string())).collect())
}

pub fn overrides(path: &Path) -> Result<Vec<Override>> {
    let (h, rows) = records(path)?;
    let col = |n| column(&h, n);
    let (c_account, c_date, c_amount, c_payee_contains, c_source, c_action, c_category, c_payee, c_new_amount, c_memo) = (
        col("account")?, col("date")?, col("amount")?, col("payee_contains")?, col("source")?, col("action")?,
        col("category")?, col("payee")?, col("new_amount")?, col("memo")?,
    );
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let ctx = || format!("{} row {}", path.display(), i + 2);
            let action = match &r[c_action] {
                "exclude" => OverrideAction::Exclude,
                "set" => OverrideAction::Set {
                    category: optional(&r[c_category]),
                    payee: optional(&r[c_payee]),
                    amount_cents: optional(&r[c_new_amount]).map(|a| parse_cents(&a)).transpose().with_context(ctx)?,
                },
                other => bail!("{}: action must be set or exclude, not {other:?}", ctx()),
            };
            Ok(Override {
                source: optional(&r[c_source]),
                account: r[c_account].to_string(),
                date: date(&r[c_date]).with_context(ctx)?,
                amount_cents: parse_cents(&r[c_amount]).with_context(ctx)?,
                payee_contains: optional(&r[c_payee_contains]),
                action,
                memo: optional(&r[c_memo]),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, text: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("ledgerly-{}-{name}", std::process::id()));
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn reads_the_three_files() {
        let m = file("manual.csv", "date,account,payee,category,amount,memo,evidence\n# comment line\n2023-04-03,Maple Chequing,REWARDS,Transfer,\"-1,234.50\",paid from savings,documents/x.pdf\n");
        let rows = manual_entries(&m, "manual:test").unwrap();
        assert_eq!((rows.len(), rows[0].amount_cents, rows[0].category.as_str()), (1, -123_450, "Transfer"));
        assert_eq!(rows[0].id, manual_entries(&m, "manual:test").unwrap()[0].id);

        let g = file("merges.csv", "from,into\nRewards Card Gold,Rewards Card\n");
        assert_eq!(merges(&g).unwrap(), [("Rewards Card Gold".to_string(), "Rewards Card".to_string())]);

        let o = file("overrides.csv", "account,date,amount,payee_contains,source,action,category,payee,new_amount,memo\n\
            Chequing,2023-04-03,12345.67,ACTIVE,,set,Equity:Shares sold,,,share sale\n\
            Visa,2023-03-30,-987.65,Starting Balance,sheet,exclude,,,,replaced by YNAB history\n");
        let ov = overrides(&o).unwrap();
        assert_eq!(ov[0].amount_cents, 1_234_567);
        assert!(matches!(&ov[0].action, OverrideAction::Set { category: Some(c), .. } if c == "Equity:Shares sold"));
        assert_eq!((ov[1].action.clone(), ov[1].source.as_deref()), (OverrideAction::Exclude, Some("sheet")));
        for p in [m, g, o] {
            std::fs::remove_file(p).unwrap();
        }
    }
}

/// One line of a budget file: a plan and/or a note. An empty category is the month's own note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetLine {
    pub month: crate::budget::Month,
    pub category: String,
    /// Signed like transactions (spending negative); None leaves the plan alone.
    pub planned_cents: Option<i64>,
    pub note: String,
}

/// Budget file: `month,category,planned,note` (month as YYYY-MM).
pub fn budget_lines(path: &Path) -> Result<Vec<BudgetLine>> {
    let (h, rows) = records(path)?;
    let (m, c, p, n) = (column(&h, "month")?, column(&h, "category")?, column(&h, "planned")?, column(&h, "note")?);
    rows.iter()
        .map(|r| {
            Ok(BudgetLine {
                month: crate::budget::Month::parse(&r[m]).with_context(|| format!("bad month {:?}", &r[m]))?,
                category: r[c].to_string(),
                planned_cents: if r[p].is_empty() { None } else { Some(parse_cents(&r[p])?) },
                note: r[n].to_string(),
            })
        })
        .collect()
}

/// Category settings file: `category,kind,rollover` (kind income/fixed/variable/expense/off,
/// rollover yes or empty).
pub fn budget_kinds(path: &Path) -> Result<Vec<(String, crate::budget::Kind, bool)>> {
    let (h, rows) = records(path)?;
    let (c, k, r) = (column(&h, "category")?, column(&h, "kind")?, column(&h, "rollover")?);
    rows.iter()
        .map(|row| {
            let kind = crate::budget::Kind::parse(&row[k]).with_context(|| format!("bad kind {:?}", &row[k]))?;
            Ok((row[c].to_string(), kind, matches!(row[r].to_lowercase().as_str(), "yes" | "y" | "true" | "1")))
        })
        .collect()
}

/// Shared categories file: `account,category,usual` (usual per month, signed like the shared
/// account's entries; empty: worked out from the last three months).
pub fn shared_categories(path: &Path) -> Result<Vec<(String, String, Option<i64>)>> {
    let (h, rows) = records(path)?;
    let (a, c, u) = (column(&h, "account")?, column(&h, "category")?, column(&h, "usual")?);
    rows.iter()
        .map(|r| Ok((r[a].to_string(), r[c].to_string(), if r[u].is_empty() { None } else { Some(parse_cents(&r[u])?) })))
        .collect()
}

/// The `category` column of a file, in order.
pub fn category_order(path: &Path) -> Result<Vec<String>> {
    let (h, rows) = records(path)?;
    let c = column(&h, "category")?;
    Ok(rows.iter().map(|r| r[c].to_string()).filter(|n| !n.is_empty()).collect())
}

/// Bills file: `name,account,category,amount,every,interval,start,until,match`, optionally
/// `settles` (the shared account a settle-up pays out), `window` (days), `card` and
/// `closing_day` (a card payment: the card and the day its statement closes); amount signed
/// (bills negative, paycheques positive), every week/month/year.
pub fn bills(path: &Path) -> Result<Vec<crate::budget::NewBill>> {
    let (h, rows) = records(path)?;
    let col = |n: &str| column(&h, n);
    let (name, account, category, amount, every, interval, start, until, matcher) =
        (col("name")?, col("account")?, col("category")?, col("amount")?, col("every")?, col("interval")?, col("start")?, col("until")?, col("match")?);
    let (settles, window) = (column(&h, "settles").ok(), column(&h, "window").ok());
    let (card, closing) = (column(&h, "card").ok(), column(&h, "closing_day").ok());
    rows.iter()
        .map(|r| {
            let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").with_context(|| format!("bad date {s:?}"));
            Ok(crate::budget::NewBill {
                name: r[name].to_string(),
                account: r[account].to_string(),
                category: r[category].to_string(),
                amount_cents: parse_cents(&r[amount])?,
                every: crate::budget::Every::parse(&r[every]).with_context(|| format!("bad repeat {:?}", &r[every]))?,
                interval: if r[interval].is_empty() { 1 } else { r[interval].parse().with_context(|| format!("bad interval {:?}", &r[interval]))? },
                start: d(&r[start])?,
                until: if r[until].is_empty() { None } else { Some(d(&r[until])?) },
                matcher: r[matcher].to_string(),
                settles: settles.map(|c| r[c].to_string()).unwrap_or_default(),
                window_days: match window.map(|c| &r[c]) {
                    Some(w) if !w.is_empty() => Some(w.parse().with_context(|| format!("bad window {w:?}"))?),
                    _ => None,
                },
                card: card.map(|c| r[c].to_string()).unwrap_or_default(),
                closing_day: match closing.map(|c| &r[c]) {
                    Some(d) if !d.is_empty() => Some(d.parse().with_context(|| format!("bad closing day {d:?}"))?),
                    _ => None,
                },
            })
        })
        .collect()
}
