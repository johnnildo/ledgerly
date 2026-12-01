//! Where Ledgerly keeps its files, as each system expects (on Linux the XDG folders:
//! ~/.local/share/ledgerly, ~/.cache/ledgerly, ~/.local/state/ledgerly), never hard-coded.

use anyhow::{Context, Result};
use directories::ProjectDirs;
use std::path::PathBuf;

fn dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("", "", "ledgerly").context("no home directory")
}

pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs()?.data_dir().to_path_buf())
}

/// Settings (~/.config/ledgerly).
pub fn config_dir() -> Result<PathBuf> {
    Ok(dirs()?.config_dir().to_path_buf())
}

pub fn cache_dir() -> Result<PathBuf> {
    Ok(dirs()?.cache_dir().to_path_buf())
}

/// The database: ~/.local/share/ledgerly/ledgerly.db. (Until 18-Nov-2026 the development
/// database lived in the cache folder as spike.db.)
pub fn database() -> Result<PathBuf> {
    Ok(data_dir()?.join("ledgerly.db"))
}

/// Attachment files, stored under their SHA-256 (see `Db::add_attachment`).
pub fn attachments_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("attachments"))
}

/// The log file's folder, where each system keeps them: ~/Library/Logs/Ledgerly on a Mac,
/// %LOCALAPPDATA%\ledgerly\logs on Windows, ~/.local/state/ledgerly on Linux.
pub fn log_dir() -> Result<PathBuf> {
    log_dir_here()
}

#[cfg(target_os = "macos")]
fn log_dir_here() -> Result<PathBuf> {
    let base = directories::BaseDirs::new().context("no home directory")?;
    Ok(base.home_dir().join("Library/Logs/Ledgerly"))
}

#[cfg(windows)]
fn log_dir_here() -> Result<PathBuf> {
    let base = directories::BaseDirs::new().context("no home directory")?;
    Ok(base.data_local_dir().join("ledgerly").join("logs"))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn log_dir_here() -> Result<PathBuf> {
    let d = dirs()?;
    Ok(d.state_dir().unwrap_or(d.data_local_dir()).to_path_buf())
}
