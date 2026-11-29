//! OFX and QFX bank exports, in both shapes banks use: SGML (OFX 1.x, leaf tags often without
//! a closing tag, sometimes one element per line, sometimes a whole transaction per line) and
//! XML (OFX 2.x). Only what the import needs is read: the account, each transaction and the
//! balance the bank states.
//!
//! A transaction's id is the bank's FITID with leading zeros stripped: the Python importer
//! compared them that way, so ids it wrote to the Sheet match.

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfxTx {
    pub fitid: String,
    pub date: NaiveDate,
    pub amount_cents: i64,
    pub payee: String,
    pub memo: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The bank's account id (ACCTID): what an account link is keyed on.
    pub acctid: String,
    /// The bank or branch id when the file has one, to tell the user which account it is.
    pub bankid: String,
    /// "CHECKING", "CREDITLINE", "CREDITCARD"…
    pub kind: String,
    pub transactions: Vec<OfxTx>,
    /// The balance the bank states, and its date.
    pub balance: Option<(i64, NaiveDate)>,
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
}

/// "000123456789…" and "123456789…" are the same id.
pub fn normalize_fitid(id: &str) -> String {
    id.trim().trim_start_matches('0').to_string()
}

/// Text of a file the way banks write it: UTF-8, or Windows-1252 (CHARSET:1252), read
/// byte-for-byte as Latin-1 when it is not UTF-8.
fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&nbsp;", " ")
}

/// "20261102020000[-5:EST]", "20251017120000.000[-5:EST]", "20261030" -> the date.
fn ofx_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim().get(..8)?, "%Y%m%d").ok()
}

fn cents(s: &str) -> Result<i64> {
    crate::money::parse_cents(&s.trim().replace(',', "."))
}

/// Tags and their text, in order: ("STMTTRN", None) opens, ("/STMTTRN", None) closes, and
/// ("NAME", Some(value)) is a leaf.
fn tokens(body: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else { break };
        let tag = after[..end].trim().to_uppercase();
        let tail = &after[end + 1..];
        let next = tail.find('<').unwrap_or(tail.len());
        let text = tail[..next].trim();
        if tag.starts_with('?') || tag.starts_with('!') {
            // XML declaration, processing instruction or comment.
        } else if tag.starts_with('/') {
            out.push((tag, None));
        } else if text.is_empty() {
            out.push((tag, None));
        } else {
            out.push((tag, Some(unescape(text))));
        }
        rest = &tail[next..];
    }
    out
}

pub fn parse_file(path: &Path) -> Result<Statement> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    parse_str(&text_of(&bytes)).with_context(|| format!("reading {}", path.display()))
}

pub fn parse_str(text: &str) -> Result<Statement> {
    let Some(start) = text.to_uppercase().find("<OFX>") else { bail!("this is not an OFX or QFX file (no <OFX> element)") };
    let mut st = Statement { acctid: String::new(), bankid: String::new(), kind: String::new(), transactions: Vec::new(), balance: None, from: None, to: None };
    let mut in_tx = false;
    let mut in_ledger = false;
    let mut cur: Vec<(String, String)> = Vec::new();
    let (mut bal_amt, mut bal_date) = (None, None);
    for (tag, value) in tokens(&text[start..]) {
        match (tag.as_str(), value) {
            ("STMTTRN", None) => {
                in_tx = true;
                cur.clear();
            }
            ("/STMTTRN", _) => {
                in_tx = false;
                let get = |k: &str| cur.iter().find(|(t, _)| t == k).map(|(_, v)| v.clone()).unwrap_or_default();
                let fitid = get("FITID");
                let date = ofx_date(&get("DTPOSTED")).with_context(|| format!("transaction {fitid}: no posting date"))?;
                let amount_cents = cents(&get("TRNAMT")).with_context(|| format!("transaction {fitid}: bad amount"))?;
                // Some banks put the payee in <PAYEE><NAME>, which reads the same here.
                st.transactions.push(OfxTx { fitid: normalize_fitid(&fitid), date, amount_cents, payee: get("NAME"), memo: get("MEMO"), kind: get("TRNTYPE") });
            }
            ("LEDGERBAL", None) => in_ledger = true,
            ("/LEDGERBAL", _) => in_ledger = false,
            (t, Some(v)) if in_tx => cur.push((t.to_string(), v)),
            ("BALAMT", Some(v)) if in_ledger => bal_amt = cents(&v).ok(),
            ("DTASOF", Some(v)) if in_ledger => bal_date = ofx_date(&v),
            ("ACCTID", Some(v)) if st.acctid.is_empty() => st.acctid = v.trim().to_string(),
            ("BANKID", Some(v)) if st.bankid.is_empty() => st.bankid = v.trim().to_string(),
            ("ACCTTYPE", Some(v)) if st.kind.is_empty() => st.kind = v.trim().to_string(),
            ("CCACCTFROM", None) if st.kind.is_empty() => st.kind = "CREDITCARD".into(),
            ("DTSTART", Some(v)) if st.from.is_none() => st.from = ofx_date(&v),
            ("DTEND", Some(v)) if st.to.is_none() => st.to = ofx_date(&v),
            _ => {}
        }
    }
    if st.acctid.is_empty() {
        bail!("the file names no account (ACCTID)");
    }
    if let (Some(a), Some(d)) = (bal_amt, bal_date) {
        st.balance = Some((a, d));
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn sgml_with_a_transaction_per_line() {
        let text = "OFXHEADER:100\nDATA:OFXSGML\nCHARSET:1252\n\n<OFX><SIGNONMSGSRSV1><SONRS><STATUS><CODE>0</STATUS></SONRS></SIGNONMSGSRSV1>
<BANKMSGSRSV1><STMTTRNRS><STMTRS><CURDEF>CAD<BANKACCTFROM><BANKID>000000001<ACCTID>00000 1111<ACCTTYPE>CHECKING</BANKACCTFROM>
<BANKTRANLIST><DTSTART>20251017120000.000[-5:EST]<DTEND>20261117120000.000[-5:EST]
<STMTTRN><TRNTYPE>CHECK<DTPOSTED>20251017120000.000[-5:EST]<TRNAMT>-128.40<FITID>0001234567892025101700001<NAME>CITY HYDRO/EZ-PAY<MEMO>CM47;CITY HYDRO/EZ-PAY</STMTTRN>
<STMTTRN><TRNTYPE>INT<DTPOSTED>20251029120000.000[-5:EST]<TRNAMT>0.03<FITID>0001234567892025102900001<MEMO>INTEREST</STMTTRN>
</BANKTRANLIST><LEDGERBAL><BALAMT>480.00<DTASOF>20261117120000.000[-5:EST]</LEDGERBAL></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>";
        let s = parse_str(text).unwrap();
        assert_eq!((s.acctid.as_str(), s.bankid.as_str(), s.kind.as_str()), ("00000 1111", "000000001", "CHECKING"));
        assert_eq!(s.transactions.len(), 2);
        let t = &s.transactions[0];
        assert_eq!((t.fitid.as_str(), t.date, t.amount_cents, t.payee.as_str(), t.memo.as_str()), ("1234567892025101700001", d("2025-10-17"), -12_840, "CITY HYDRO/EZ-PAY", "CM47;CITY HYDRO/EZ-PAY"));
        assert_eq!(s.transactions[1].payee, "", "no NAME: the memo stands alone");
        assert_eq!(s.balance, Some((48_000, d("2026-11-17"))));
        assert_eq!((s.from, s.to), (Some(d("2025-10-17")), Some(d("2026-11-17"))));
    }

    #[test]
    fn sgml_one_tag_per_line_and_credit_cards() {
        let text = "OFXHEADER:100\n\n<OFX>\n<CREDITCARDMSGSRSV1>\n<CCSTMTTRNRS>\n<CCSTMTRS>\n<CCACCTFROM>\n<ACCTID>9999\n</CCACCTFROM>\n<BANKTRANLIST>\n<STMTTRN>\n<TRNTYPE>DEBIT\n<DTPOSTED>20261102020000[-5:EST]\n<TRNAMT>-27.15\n<FITID>26306213603841000\n<NAME>BELL CANADA &amp; CO\n</STMTTRN>\n</BANKTRANLIST>\n<LEDGERBAL>\n<BALAMT>-388.40\n<DTASOF>20261112\n</LEDGERBAL>\n</CCSTMTRS>\n</CCSTMTTRNRS>\n</CREDITCARDMSGSRSV1>\n</OFX>\n";
        let s = parse_str(text).unwrap();
        assert_eq!((s.acctid.as_str(), s.kind.as_str()), ("9999", "CREDITCARD"));
        assert_eq!(s.transactions[0].payee, "BELL CANADA & CO");
        assert_eq!(s.transactions[0].amount_cents, -2_715);
        assert_eq!(s.balance, Some((-38_840, d("2026-11-12"))));
    }

    #[test]
    fn xml_and_garbage() {
        let text = r#"<?xml version="1.0"?><?OFX OFXHEADER="200"?><OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><BANKACCTFROM><BANKID>1</BANKID><ACCTID>99</ACCTID></BANKACCTFROM>
<BANKTRANLIST><STMTTRN><TRNTYPE>DEBIT</TRNTYPE><DTPOSTED>20260101</DTPOSTED><TRNAMT>-1.50</TRNAMT><FITID>A1</FITID><NAME>Shop</NAME></STMTTRN></BANKTRANLIST></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>"#;
        let s = parse_str(text).unwrap();
        assert_eq!((s.acctid.as_str(), s.transactions[0].fitid.as_str(), s.transactions[0].amount_cents), ("99", "A1", -150));
        assert!(parse_str("date,amount\n2026-01-01,5").is_err());
        assert_eq!(normalize_fitid("000104"), "104");
    }
}
