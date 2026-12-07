//! The rules for keeping one database in Dropbox and opening it on several computers, one at a
//! time:
//!
//! - The app folder holds `ledgerly.json` (the folder's format), `ledgerly.db` (the database:
//!   the copy that counts), `lock.json` (which computer has it open) and `attachments/`, the
//!   attachment files under the same names as on disk.
//! - Only the lock's holder uploads the database, and only over the revision it last saw, so a
//!   stale copy never replaces a newer one.
//! - The holder rewrites the lock every minute. A lock not rewritten for `STALE` is free to take.
//! - Another computer asks for the database by writing its name into the lock (`want`); the
//!   holder uploads what it has, marks the lock released and goes read-only. If the holder does
//!   not answer within `HANDOVER`, the computer asking takes the lock anyway.
//! - Every write of the lock is conditional on the revision just read, so two computers can never
//!   both take it.
//!
//! Nothing here merges: a computer that lost the lock keeps what it could not upload as a backup.

use crate::dropbox::{FileMeta, Remote, WriteMode, is_conflict};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The folder format this build reads and writes. A folder of a higher format (an encrypted one,
/// say) is refused rather than misread.
pub const FORMAT: u64 = 1;
pub const MANIFEST: &str = "/ledgerly.json";
pub const DATABASE: &str = "/ledgerly.db";
pub const LOCK: &str = "/lock.json";
pub const ATTACHMENTS: &str = "/attachments";

/// A lock not rewritten for this long is free to take.
pub const STALE: Duration = Duration::from_secs(10 * 60);
/// How long a holder has to hand the database over when asked.
pub const HANDOVER: Duration = Duration::from_secs(60);
/// How often the holder rewrites the lock.
pub const HEARTBEAT: Duration = Duration::from_secs(60);

/// Who has the database open, as the lock says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub holder: String,
    /// When the holder took it (RFC 3339).
    pub since: String,
    /// A computer asking for it.
    pub want: Option<String>,
    /// The holder let it go (closed, or handed over).
    pub released: bool,
}

impl Lock {
    fn to_json(&self) -> Vec<u8> {
        json!({ "holder": self.holder, "since": self.since, "want": self.want, "released": self.released }).to_string().into_bytes()
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(bytes).ok()?;
        Some(Self {
            holder: v["holder"].as_str()?.to_string(),
            since: v["since"].as_str().unwrap_or("").to_string(),
            want: v["want"].as_str().map(str::to_string),
            released: v["released"].as_bool().unwrap_or(false),
        })
    }
}

/// The lock as just read: its content, revision, and how long ago it was written.
#[derive(Debug, Clone)]
pub struct LockSeen {
    pub lock: Option<Lock>,
    pub rev: Option<String>,
    pub age: Duration,
}

/// What the lock means for computer `me`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holder {
    Free,
    Me,
    /// Another computer has it; `stale` when it has not been seen for `STALE`.
    Other { device: String, seen: Duration, stale: bool },
}

impl LockSeen {
    pub fn holder(&self, me: &str) -> Holder {
        match &self.lock {
            None => Holder::Free,
            Some(l) if l.released => Holder::Free,
            Some(l) if l.holder == me => Holder::Me,
            Some(l) => Holder::Other { device: l.holder.clone(), seen: self.age, stale: self.age >= STALE },
        }
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn age(modified: DateTime<Utc>) -> Duration {
    (Utc::now() - modified).to_std().unwrap_or_default()
}

fn mode(rev: &Option<String>) -> WriteMode {
    rev.clone().map_or(WriteMode::Add, WriteMode::Update)
}

/// The folder's format; None when the folder has no database yet.
pub fn check_format(r: &dyn Remote) -> Result<Option<u64>> {
    let Some((bytes, _)) = r.download(MANIFEST)? else { return Ok(None) };
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("ledgerly.json in Dropbox is damaged"))?;
    let format = v["format"].as_u64().unwrap_or(0);
    if format > FORMAT || v["encrypted"] == true {
        bail!("The Ledgerly folder in Dropbox was set up by a newer Ledgerly: update this one to open it.");
    }
    Ok(Some(format))
}

pub fn write_format(r: &dyn Remote) -> Result<()> {
    let body = json!({ "format": FORMAT, "encrypted": false, "app": "Ledgerly" }).to_string();
    r.upload(MANIFEST, body.as_bytes(), WriteMode::Overwrite).map(|_| ())
}

pub fn read_lock(r: &dyn Remote) -> Result<LockSeen> {
    Ok(match r.download(LOCK)? {
        None => LockSeen { lock: None, rev: None, age: Duration::ZERO },
        Some((bytes, m)) => LockSeen { lock: Lock::parse(&bytes), rev: Some(m.rev), age: age(m.modified) },
    })
}

/// Takes the lock over `seen` (free, stale, or forced after `HANDOVER`). Fails with a conflict
/// when someone else wrote it first; returns the lock's new revision.
pub fn take(r: &dyn Remote, me: &str, seen: &LockSeen) -> Result<String> {
    let lock = Lock { holder: me.to_string(), since: now(), want: None, released: false };
    Ok(r.upload(LOCK, &lock.to_json(), mode(&seen.rev))?.rev)
}

/// What the holder finds when it rewrites the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Beat {
    /// Still ours; the lock's new revision.
    Kept(String),
    /// Someone asks for it; the lock is unchanged at this revision.
    Wanted { by: String, rev: String },
    /// Someone else has it now (taken after we went quiet, or forced).
    Lost(String),
}

/// The holder's minute-by-minute check: is the lock still ours, does anyone want it?
pub fn beat(r: &dyn Remote, me: &str) -> Result<Beat> {
    let seen = read_lock(r)?;
    let (Some(lock), Some(rev)) = (seen.lock, seen.rev) else { return Ok(Beat::Lost("nobody".into())) };
    if lock.holder != me || lock.released {
        return Ok(Beat::Lost(if lock.released { "nobody".into() } else { lock.holder }));
    }
    if let Some(by) = lock.want.clone().filter(|w| w != me) {
        return Ok(Beat::Wanted { by, rev });
    }
    match r.upload(LOCK, &lock.to_json(), WriteMode::Update(rev)) {
        Ok(m) => Ok(Beat::Kept(m.rev)),
        // Written in between: look again next time.
        Err(e) if is_conflict(&e) => beat(r, me),
        Err(e) => Err(e),
    }
}

/// Like `beat` without rewriting the lock: what the holder checks whenever the folder changes
/// (a rewrite there would wake every other computer, and itself, again).
pub fn peek(r: &dyn Remote, me: &str) -> Result<Beat> {
    let seen = read_lock(r)?;
    let (Some(lock), Some(rev)) = (seen.lock, seen.rev) else { return Ok(Beat::Lost("nobody".into())) };
    if lock.holder != me || lock.released {
        return Ok(Beat::Lost(if lock.released { "nobody".into() } else { lock.holder }));
    }
    Ok(match lock.want.filter(|w| w != me) {
        Some(by) => Beat::Wanted { by, rev },
        None => Beat::Kept(rev),
    })
}

/// Asks the holder for the database: writes `me` into the lock's `want`.
pub fn ask(r: &dyn Remote, me: &str) -> Result<()> {
    for _ in 0..3 {
        let seen = read_lock(r)?;
        let Some(mut lock) = seen.lock else { return Ok(()) };
        lock.want = Some(me.to_string());
        match r.upload(LOCK, &lock.to_json(), mode(&seen.rev)) {
            Ok(_) => return Ok(()),
            Err(e) if is_conflict(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    bail!("the lock in Dropbox kept changing")
}

/// Lets the lock go (closing, or handing over), keeping any `want` so the one asking sees it.
pub fn release(r: &dyn Remote, me: &str) -> Result<()> {
    for _ in 0..3 {
        let seen = read_lock(r)?;
        let Some(mut lock) = seen.lock else { return Ok(()) };
        if lock.holder != me {
            return Ok(());
        }
        lock.released = true;
        match r.upload(LOCK, &lock.to_json(), mode(&seen.rev)) {
            Ok(_) => return Ok(()),
            Err(e) if is_conflict(&e) => continue,
            Err(e) => return Err(e),
        }
    }
    bail!("the lock in Dropbox kept changing")
}

/// Uploads the database over `known` (the revision this computer last saw; None when Dropbox
/// has none). A conflict means another computer uploaded in the meantime.
pub fn upload_db(r: &dyn Remote, bytes: &[u8], known: Option<&str>) -> Result<FileMeta> {
    r.upload(DATABASE, bytes, mode(&known.map(str::to_string)))
}

pub fn download_db(r: &dyn Remote) -> Result<Option<(Vec<u8>, FileMeta)>> {
    r.download(DATABASE)
}

/// The attachment files in Dropbox, as "ab/<sha>.ext".
pub fn remote_attachments(r: &dyn Remote) -> Result<HashSet<String>> {
    let prefix = format!("{ATTACHMENTS}/");
    Ok(r.list(ATTACHMENTS)?.into_iter().filter_map(|m| m.path.strip_prefix(&prefix).map(str::to_string)).collect())
}

/// Uploads attachment `name` ("ab/<sha>.ext"); one already there (same name, same content) is
/// fine.
pub fn upload_attachment(r: &dyn Remote, name: &str, bytes: &[u8]) -> Result<()> {
    match r.upload(&format!("{ATTACHMENTS}/{name}"), bytes, WriteMode::Add) {
        Ok(_) => Ok(()),
        Err(e) if is_conflict(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn download_attachment(r: &dyn Remote, name: &str) -> Result<Option<Vec<u8>>> {
    Ok(r.download(&format!("{ATTACHMENTS}/{name}"))?.map(|(b, _)| b))
}

// ---- This computer's side ----

/// What this computer remembers about the sync, in sync.json next to the database. It is not in
/// the database, which is replaced when a newer one comes down.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    pub enabled: bool,
    /// The revision of the database in Dropbox that the local one matches.
    pub db_rev: Option<String>,
    /// Who is signed in, to show in Settings.
    pub account: String,
    /// `Db::fingerprint` of the last copy sent to or taken from Dropbox: a local database that
    /// no longer matches it was changed while not syncing.
    pub db_sha: Option<String>,
}

impl Local {
    pub fn path() -> Result<PathBuf> {
        Ok(crate::paths::data_dir()?.join("sync.json"))
    }

    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Self {
            enabled: v["enabled"].as_bool().unwrap_or(false),
            db_rev: v["db_rev"].as_str().map(str::to_string),
            account: v["account"].as_str().unwrap_or("").to_string(),
            db_sha: v["db_sha"].as_str().map(str::to_string),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = json!({ "enabled": self.enabled, "db_rev": self.db_rev, "account": self.account, "db_sha": self.db_sha }).to_string();
        let tmp = path.with_extension("json.part");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// This computer's name, as other computers see it in the lock.
pub fn device_name() -> String {
    if let Some(name) = std::env::var("LEDGERLY_DEVICE").ok().filter(|n| !n.trim().is_empty()) {
        return name.trim().to_string();
    }
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok().and_then(|o| String::from_utf8(o.stdout).ok())
    } else {
        std::fs::read_to_string("/etc/hostname").ok().or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok())
    };
    name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "this computer".into())
}

// ---- A stand-in for Dropbox ----

/// Dropbox in memory, for tests and the headless check: files with revisions, conditional
/// uploads, and a clock that can be moved to age the lock.
#[derive(Default)]
pub struct Memory {
    files: Mutex<HashMap<String, (Vec<u8>, FileMeta)>>,
    next: Mutex<u64>,
    /// Added to every file's age, as if that much time had passed.
    pub shift: Mutex<chrono::Duration>,
}

impl Memory {
    /// Pretends `d` has passed since every file was written.
    pub fn pass(&self, d: Duration) {
        if let Ok(mut s) = self.shift.lock() {
            *s += chrono::Duration::from_std(d).unwrap_or_default();
        }
    }

    /// A new revision; written now by the real clock (`aged` applies the shift when read).
    fn stamp(&self) -> (String, DateTime<Utc>) {
        let mut n = self.next.lock().expect("lock");
        *n += 1;
        (format!("rev{:04}", *n), Utc::now() + *self.shift.lock().expect("lock"))
    }

    pub fn has(&self, path: &str) -> bool {
        self.files.lock().expect("lock").contains_key(&path.to_lowercase())
    }
}

impl Remote for Memory {
    fn metadata(&self, path: &str) -> Result<Option<FileMeta>> {
        Ok(self.files.lock().expect("lock").get(&path.to_lowercase()).map(|(_, m)| self.aged(m)))
    }

    fn download(&self, path: &str) -> Result<Option<(Vec<u8>, FileMeta)>> {
        Ok(self.files.lock().expect("lock").get(&path.to_lowercase()).map(|(b, m)| (b.clone(), self.aged(m))))
    }

    fn upload(&self, path: &str, bytes: &[u8], mode: WriteMode) -> Result<FileMeta> {
        let key = path.to_lowercase();
        let mut files = self.files.lock().expect("lock");
        let current = files.get(&key).map(|(_, m)| m.rev.clone());
        let allowed = match (&mode, &current) {
            (WriteMode::Add, None) | (WriteMode::Overwrite, _) => true,
            (WriteMode::Update(rev), Some(cur)) => rev == cur,
            _ => false,
        };
        if !allowed {
            return Err(anyhow!(crate::dropbox::Conflict));
        }
        let (rev, at) = self.stamp();
        let m = FileMeta { path: key.clone(), rev, size: bytes.len() as u64, modified: at };
        files.insert(key, (bytes.to_vec(), m.clone()));
        Ok(m)
    }

    fn list(&self, folder: &str) -> Result<Vec<FileMeta>> {
        let prefix = format!("{}/", folder.to_lowercase());
        Ok(self.files.lock().expect("lock").values().filter(|(_, m)| folder.is_empty() || m.path.starts_with(&prefix)).map(|(_, m)| self.aged(m)).collect())
    }

    fn cursor(&self) -> Result<String> {
        Ok(self.next.lock().expect("lock").to_string())
    }

    fn wait(&self, cursor: &str, _seconds: u64) -> Result<bool> {
        Ok(self.next.lock().expect("lock").to_string() != cursor)
    }

    fn account(&self) -> Result<String> {
        Ok("Test Account (test@example.com)".into())
    }
}

/// A local folder standing in for Dropbox, for trying the sync without an app key: two copies of
/// Ledgerly on one computer, each with its own data folder (and `LEDGERLY_DEVICE`), pointed at
/// the same folder with `LEDGERLY_SYNC_FOLDER`. A file's revision is its modification time and
/// size.
pub struct Folder {
    pub root: PathBuf,
}

impl Folder {
    /// The stand-in named by `LEDGERLY_SYNC_FOLDER`, if it is set.
    pub fn from_env() -> Option<Self> {
        std::env::var_os("LEDGERLY_SYNC_FOLDER").filter(|v| !v.is_empty()).map(|v| Self { root: PathBuf::from(v) })
    }

    fn file(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/').to_lowercase())
    }

    fn meta(&self, path: &str) -> Result<Option<FileMeta>> {
        let Ok(md) = std::fs::metadata(self.file(path)) else { return Ok(None) };
        let modified: DateTime<Utc> = md.modified()?.into();
        let nanos = modified.timestamp_nanos_opt().unwrap_or_default();
        Ok(Some(FileMeta { path: path.to_lowercase(), rev: format!("{nanos:x}-{:x}", md.len()), size: md.len(), modified }))
    }

    fn walk(&self, dir: &Path, out: &mut Vec<FileMeta>) -> Result<()> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Ok(()) };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                self.walk(&p, out)?;
            } else if p.extension().is_none_or(|e| e != "part") {
                let rel = p.strip_prefix(&self.root)?.to_string_lossy().replace('\\', "/");
                out.extend(self.meta(&format!("/{rel}"))?);
            }
        }
        Ok(())
    }
}

impl Remote for Folder {
    fn metadata(&self, path: &str) -> Result<Option<FileMeta>> {
        self.meta(path)
    }

    fn download(&self, path: &str) -> Result<Option<(Vec<u8>, FileMeta)>> {
        let Some(m) = self.meta(path)? else { return Ok(None) };
        Ok(Some((std::fs::read(self.file(path))?, m)))
    }

    fn upload(&self, path: &str, bytes: &[u8], mode: WriteMode) -> Result<FileMeta> {
        let current = self.meta(path)?.map(|m| m.rev);
        let allowed = match (&mode, &current) {
            (WriteMode::Add, None) | (WriteMode::Overwrite, _) => true,
            (WriteMode::Update(rev), Some(cur)) => rev == cur,
            _ => false,
        };
        if !allowed {
            return Err(anyhow!(crate::dropbox::Conflict));
        }
        let dest = self.file(path);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = dest.with_extension("part");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &dest)?;
        self.meta(path)?.context("the file vanished after writing it")
    }

    fn list(&self, folder: &str) -> Result<Vec<FileMeta>> {
        let mut out = Vec::new();
        self.walk(&self.file(folder), &mut out)?;
        Ok(out)
    }

    fn cursor(&self) -> Result<String> {
        use std::hash::{Hash, Hasher};
        let mut files = self.list("")?;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for f in files {
            (f.path, f.rev).hash(&mut h);
        }
        Ok(format!("{:x}", h.finish()))
    }

    fn wait(&self, cursor: &str, seconds: u64) -> Result<bool> {
        let until = std::time::Instant::now() + Duration::from_secs(seconds);
        while std::time::Instant::now() < until {
            if self.cursor()? != cursor {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Ok(false)
    }

    fn account(&self) -> Result<String> {
        Ok(format!("a local folder, {}", self.root.display()))
    }
}

impl Memory {
    fn aged(&self, m: &FileMeta) -> FileMeta {
        let shift = *self.shift.lock().expect("lock");
        FileMeta { modified: m.modified - shift, ..m.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_stands_in_for_dropbox() {
        let root = std::env::temp_dir().join(format!("ledgerly-folder-{}", std::process::id()));
        let r = Folder { root: root.clone() };
        let c = r.cursor().unwrap();
        let m = r.upload("/Ledgerly.db", b"one", WriteMode::Add).unwrap();
        assert!(is_conflict(&r.upload("/ledgerly.db", b"x", WriteMode::Add).unwrap_err()));
        assert!(r.wait(&c, 2).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        let m2 = r.upload("/ledgerly.db", b"two!", WriteMode::Update(m.rev.clone())).unwrap();
        assert_ne!(m.rev, m2.rev);
        assert!(is_conflict(&r.upload("/ledgerly.db", b"3", WriteMode::Update(m.rev)).unwrap_err()));
        upload_attachment(&r, "ab/abc.pdf", b"pdf").unwrap();
        assert_eq!(remote_attachments(&r).unwrap(), HashSet::from(["ab/abc.pdf".to_string()]));
        assert_eq!(r.download("/ledgerly.db").unwrap().unwrap().0, b"two!");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_first_computer_takes_the_lock_and_the_second_sees_it() {
        let r = Memory::default();
        assert_eq!(check_format(&r).unwrap(), None);
        write_format(&r).unwrap();
        assert_eq!(check_format(&r).unwrap(), Some(FORMAT));
        let seen = read_lock(&r).unwrap();
        assert_eq!(seen.holder("box"), Holder::Free);
        take(&r, "box", &seen).unwrap();
        let seen = read_lock(&r).unwrap();
        assert_eq!(seen.holder("box"), Holder::Me);
        assert!(matches!(seen.holder("surface"), Holder::Other { ref device, stale: false, .. } if device == "box"));
        // Two computers taking at once: the second write is refused.
        let stale_view = LockSeen { rev: None, ..seen.clone() };
        assert!(is_conflict(&take(&r, "surface", &stale_view).unwrap_err()));
    }

    #[test]
    fn a_newer_format_is_refused() {
        let r = Memory::default();
        r.upload(MANIFEST, br#"{"format":2,"encrypted":true}"#, WriteMode::Add).unwrap();
        assert!(check_format(&r).unwrap_err().to_string().contains("newer Ledgerly"));
    }

    #[test]
    fn asking_and_handing_over() {
        let r = Memory::default();
        take(&r, "box", &read_lock(&r).unwrap()).unwrap();
        assert!(matches!(beat(&r, "box").unwrap(), Beat::Kept(_)));
        let quiet = read_lock(&r).unwrap().rev;
        assert!(matches!(peek(&r, "box").unwrap(), Beat::Kept(_)));
        assert_eq!(read_lock(&r).unwrap().rev, quiet, "peek writes nothing");
        ask(&r, "surface").unwrap();
        assert!(matches!(peek(&r, "box").unwrap(), Beat::Wanted { ref by, .. } if by == "surface"));
        assert!(matches!(beat(&r, "box").unwrap(), Beat::Wanted { ref by, .. } if by == "surface"));
        // The box uploads what it has, then lets go.
        upload_db(&r, b"box's data", None).unwrap();
        release(&r, "box").unwrap();
        let seen = read_lock(&r).unwrap();
        assert_eq!(seen.holder("surface"), Holder::Free);
        assert_eq!(seen.lock.as_ref().and_then(|l| l.want.as_deref()), Some("surface"));
        take(&r, "surface", &seen).unwrap();
        assert_eq!(beat(&r, "box").unwrap(), Beat::Lost("surface".into()));
        assert_eq!(download_db(&r).unwrap().unwrap().0, b"box's data");
    }

    #[test]
    fn a_quiet_holder_goes_stale_and_cannot_upload_after_a_takeover() {
        let r = Memory::default();
        take(&r, "box", &read_lock(&r).unwrap()).unwrap();
        let first = upload_db(&r, b"v1", None).unwrap();
        r.pass(STALE + Duration::from_secs(1));
        let seen = read_lock(&r).unwrap();
        assert!(matches!(seen.holder("surface"), Holder::Other { stale: true, .. }));
        take(&r, "surface", &seen).unwrap();
        let second = upload_db(&r, b"v2 from the surface", Some(&first.rev)).unwrap();
        // The box wakes up: its lock is gone, and its upload over the old revision is refused.
        assert_eq!(beat(&r, "box").unwrap(), Beat::Lost("surface".into()));
        assert!(is_conflict(&upload_db(&r, b"late edit on the box", Some(&first.rev)).unwrap_err()));
        assert_eq!(download_db(&r).unwrap().unwrap().1.rev, second.rev);
    }

    #[test]
    fn attachments_are_listed_by_name_and_uploaded_once() {
        let r = Memory::default();
        upload_attachment(&r, "ab/abc.pdf", b"pdf").unwrap();
        upload_attachment(&r, "ab/abc.pdf", b"pdf").unwrap();
        upload_attachment(&r, "cd/cde.png", b"png").unwrap();
        assert_eq!(remote_attachments(&r).unwrap(), HashSet::from(["ab/abc.pdf".to_string(), "cd/cde.png".to_string()]));
        assert_eq!(download_attachment(&r, "cd/cde.png").unwrap().as_deref(), Some(&b"png"[..]));
    }

    #[test]
    fn local_state_round_trips() {
        let dir = std::env::temp_dir().join(format!("ledgerly-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sync.json");
        assert_eq!(Local::load(&path), Local::default());
        let l = Local { enabled: true, db_rev: Some("rev1".into()), account: "A".into(), db_sha: Some("abc".into()) };
        l.save(&path).unwrap();
        assert_eq!(Local::load(&path), l);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
