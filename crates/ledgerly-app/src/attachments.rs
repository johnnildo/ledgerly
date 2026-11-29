//! Rows for the attachments panel.

use crate::AttRow;
use ledgerly_core::Attachment;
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
}
