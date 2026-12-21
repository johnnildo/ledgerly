//! Rows for the attachments panel.

use crate::{AttRow, FilePickRow, TxLinkRow};
use ledgerly_core::{Attachment, Tx};
use std::collections::HashMap;
use std::path::Path;

/// "820 B", "48 KB", "1.2 MB".
pub fn human_bytes(n: i64) -> String {
    let n = n as f64;
    if n < 1024.0 {
        format!("{n} B")
    } else if n < 1024.0 * 1024.0 {
        format!("{:.0} KB", n / 1024.0)
    } else {
        format!("{:.1} MB", n / (1024.0 * 1024.0))
    }
}

use crate::preview::extension;

/// "18 Nov 2026" from an RFC 3339 timestamp.
fn added_on(rfc3339: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(rfc3339).map_or_else(|_| rfc3339.to_string(), |d| d.format("%-d %b %Y").to_string())
}

/// "PDF · 1.2 MB · added 18 Nov 2026".
pub fn detail(a: &Attachment) -> String {
    let ext = extension(&a.name);
    let kind = if ext.is_empty() { "FILE".to_string() } else { ext.to_uppercase() };
    format!("{kind} · {} · added {}", human_bytes(a.bytes), added_on(&a.added))
}

pub fn kind_label(a: &Attachment) -> String {
    let ext = extension(&a.name);
    if ext.is_empty() { "FILE".to_string() } else { ext.to_uppercase() }
}

/// Panel rows; images and already-rendered PDF pages get a thumbnail.
pub fn rows(list: &[Attachment], store: &Path, previews: &Path) -> Vec<AttRow> {
    list.iter()
        .map(|a| {
            let thumb_path = match crate::preview::kind(&a.name) {
                crate::preview::Kind::Image => Some(store.join(&a.file)),
                crate::preview::Kind::Pdf => crate::preview::cached_pdf(a, previews, 160),
                _ => None,
            };
            let thumb = thumb_path.and_then(|p| slint::Image::load_from_path(&p).ok());
            AttRow {
                id: a.id as i32,
                name: a.name.as_str().into(),
                detail: detail(a).into(),
                kind: kind_label(a).into(),
                has_thumb: thumb.is_some(),
                thumb: thumb.unwrap_or_default(),
            }
        })
        .collect()
}

/// Rows for the panel's picker of stored files: what each is and where it is attached.
pub fn pick_rows(list: &[&Attachment], txs: &HashMap<&str, &Tx>, store: &Path, previews: &Path) -> Vec<FilePickRow> {
    let owned: Vec<Attachment> = list.iter().map(|a| (*a).clone()).collect();
    rows(&owned, store, previews)
        .into_iter()
        .zip(list)
        .map(|(r, a)| {
            let on: Vec<&Tx> = a.tx_ids.iter().filter_map(|t| txs.get(t.as_str()).copied()).collect();
            let note = match (a.tx_ids.len(), on.first()) {
                (0, _) => "Unattached".to_string(),
                (1, Some(t)) => format!("On {} · {}", if t.payee.is_empty() { "(no payee)" } else { &t.payee }, crate::register::pretty_date(&t.date)),
                (1, None) => "On a transaction that is gone".to_string(),
                (n, _) => format!("On {n} transactions"),
            };
            FilePickRow {
                id: r.id,
                name: r.name,
                detail: r.detail,
                kind: r.kind,
                has_thumb: r.has_thumb,
                thumb: r.thumb,
                note: note.into(),
                unattached: a.tx_ids.is_empty(),
            }
        })
        .collect()
}

/// A transaction as the Attachments page lists it beside a file, or in its picker.
pub fn link_row(t: &Tx, on: bool) -> TxLinkRow {
    TxLinkRow {
        tx_id: t.id.as_str().into(),
        title: format!("{} · {}", crate::register::pretty_date(&t.date), if t.payee.is_empty() { "(no payee)" } else { &t.payee }).into(),
        detail: format!("{} · {}", t.account, if t.category.is_empty() { "Uncategorised" } else { &t.category }).into(),
        amount: crate::register::money(t.amount_cents).into(),
        positive: t.amount_cents > 0,
        on,
    }
}

/// What the transaction picker's search looks in, lower case: dates as stored and as shown,
/// payee, account, category, memo, and the amount with and without its thousands commas.
pub fn tx_search_text(t: &Tx) -> String {
    let cents = t.amount_cents.unsigned_abs();
    format!(
        "{} {} {} {} {} {} {} {}.{:02}",
        t.date,
        crate::register::pretty_date(&t.date),
        t.payee,
        t.account,
        t.category,
        t.memo,
        crate::register::money(t.amount_cents),
        cents / 100,
        cents % 100
    )
    .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_dates_read_well() {
        assert_eq!(human_bytes(820), "820 B");
        assert_eq!(human_bytes(49_152), "48 KB");
        assert_eq!(human_bytes(1_258_291), "1.2 MB");
        assert_eq!(added_on("2026-11-18T14:05:00-05:00"), "18 Nov 2026");
        assert_eq!(extension("Receipt.JPEG"), "jpeg");
    }

    #[test]
    fn the_picker_finds_an_amount_however_it_is_typed() {
        let t = Tx { date: "2026-12-18".into(), payee: "Trade".into(), account: "Brokerage".into(), amount_cents: -123_456, ..Default::default() };
        let hay = tx_search_text(&t);
        for typed in ["1234.56", "1,234.56", "2026-12", "18 dec", "brokerage"] {
            assert!(hay.contains(typed), "{typed} not in {hay}");
        }
    }
}
