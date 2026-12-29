//! Ctrl+V on a transaction: files copied in a file manager, or a screenshot. Slint 1.19 does not
//! hand drops or file clipboards from other apps to the app, so this reads the system clipboard
//! itself (arboard: Wayland or X11 on Linux, the system clipboard on Windows and macOS).

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

thread_local! {
    // On Linux the text is there to paste only while the clipboard it was put through exists.
    static COPIED: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
}

/// Puts text on the clipboard.
pub fn copy(text: String) -> Result<()> {
    COPIED.with_borrow_mut(|kept| {
        let clipboard = match kept {
            Some(c) => c,
            None => kept.insert(arboard::Clipboard::new().context("cannot reach the clipboard")?),
        };
        clipboard.set_text(text).context("cannot copy to the clipboard")
    })
}

/// What the clipboard holds that can be attached: existing files, or one image written to
/// `scratch` as PNG (the caller copies it into the store and may delete it).
pub fn paste(scratch: &Path) -> Result<Vec<PathBuf>> {
    let mut clipboard = arboard::Clipboard::new().context("cannot reach the clipboard")?;
    if let Ok(list) = clipboard.get().file_list() {
        let files: Vec<PathBuf> = list.into_iter().filter(|p| p.is_file()).collect();
        if !files.is_empty() {
            return Ok(files);
        }
    }
    if let Ok(image) = clipboard.get_image() {
        let (w, h) = (image.width as u32, image.height as u32);
        let rgba = image::RgbaImage::from_raw(w, h, image.bytes.into_owned()).context("the pasted image is malformed")?;
        std::fs::create_dir_all(scratch)?;
        let name = format!("Pasted image {}.png", chrono::Local::now().format("%Y-%m-%d %H.%M.%S"));
        let path = scratch.join(name);
        rgba.save_with_format(&path, image::ImageFormat::Png)?;
        return Ok(vec![path]);
    }
    bail!("The clipboard holds no files or image. Copy files in the file manager, or take a screenshot, then press Ctrl+V.")
}
