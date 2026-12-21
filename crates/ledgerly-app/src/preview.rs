//! Previews of attached files: images as they are, a PDF's first page rendered in-process (hayro)
//! and cached under ~/.cache/ledgerly/previews, the start of emails and text files.

use ledgerly_core::Attachment;
use std::path::{Path, PathBuf};

pub const IMAGES: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
const TEXTS: &[&str] = &["txt", "csv", "md", "json", "eml", "log"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Pdf,
    Text,
    Other,
}

pub fn extension(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn kind(name: &str) -> Kind {
    let ext = extension(name);
    if IMAGES.contains(&ext.as_str()) {
        Kind::Image
    } else if ext == "pdf" {
        Kind::Pdf
    } else if TEXTS.contains(&ext.as_str()) {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// The rendered PDF page if it is already cached (never renders).
pub fn cached_pdf(a: &Attachment, cache: &Path, width: u32) -> Option<PathBuf> {
    let out = cache.join(format!("{}-{width}.png", a.sha256));
    out.is_file().then_some(out)
}

/// Marks a PDF whose first page could not be drawn at `width`, so it is not tried again on every
/// refresh (each try ends in a refresh of the page that asked: an endless loop).
fn failed_marker(a: &Attachment, cache: &Path, width: u32) -> PathBuf {
    cache.join(format!(".{}-{width}.failed", a.sha256))
}

/// The PDF's first page could not be drawn before: show the file icon, don't try again.
pub fn render_failed(a: &Attachment, cache: &Path, width: u32) -> bool {
    failed_marker(a, cache, width).is_file()
}

/// An image file to show for the attachment, rendering a PDF's first page if needed.
/// `width` is the rendered width in pixels (small for list thumbnails, large for previews).
pub fn image_for(a: &Attachment, store: &Path, cache: &Path, width: u32) -> Option<PathBuf> {
    let file = store.join(&a.file);
    match kind(&a.name) {
        Kind::Image => file.is_file().then_some(file),
        Kind::Pdf => {
            let out = cache.join(format!("{}-{width}.png", a.sha256));
            if out.is_file() {
                return Some(out);
            }
            if render_failed(a, cache, width) {
                return None;
            }
            std::fs::create_dir_all(cache).ok()?;
            let Some(png) = render_first_page(&file, width) else {
                if file.is_file() {
                    let _ = std::fs::write(failed_marker(a, cache, width), b"");
                }
                return None;
            };
            let partial = cache.join(format!(".{}-{width}.png", a.sha256));
            std::fs::write(&partial, png).ok()?;
            std::fs::rename(&partial, &out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

/// The first page of a PDF as PNG bytes, `width` pixels wide, rendered in-process (hayro). A PDF
/// it cannot read, or one that trips it up, gives no preview rather than a crash.
pub fn render_first_page(file: &Path, width: u32) -> Option<Vec<u8>> {
    let data = std::fs::read(file).ok()?;
    std::panic::catch_unwind(move || {
        let pdf = hayro::hayro_syntax::Pdf::new(data).ok()?;
        let page = pdf.pages().first()?;
        let (page_width, _) = page.render_dimensions();
        if page_width <= 0.0 {
            return None;
        }
        let scale = width as f32 / page_width;
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings { x_scale: scale, y_scale: scale, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        );
        pixmap.into_png().ok()
    })
    .ok()
    .flatten()
}

/// The start of a text attachment; for an email its headers and the plain part of the body.
pub fn text_for(a: &Attachment, store: &Path) -> String {
    if kind(&a.name) != Kind::Text {
        return String::new();
    }
    let Ok(bytes) = std::fs::read(store.join(&a.file)) else { return String::new() };
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(256 * 1024)]).into_owned();
    if extension(&a.name) == "eml" { email_summary(&text) } else { first_lines(&text, 60) }
}

fn first_lines(text: &str, n: usize) -> String {
    text.lines().take(n).collect::<Vec<_>>().join("\n")
}

/// From, To, Date and Subject, then the readable start of the body (tags and base64 dropped).
fn email_summary(raw: &str) -> String {
    let (head, body) = raw.split_once("\r\n\r\n").or_else(|| raw.split_once("\n\n")).unwrap_or((raw, ""));
    let unfolded = head.replace("\r\n ", " ").replace("\n ", " ").replace("\r\n\t", " ").replace("\n\t", " ");
    let mut out = Vec::new();
    for key in ["From", "To", "Date", "Subject"] {
        if let Some(v) = unfolded.lines().find_map(|l| l.strip_prefix(&format!("{key}:"))) {
            out.push(format!("{key}: {}", v.trim()));
        }
    }
    out.push(String::new());
    let readable: Vec<&str> = body
        .lines()
        .map(str::trim_end)
        .filter(|l| {
            !l.starts_with("--")
                && !l.starts_with("Content-")
                && !(l.len() > 60 && !l.contains(' '))
                && !l.trim_start().starts_with('<')
        })
        .take(40)
        .collect();
    out.push(readable.join("\n"));
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_that_cannot_be_drawn_is_tried_once() {
        let dir = std::env::temp_dir().join(format!("ledgerly-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (store, cache) = (dir.join("store"), dir.join("cache"));
        std::fs::create_dir_all(store.join("ab")).unwrap();
        // Says it is a PDF, but is not one a renderer can read (like an encrypted bank statement).
        std::fs::write(store.join("ab/abcd.pdf"), b"%PDF-1.6\nnot really\n").unwrap();
        let a = Attachment { id: 1, tx_ids: vec!["t".into()], file: "ab/abcd.pdf".into(), name: "fatura.pdf".into(), bytes: 20, sha256: "abcd".into(), added: String::new() };
        assert!(!render_failed(&a, &cache, 160));
        assert_eq!(image_for(&a, &store, &cache, 160), None);
        assert!(render_failed(&a, &cache, 160), "the failure must be remembered");
        assert!(!render_failed(&a, &cache, 1100), "per size: the big preview has its own try");
        assert_eq!(cached_pdf(&a, &cache, 160), None);
        // A file that is not there yet (still coming from Dropbox) is not marked as unreadable.
        let missing = Attachment { file: "ab/ffff.pdf".into(), sha256: "ffff".into(), ..a.clone() };
        assert_eq!(image_for(&missing, &store, &cache, 160), None);
        assert!(!render_failed(&missing, &cache, 160));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn kinds_and_email_headers() {
        assert_eq!(kind("Receipt.JPG"), Kind::Image);
        assert_eq!(kind("statement.pdf"), Kind::Pdf);
        assert_eq!(kind("2023-04-03_x.eml"), Kind::Text);
        assert_eq!(kind("claim.msg"), Kind::Other);
        let raw = "From: Maple Bank <notify@x>\r\nSubject: INTERAC e-Transfer:\r\n your transfer\r\nDate: Mon, 3 Apr 2023\r\n\r\nHi JORDAN,\r\nYour money transfer was deposited.\r\n";
        let s = email_summary(raw);
        assert!(s.starts_with("From: Maple Bank <notify@x>\nDate: Mon, 3 Apr 2023\nSubject: INTERAC e-Transfer: your transfer"), "{s}");
        assert!(s.contains("Your money transfer was deposited."));
    }
}
