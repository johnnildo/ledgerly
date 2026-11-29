//! YNAB4 "Register.csv" exports.
//!
//! Columns: Account, Flag, Check Number, Date, Payee, Category, Master Category, Sub Category,
//! Memo, Outflow, Inflow, Cleared, Running Balance. Splits arrive as one row per split line with
//! a "(Split n/N)" memo. Transfers have an empty category and a "Transfer : <account>" payee.
//! The date order depends on the locale of the PC that exported the file, so it is detected
//! per file (one 2025 export is month-first, the others day-first).

use super::read_csv_text;
use crate::{NewTx, ids::OccurrenceCounter, money::parse_cents};
use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateOrder {
    DayFirst,
    MonthFirst,
}

pub fn detect_date_order<'a>(dates: impl IntoIterator<Item = &'a str>) -> Result<DateOrder> {
    let (mut first_over_12, mut second_over_12) = (false, false);
    for d in dates {
        let mut parts = d.split('/');
        let a: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let b: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
        first_over_12 |= a > 12;
        second_over_12 |= b > 12;
    }
    match (first_over_12, second_over_12) {
        (true, false) => Ok(DateOrder::DayFirst),
        (false, true) => Ok(DateOrder::MonthFirst),
        (true, true) => bail!("dates are mixed day-first and month-first"),
        (false, false) => bail!("cannot tell day-first from month-first: no day above 12"),
    }
}

fn parse_date(s: &str, order: DateOrder) -> Result<NaiveDate> {
    let fmt = match order {
        DateOrder::DayFirst => "%d/%m/%Y",
        DateOrder::MonthFirst => "%m/%d/%Y",
    };
    NaiveDate::parse_from_str(s, fmt).with_context(|| format!("bad date {s:?}"))
}

/// Parses one export. `source` names the budget, e.g. "ynab4:My Budget".
pub fn parse_file(path: &Path, source: &str) -> Result<Vec<NewTx>> {
    parse_str(&read_csv_text(path)?, source)
}

pub fn parse_str(text: &str, source: &str) -> Result<Vec<NewTx>> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let headers = reader.headers()?.clone();
    let col = |name: &str| {
        headers.iter().position(|h| h == name).with_context(|| format!("missing column {name:?}"))
    };
    let (c_account, c_date, c_payee, c_category, c_memo, c_out, c_in) = (
        col("Account")?,
        col("Date")?,
        col("Payee")?,
        col("Category")?,
        col("Memo")?,
        col("Outflow")?,
        col("Inflow")?,
    );
    let records = reader.records().collect::<Result<Vec<_>, _>>()?;
    let order = detect_date_order(records.iter().map(|r| &r[c_date]))?;

    let mut ids = OccurrenceCounter::default();
    let mut out = Vec::with_capacity(records.len());
    for (line, r) in records.iter().enumerate() {
        let ctx = || format!("{source} row {}", line + 2);
        let date = parse_date(&r[c_date], order).with_context(ctx)?.to_string();
        let amount_cents = parse_cents(&r[c_in]).with_context(ctx)? - parse_cents(&r[c_out]).with_context(ctx)?;
        let payee = r[c_payee].trim().to_string();
        let category = match r[c_category].trim() {
            "" if payee.starts_with("Transfer :") => "Transfer".to_string(),
            c => c.to_string(),
        };
        let account = r[c_account].trim().to_string();
        let memo = r[c_memo].trim().to_string();
        let id = ids.derived_id(source, &[&account, &date, &payee, &memo, &amount_cents.to_string()]);
        out.push(NewTx { id, source: source.to_string(), account, date, payee, category, memo, amount_cents, external_id: String::new() });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\"Account\",\"Flag\",\"Check Number\",\"Date\",\"Payee\",\"Category\",\"Master Category\",\"Sub Category\",\"Memo\",\"Outflow\",\"Inflow\",\"Cleared\",\"Running Balance\"
\"Maple Chequing\",,,05/11/2012,\"Starting Balance\",\"Pre-YNAB Debt:Maple Chequing\",\"Hidden Categories\",\"x\",,$0.00,$4321.09,C,$4321.09
\"Maple Chequing\",,,05/11/2012,\"Transfer : Maple Savings\",,,,\"Transfer - Transfer to SAVINGS ACCOUNT\",$1600.00,$0.00,C,$2721.09
\"Maple Chequing\",,,05/11/2012,\"Transfer : Maple Savings\",,,,\"Transfer - Transfer to SAVINGS ACCOUNT\",$1600.00,$0.00,C,$1121.09
\"Maple Chequing\",,,25/03/2013,\"OTHER BANK ATM W/D\",\"Living:Fees\",\"Hidden Categories\",\"x\",\"(Split 1/2) \",$1.25,$0.00,C,$1119.84
";

    #[test]
    fn parses_amounts_transfers_and_duplicates() {
        let txs = parse_str(SAMPLE, "ynab4:test").unwrap();
        assert_eq!(txs.len(), 4);
        assert_eq!(txs[0].date, "2012-11-05");
        assert_eq!(txs[0].amount_cents, 432_109);
        assert_eq!(txs[1].category, "Transfer");
        assert_eq!(txs[1].amount_cents, -160_000);
        assert_ne!(txs[1].id, txs[2].id, "same-day duplicate transfers stay distinct");
        assert_eq!(txs[3].date, "2013-03-25");
        assert_eq!(txs[3].memo, "(Split 1/2)");
    }

    #[test]
    fn detects_date_order() {
        assert_eq!(detect_date_order(["25/03/2013", "05/11/2012"]).unwrap(), DateOrder::DayFirst);
        assert_eq!(detect_date_order(["05/15/2023"]).unwrap(), DateOrder::MonthFirst);
        assert!(detect_date_order(["01/02/2023"]).is_err());
        assert!(detect_date_order(["13/01/2023", "01/13/2023"]).is_err());
    }
}
