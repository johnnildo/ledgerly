//! A CSV dump of a spreadsheet's "Register" table:
//! Transaction ID, Account, Date (YYYY-MM-DD), Payee, Category, Memo, Amount.
//!
//! The Sheet's Transaction ID is not unique (a split parent and its children share it) and is
//! empty on some hand-entered rows, so the stored ID is derived from it plus the other fields.

use super::read_csv_text;
use crate::{NewTx, ids::OccurrenceCounter, money::parse_cents};
use anyhow::{Context, Result};
use chrono::NaiveDate;
use std::path::Path;

pub const SOURCE: &str = "sheet";

pub fn parse_file(path: &Path) -> Result<Vec<NewTx>> {
    parse_str(&read_csv_text(path)?)
}

pub fn parse_str(text: &str) -> Result<Vec<NewTx>> {
    let mut reader = csv::Reader::from_reader(text.as_bytes());
    let mut ids = OccurrenceCounter::default();
    let mut out = Vec::new();
    for (line, rec) in reader.records().enumerate() {
        let r = rec?;
        let ctx = || format!("sheet row {}", line + 2);
        let field = |i: usize| r.get(i).unwrap_or("").trim().to_string();
        let (txid, account, date, payee, category, memo, amount) =
            (field(0), field(1), field(2), field(3), field(4), field(5), field(6));
        if account.is_empty() && date.is_empty() && amount.is_empty() {
            continue;
        }
        let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").with_context(ctx)?.to_string();
        let amount_cents = parse_cents(&amount).with_context(ctx)?;
        let id = ids.derived_id(SOURCE, &[&txid, &account, &date, &payee, &memo, &amount_cents.to_string()]);
        let external_id = super::ofx::normalize_fitid(&txid);
        out.push(NewTx { id, source: SOURCE.into(), account, date, payee, category, memo, amount_cents, external_id });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_rows_sharing_an_id_stay_distinct() {
        let csv = "Transaction ID,Account,Date,Payee,Category,Memo,Amount
000104,Chequing,2025-03-17,ABM,Split,EF1C;ABM,-62.5
000104,Chequing,2025-03-17,ABM,Kids:Purchases,Split(1/2),-12.5
000104,Chequing,2025-03-17,ABM,Health:Grooming,Split(2/2),-50
,Casey,2026-11-01,Groceries,Food:Groceries,,-480.00000000003274
,,,,,,
";
        let txs = parse_str(csv).unwrap();
        assert_eq!(txs.len(), 4);
        assert_eq!(txs[0].amount_cents, -6_250);
        assert_eq!(txs[3].amount_cents, -48_000);
        let mut ids: Vec<_> = txs.iter().map(|t| t.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 4);
    }
}
