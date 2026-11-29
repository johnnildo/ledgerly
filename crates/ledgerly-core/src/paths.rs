//! XDG locations (~/.local/share/ledgerly, ~/.cache/ledgerly), never hard-coded.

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
