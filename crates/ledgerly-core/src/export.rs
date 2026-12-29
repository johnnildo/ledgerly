//! Transactions for a spreadsheet: a CSV file, or text to paste into its cells.

use crate::{SPLIT, Tx, money::format_cents};
use anyhow::Result;
use std::{io::Write, path::Path};

const HEADER: [&str; 7] = ["Date", "Description", "Account", "Category", "Memo", "Labels", "Amount"];

/// A spreadsheet runs a cell that starts like a formula; bank text must not. An apostrophe in
/// front makes it text.
fn text(s: &str) -> String {
    if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Commas, for a file.
    Csv,
    /// Tabs: pasted into a spreadsheet, each value lands in its own cell.
    Tabs,
}

/// These transactions, each with its labels, in the order given, and how many were written. A
/// split's parent is left out, as its parts are transactions of their own: so an account's
/// amounts add up to its balance.
pub fn table<'a>(format: Format, rows: impl IntoIterator<Item = (&'a Tx, String)>) -> Result<(String, usize)> {
    // A file starts with the mark that says UTF-8: without it Excel garbles accents.
    let (start, delimiter) = match format {
        Format::Csv => ("\u{feff}", b','),
        Format::Tabs => ("", b'\t'),
    };
    let mut out = csv::WriterBuilder::new().delimiter(delimiter).from_writer(start.as_bytes().to_vec());
    out.write_record(HEADER)?;
    let mut n = 0;
    for (t, labels) in rows {
        if t.category.eq_ignore_ascii_case(SPLIT) {
            continue;
        }
        let amount = format_cents(t.amount_cents).replace(',', "");
        out.write_record([&t.date, &text(&t.payee), &text(&t.account), &text(&t.category), &text(&t.memo), &text(&labels), &amount])?;
        n += 1;
    }
    Ok((String::from_utf8(out.into_inner()?)?, n))
}

/// Writes the file; a new one is readable by its owner only.
pub fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(payee: &str, category: &str, cents: i64) -> Tx {
        Tx {
            id: payee.into(), source: "s".into(), account: "Chequing".into(), date: "2026-11-05".into(), payee: payee.into(),
            category_id: None, category: category.into(), memo: String::new(), amount_cents: cents, edited: false,
        }
    }

    #[test]
    fn quotes_text_and_leaves_split_parents_out() {
        let rows = [tx("Café \"Lua\", Main St", "Food:Restaurants", -123_456), tx("Big shop", SPLIT, -5_000), tx("=1+1", "", 7)];
        let labelled = || rows.iter().map(|t| (t, "Trip; Family".to_string()));
        let (file, n) = table(Format::Csv, labelled()).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            file,
            "\u{feff}Date,Description,Account,Category,Memo,Labels,Amount\n\
             2026-11-05,\"Café \"\"Lua\"\", Main St\",Chequing,Food:Restaurants,,Trip; Family,-1234.56\n\
             2026-11-05,'=1+1,Chequing,,,Trip; Family,0.07\n"
        );
        let (pasted, n) = table(Format::Tabs, labelled()).unwrap();
        assert_eq!(n, 2);
        assert!(pasted.starts_with("Date\tDescription\t") && pasted.ends_with("2026-11-05\t'=1+1\tChequing\t\t\tTrip; Family\t0.07\n"), "{pasted}");
    }
}
