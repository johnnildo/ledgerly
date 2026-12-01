//! The log file, `ledgerly.log` in `paths::log_dir`: when Ledgerly started, what it showed
//! (errors among them), and crashes with a backtrace. It stays on this machine; Settings > About
//! opens it. Past 1 MB it is kept as `ledgerly.log.1` and a new one started.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LOG: Mutex<Option<File>> = Mutex::new(None);
const MAX_BYTES: u64 = 1024 * 1024;

pub fn path() -> Option<PathBuf> {
    ledgerly_core::paths::log_dir().ok().map(|d| d.join("ledgerly.log"))
}

/// The log's path as Settings shows it: ~/… for the home folder (not on Windows, where ~ means
/// nothing to most people).
pub fn shown(path: &Path) -> String {
    #[cfg(not(windows))]
    if let Some(rest) = std::env::var_os("HOME").filter(|h| !h.is_empty()).and_then(|h| path.strip_prefix(h).ok().map(Path::to_path_buf)) {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// Opens the log and records crashes in it. Without a log (no home folder, a read-only disk)
/// Ledgerly runs as before.
pub fn init() {
    if let Some(p) = path() {
        let _ = open_at(&p);
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write("CRASH", &format!("{info}\n{}", std::backtrace::Backtrace::force_capture()));
        default(info);
    }));
    info(&format!("Ledgerly {} started on {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
}

fn open_at(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    Ok(())
}

fn write(level: &str, text: &str) {
    let mut log = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(file) = log.as_mut() {
        let _ = writeln!(file, "{} {level:<5} {text}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

pub fn info(text: &str) {
    write("INFO", text);
}

pub fn error(text: &str) {
    write("ERROR", text);
}

/// An error message on its way to the window, written to the log too.
pub fn logged(text: String) -> String {
    error(&text);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_starts_over_past_the_limit() {
        let dir = std::env::temp_dir().join(format!("ledgerly-log-test-{}", std::process::id()));
        let path = dir.join("sub").join("ledgerly.log");
        open_at(&path).unwrap();
        error("Could not reach Splitwise: timed out");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.trim_end().ends_with("ERROR Could not reach Splitwise: timed out"), "{text}");

        fs::write(&path, vec![b'x'; MAX_BYTES as usize + 1]).unwrap();
        open_at(&path).unwrap();
        info("again");
        assert_eq!(fs::metadata(path.with_extension("log.1")).unwrap().len(), MAX_BYTES + 1);
        assert!(fs::read_to_string(&path).unwrap().ends_with("INFO  again\n"));

        *LOG.lock().unwrap() = None;
        fs::remove_dir_all(&dir).unwrap();
    }
}
