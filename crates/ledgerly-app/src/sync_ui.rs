//! Dropbox sync in the window (the rules are in `ledgerly_core::sync`):
//!
//! - At start, with sync on, the database opens read-only while Dropbox is checked: a newer
//!   copy comes down first, then this computer takes the lock, or stays read-only when another
//!   one has it (the banner offers "Take over").
//! - While it holds the lock, changes go up a few seconds after the last edit, the lock is
//!   rewritten every minute, and on closing the last changes go up and the lock is let go.
//! - A thread waits on Dropbox for changes in the folder, so a request to hand over is seen in
//!   seconds; the holder then uploads, lets go and turns read-only.
//!
//! Network work runs on threads of its own and reports back on the UI thread (in the headless
//! check it runs inline, against `sync::Memory`).

use crate::controller::{AppState, Shared};
use crate::{AppWindow, SyncUi};
use chrono::Local as Clock;
use ledgerly_core::dropbox::{self, Http, Remote, is_conflict};
use ledgerly_core::sync::{self, Beat, Holder, Local};
use ledgerly_core::{Db, secrets};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long after the last change the database goes up.
const SETTLE: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Mode {
    /// No sync: the database is this computer's alone.
    #[default]
    Off,
    /// Read-only while Dropbox is checked at start.
    Checking,
    /// This computer has the lock.
    Holding,
    /// Read-only: `holder` has it, or Dropbox could not be reached.
    ReadOnly { holder: Option<String>, why: String },
    /// Waiting for the holder to hand over (taken anyway after `handover`).
    Asking { holder: String, since: Instant },
    /// Uploading the last changes before letting go to `to`.
    Handing { to: String },
}

pub struct SyncState {
    pub local: Local,
    pub local_path: PathBuf,
    pub db_path: PathBuf,
    pub attachments_dir: PathBuf,
    pub device: String,
    pub remote: Option<Arc<dyn Remote>>,
    /// May use the keyring (false in the headless check).
    pub keyring: bool,
    /// Jobs run on the UI thread instead of their own (the headless check).
    pub inline: bool,
    pub mode: Mode,
    /// `Db::changes()` that the last upload covered, and the last change seen with its time.
    pub uploaded: u64,
    pub changed: (u64, Instant),
    pub last_beat: Instant,
    /// A job that touches the database or the lock is running.
    pub busy: bool,
    /// The attachment files Dropbox has, once listed.
    pub remote_files: Option<HashSet<String>>,
    pub watching: bool,
    /// After connecting: Dropbox already has a database (its revision), waiting for the choice.
    pub choice: Option<String>,
    pub handover: Duration,
    pub status: String,
    /// When this computer last saved to Dropbox ("21:19"), for the sidebar.
    pub saved_at: String,
    /// The local database has changes made while not syncing (by an older Ledgerly, say).
    pub outside: bool,
}

impl Default for SyncState {
    fn default() -> Self {
        Self {
            local: Local::default(),
            local_path: PathBuf::new(),
            db_path: PathBuf::new(),
            attachments_dir: PathBuf::new(),
            device: String::new(),
            remote: None,
            keyring: false,
            inline: false,
            mode: Mode::Off,
            uploaded: 0,
            changed: (0, Instant::now()),
            last_beat: Instant::now(),
            busy: false,
            remote_files: None,
            watching: false,
            choice: None,
            handover: sync::HANDOVER,
            status: String::new(),
            saved_at: String::new(),
            outside: false,
        }
    }
}

/// What a job needs to know, copied for its thread.
#[derive(Clone)]
struct Ctx {
    device: String,
    db_rev: Option<String>,
    /// The local database, and its fingerprint when it last matched Dropbox's.
    db_path: PathBuf,
    db_sha: Option<String>,
    download_to: PathBuf,
    attachments_dir: PathBuf,
}

/// Dropbox's newer database, downloaded next to the local one.
struct Download {
    path: PathBuf,
    rev: String,
    sha: Option<String>,
}

enum Job {
    /// At start: format, lock, newer database.
    Open,
    /// The holder's minute-by-minute rewrite of the lock.
    Beat,
    /// The folder changed: the holder looks for a request; a read-only computer for news.
    Peek,
    Refresh,
    /// Uploads the snapshot (and attachment files Dropbox lacks). `publish` sets the folder up
    /// first (an empty one, or "replace Dropbox's with this computer's"); `release` lets go after.
    Upload { snapshot: PathBuf, files: Vec<(String, PathBuf)>, known: Option<String>, changes: u64, publish: bool, release: bool },
    Ask,
    Take { force: bool },
    Release,
    /// Right after connecting: who is signed in, and is there a database already?
    Contact,
    /// Attachment files this computer lacks.
    Fetch { names: Vec<String> },
}

enum Outcome {
    /// `changed_here`: the local database no longer matches the last copy synced (it was changed
    /// while not syncing); None when that is not known.
    Opened { empty: bool, took: bool, holder: Option<(String, Duration)>, download: Option<Download>, changed_here: Option<bool> },
    Beat(Beat),
    Peeked(Beat),
    Refreshed { holder: Holder, for_me: bool, download: Option<Download> },
    Uploaded { rev: String, sha: Option<String>, changes: u64, files: HashSet<String>, released: bool },
    /// Another computer has the lock now.
    Lost(String),
    Asked,
    Took { took: bool, holder: Option<(String, Duration)>, download: Option<Download> },
    Released,
    Contact { account: String, remote_db: Option<String>, holder: Holder },
    Fetched(usize),
    Failed(String),
}

thread_local! {
    static SHARED: RefCell<Option<Shared>> = const { RefCell::new(None) };
    static TICK: Timer = Timer::default();
}

fn ctx(st: &AppState) -> Ctx {
    Ctx {
        device: st.sync.device.clone(),
        db_rev: st.sync.local.db_rev.clone(),
        db_path: st.sync.db_path.clone(),
        db_sha: st.sync.local.db_sha.clone(),
        download_to: st.sync.db_path.with_file_name("sync-download.db"),
        attachments_dir: st.sync.attachments_dir.clone(),
    }
}

// ---- Jobs (any thread) ----

fn newer_db(r: &dyn Remote, c: &Ctx) -> anyhow::Result<Option<Download>> {
    let Some(m) = r.metadata(sync::DATABASE)? else { return Ok(None) };
    if c.db_rev.as_deref() == Some(m.rev.as_str()) {
        return Ok(None);
    }
    let Some((bytes, m)) = sync::download_db(r)? else { return Ok(None) };
    std::fs::write(&c.download_to, bytes)?;
    Ok(Some(Download { path: c.download_to.clone(), rev: m.rev, sha: Db::fingerprint_file(&c.download_to).ok() }))
}

fn other(h: &Holder) -> Option<(String, Duration)> {
    match h {
        Holder::Other { device, seen, .. } => Some((device.clone(), *seen)),
        _ => None,
    }
}

fn exec(r: &dyn Remote, c: &Ctx, job: Job) -> anyhow::Result<Outcome> {
    let me = c.device.as_str();
    Ok(match job {
        Job::Open => {
            if sync::check_format(r)?.is_none() {
                return Ok(Outcome::Opened { empty: true, took: false, holder: None, download: None, changed_here: None });
            }
            let seen = sync::read_lock(r)?;
            let holder = seen.holder(me);
            let took = match holder {
                Holder::Free | Holder::Me | Holder::Other { stale: true, .. } => match sync::take(r, me, &seen) {
                    Ok(_) => true,
                    Err(e) if is_conflict(&e) => false,
                    Err(e) => return Err(e),
                },
                Holder::Other { .. } => false,
            };
            let holder = if took { None } else { other(&sync::read_lock(r)?.holder(me)) };
            let changed_here = match &c.db_sha {
                Some(sha) => Some(&Db::fingerprint_file(&c.db_path)? != sha),
                None => None,
            };
            Outcome::Opened { empty: false, took, holder, download: newer_db(r, c)?, changed_here }
        }
        Job::Beat => Outcome::Beat(sync::beat(r, me)?),
        Job::Peek => Outcome::Peeked(sync::peek(r, me)?),
        Job::Refresh => {
            let seen = sync::read_lock(r)?;
            let for_me = seen.lock.as_ref().is_some_and(|l| l.released && l.want.as_deref() == Some(me));
            Outcome::Refreshed { holder: seen.holder(me), for_me, download: newer_db(r, c)? }
        }
        Job::Upload { snapshot, files, known, changes, publish, release } => {
            if publish {
                let seen = sync::read_lock(r)?;
                if let Holder::Other { device, stale: false, .. } = seen.holder(me) {
                    anyhow::bail!("Ledgerly is open on {device}: close it there first.");
                }
                sync::write_format(r)?;
                if seen.holder(me) != Holder::Me {
                    sync::take(r, me, &seen)?;
                }
            }
            let mut have = sync::remote_attachments(r)?;
            for (name, path) in files {
                if !have.contains(&name) && path.is_file() {
                    sync::upload_attachment(r, &name, &std::fs::read(&path)?)?;
                    have.insert(name);
                }
            }
            if let Beat::Lost(by) = sync::peek(r, me)? {
                return Ok(Outcome::Lost(by));
            }
            let bytes = std::fs::read(&snapshot)?;
            let sha = Db::fingerprint_file(&snapshot).ok();
            let _ = std::fs::remove_file(&snapshot);
            let m = match sync::upload_db(r, &bytes, known.as_deref()) {
                Ok(m) => m,
                Err(e) if is_conflict(&e) => return Ok(Outcome::Lost("another computer".into())),
                Err(e) => return Err(e),
            };
            if release {
                sync::release(r, me)?;
            }
            Outcome::Uploaded { rev: m.rev, sha, changes, files: have, released: release }
        }
        Job::Ask => {
            sync::ask(r, me)?;
            Outcome::Asked
        }
        Job::Take { force } => {
            let seen = sync::read_lock(r)?;
            let holder = seen.holder(me);
            let may = force || matches!(holder, Holder::Free | Holder::Me | Holder::Other { stale: true, .. });
            let took = may
                && match sync::take(r, me, &seen) {
                    Ok(_) => true,
                    Err(e) if is_conflict(&e) => false,
                    Err(e) => return Err(e),
                };
            let download = if took { newer_db(r, c)? } else { None };
            Outcome::Took { took, holder: if took { None } else { other(&holder) }, download }
        }
        Job::Release => {
            sync::release(r, me)?;
            Outcome::Released
        }
        Job::Contact => {
            let account = r.account()?;
            sync::check_format(r)?;
            let remote_db = r.metadata(sync::DATABASE)?.map(|m| m.rev);
            Outcome::Contact { account, remote_db, holder: sync::read_lock(r)?.holder(me) }
        }
        Job::Fetch { names } => {
            let mut n = 0;
            for name in names {
                let dest = c.attachments_dir.join(&name);
                if dest.exists() {
                    continue;
                }
                if let Some(bytes) = sync::download_attachment(r, &name)? {
                    if let Some(dir) = dest.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    let tmp = dest.with_extension("part");
                    std::fs::write(&tmp, bytes)?;
                    std::fs::rename(&tmp, &dest)?;
                    n += 1;
                }
            }
            Outcome::Fetched(n)
        }
    })
}

/// Runs `job` against Dropbox, on a thread of its own, and handles the outcome on the UI thread.
fn run(app: &AppWindow, state: &Shared, job: Job) {
    let (remote, c, inline) = {
        let st = state.borrow();
        let Some(r) = st.sync.remote.clone() else { return };
        (r, ctx(&st), st.sync.inline)
    };
    if inline {
        let out = exec(&*remote, &c, job).unwrap_or_else(|e| Outcome::Failed(format!("{e:#}")));
        handle(app, state, out);
        return;
    }
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let out = exec(&*remote, &c, job).unwrap_or_else(|e| Outcome::Failed(format!("{e:#}")));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            if let Some(state) = SHARED.with(|s| s.borrow().clone()) {
                handle(&app, &state, out);
            }
        });
    });
}

// ---- The UI side ----

fn ago(d: Duration) -> String {
    match d.as_secs() {
        0..=59 => format!("{} s ago", d.as_secs().max(1)),
        60..=3599 => format!("{} min ago", d.as_secs() / 60),
        s => format!("{} h ago", s / 3600),
    }
}

/// Shows the mode in the banner and on the Settings card.
fn push(app: &AppWindow, st: &AppState) {
    let ui = app.global::<SyncUi>();
    let s = &st.sync;
    let (banner, warning, action, why) = match &s.mode {
        Mode::Off | Mode::Holding => (String::new(), false, String::new(), String::new()),
        Mode::Checking => ("Checking Dropbox for a newer copy…".to_string(), false, String::new(), "Ledgerly is still checking Dropbox.".to_string()),
        Mode::ReadOnly { holder: Some(h), why } => (why.clone(), true, "Take over".into(), format!("Ledgerly is open on {h}: take over to make changes here.")),
        Mode::ReadOnly { holder: None, why } => (why.clone(), true, "Try again".into(), "Ledgerly could not reach Dropbox, so this copy is read-only.".into()),
        Mode::Asking { holder, .. } => (format!("Asking {holder} to save and hand over (up to a minute)…"), false, String::new(), "Wait for the hand-over to finish.".into()),
        Mode::Handing { to } => (format!("Saving to Dropbox and handing over to {to}…"), false, String::new(), format!("Ledgerly is handing over to {to}.")),
    };
    ui.set_banner(banner.into());
    ui.set_banner_warning(warning);
    ui.set_action(action.into());
    ui.set_readonly_why(why.into());
    ui.set_connected(s.local.enabled);
    ui.set_account(s.local.account.clone().into());
    ui.set_device(s.device.clone().into());
    ui.set_has_key(!dropbox::APP_KEY.is_empty() || s.inline || sync::Folder::from_env().is_some());
    ui.set_choice_open(s.choice.is_some());
    let status = match &s.mode {
        _ if !s.status.is_empty() => s.status.clone(),
        Mode::Off => "Not connected. Connect to keep this database in your Dropbox, so other computers can open it too.".into(),
        Mode::Holding => "Connected: changes go to Dropbox a few seconds after you make them.".into(),
        _ => ui.get_banner().to_string(),
    };
    ui.set_status(status.into());
    let failed = s.status.starts_with("Dropbox: ") || s.status.starts_with("Could not");
    let (side, tone) = match &s.mode {
        Mode::Off if s.busy => ("Saving to Dropbox…".into(), 1),
        Mode::Off => (String::new(), 0),
        Mode::Checking => ("Dropbox · checking…".into(), 1),
        Mode::Holding if s.busy => ("Saving to Dropbox…".into(), 1),
        Mode::Holding if failed => ("Dropbox · retrying".into(), 2),
        Mode::Holding if s.saved_at.is_empty() => ("Dropbox · up to date".into(), 0),
        Mode::Holding => (format!("Dropbox · saved {}", s.saved_at), 0),
        Mode::ReadOnly { holder: Some(h), .. } => (format!("Read-only · {h} has it"), 2),
        Mode::ReadOnly { holder: None, .. } => ("Dropbox · offline".into(), 2),
        Mode::Asking { holder, .. } => (format!("Waiting for {holder}…"), 1),
        Mode::Handing { .. } => ("Saving to Dropbox…".into(), 1),
    };
    ui.set_side(side.into());
    ui.set_side_tone(tone);
}

fn backups_dir(st: &AppState) -> PathBuf {
    st.sync.db_path.with_file_name("backups")
}

/// Copies the database file to the backups folder as `<stem>-<time>.db`, keeping the last few.
fn backup(st: &AppState, stem: &str) -> Option<PathBuf> {
    let dir = backups_dir(st);
    std::fs::create_dir_all(&dir).ok()?;
    let dest = dir.join(format!("{stem}-{}.db", Clock::now().format("%Y-%m-%d-%H%M%S")));
    st.db.snapshot(&dest).ok()?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&dir).ok()?.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(stem))).collect();
    old.sort();
    while old.len() > 5 {
        let _ = std::fs::remove_file(old.remove(0));
    }
    Some(dest)
}

/// Opens the database again, read-write or read-only, and refreshes every page.
fn reopen(st: &mut AppState, writable: bool) -> anyhow::Result<()> {
    let path = st.sync.db_path.clone();
    st.db = Db::open_in_memory()?;
    st.db = if writable || !path.exists() { Db::open(&path)? } else { Db::open_read_only(&path)? };
    st.sync.uploaded = st.db.changes();
    st.sync.changed = (st.sync.uploaded, Instant::now());
    Ok(())
}

/// Puts a downloaded database in place of the local one (backed up first).
/// Puts Dropbox's copy in place of the local database, after a backup (named `not-synced` when
/// the local one had changes of its own). Returns that backup.
fn replace(st: &mut AppState, d: &Download) -> anyhow::Result<Option<PathBuf>> {
    let kept = backup(st, if st.sync.outside { "not-synced" } else { "before-download" });
    let path = st.sync.db_path.clone();
    st.db = Db::open_in_memory()?;
    for ext in ["db-wal", "db-shm"] {
        let _ = std::fs::remove_file(path.with_extension(ext));
    }
    std::fs::rename(&d.path, &path)?;
    st.sync.local.db_rev = Some(d.rev.clone());
    st.sync.local.db_sha = d.sha.clone();
    let _ = st.sync.local.save(&st.sync.local_path);
    Ok(kept)
}

/// After the database was swapped or reopened: every page shows what it holds now.
fn refresh_pages(app: &AppWindow, state: &Shared) {
    crate::controller::reload_pages(app, &mut state.borrow_mut());
    app.invoke_page_shown(app.get_page());
}

fn missing_files(st: &AppState) -> Vec<String> {
    st.db.all_attachments().unwrap_or_default().into_iter().map(|a| a.file).filter(|f| !st.sync.attachments_dir.join(f).exists()).collect()
}

/// Dropbox's newer copy replaces the local database. Changes made here while not syncing cannot
/// go up any more (Dropbox moved on): they are set aside, and the user is told where.
fn put_in_place(app: &AppWindow, st: &mut AppState, download: Option<Download>) {
    let Some(d) = download else { return };
    match replace(st, &d) {
        Ok(kept) if st.sync.outside => {
            st.sync.outside = false;
            let place = kept.map(|p| format!(" They are kept in {}.", p.display())).unwrap_or_default();
            crate::notice::show(app, format!("Dropbox had a newer copy, so it replaced changes made on this computer while it was not syncing.{place}").into());
        }
        Ok(_) => {}
        Err(e) => crate::notice::show(app, format!("Could not put Dropbox's copy in place: {e:#}").into()),
    }
}

fn holding(app: &AppWindow, state: &Shared, download: Option<Download>) {
    let fetch = {
        let mut st = state.borrow_mut();
        let st = &mut *st;
        put_in_place(app, st, download);
        if let Err(e) = reopen(st, true) {
            crate::notice::show(app, format!("Could not open the database: {e:#}").into());
        }
        st.sync.mode = Mode::Holding;
        st.sync.status.clear();
        st.sync.last_beat = Instant::now();
        // Changes made while not syncing (and Dropbox has nothing newer): send them now.
        if std::mem::take(&mut st.sync.outside) {
            st.sync.uploaded = u64::MAX;
        }
        push(app, st);
        missing_files(st)
    };
    refresh_pages(app, state);
    if state.borrow().sync.uploaded == u64::MAX {
        upload(app, state, false);
    }
    if !fetch.is_empty() {
        run(app, state, Job::Fetch { names: fetch });
    }
}

fn read_only(app: &AppWindow, state: &Shared, holder: Option<String>, why: String, download: Option<Download>) {
    let fetch = {
        let mut st = state.borrow_mut();
        let st = &mut *st;
        put_in_place(app, st, download);
        if let Err(e) = reopen(st, false) {
            crate::notice::show(app, format!("Could not open the database: {e:#}").into());
        }
        st.sync.mode = Mode::ReadOnly { holder, why };
        push(app, st);
        missing_files(st)
    };
    refresh_pages(app, state);
    // Looking needs the files too: they are only ever added, so this is safe while read-only.
    if !fetch.is_empty() {
        run(app, state, Job::Fetch { names: fetch });
    }
}

fn handle(app: &AppWindow, state: &Shared, out: Outcome) {
    state.borrow_mut().sync.busy = false;
    match out {
        Outcome::Opened { empty: true, .. } => publish(app, state, None),
        Outcome::Opened { took: true, download, changed_here, .. } => {
            // Not known (sync.json from before 0.3.8): sending the database again is harmless.
            state.borrow_mut().sync.outside = changed_here.unwrap_or(true);
            holding(app, state, download);
            watch(app, state);
        }
        Outcome::Opened { holder, download, changed_here, .. } => {
            let outside = changed_here == Some(true);
            state.borrow_mut().sync.outside = outside;
            if outside && download.is_none() {
                crate::notice::show(app, "This computer has changes that are not in Dropbox yet. Take over to send them.".into());
            }
            let (name, seen) = holder.unwrap_or_else(|| ("another computer".into(), Duration::ZERO));
            read_only(app, state, Some(name.clone()), format!("Read-only: Ledgerly is open on {name} (seen {}).", ago(seen)), download);
            watch(app, state);
        }
        Outcome::Beat(Beat::Kept(_)) | Outcome::Peeked(Beat::Kept(_)) => {}
        Outcome::Beat(Beat::Wanted { by, .. }) | Outcome::Peeked(Beat::Wanted { by, .. }) => hand_over(app, state, by),
        Outcome::Beat(Beat::Lost(by)) | Outcome::Peeked(Beat::Lost(by)) | Outcome::Lost(by) => lost(app, state, by),
        Outcome::Refreshed { holder, for_me, download } => {
            let asking = matches!(state.borrow().sync.mode, Mode::Asking { .. });
            if for_me && asking {
                run(app, state, Job::Take { force: false });
            } else if matches!(holder, Holder::Free) && !asking {
                let name = match &state.borrow().sync.mode {
                    Mode::ReadOnly { holder: Some(h), .. } => h.clone(),
                    _ => "the other computer".into(),
                };
                read_only(app, state, Some(name.clone()), format!("Read-only: Ledgerly was closed on {name}. Take over to make changes here."), download);
            } else if download.is_some() && !asking {
                let (h, why) = match &state.borrow().sync.mode {
                    Mode::ReadOnly { holder, why } => (holder.clone(), why.clone()),
                    _ => (None, String::new()),
                };
                read_only(app, state, h, why, download);
                crate::notice::show(app, "Newer data came from Dropbox.".into());
            }
        }
        Outcome::Uploaded { rev, sha, changes, files, released } => {
            let to = {
                let mut st = state.borrow_mut();
                st.sync.uploaded = changes;
                st.sync.local.db_rev = Some(rev);
                st.sync.local.db_sha = sha;
                st.sync.remote_files = Some(files);
                let path = st.sync.local_path.clone();
                st.sync.local.enabled = true;
                let _ = st.sync.local.save(&path);
                st.sync.saved_at = Clock::now().format("%H:%M").to_string();
                st.sync.status = format!("Connected: saved to Dropbox at {}.", st.sync.saved_at);
                match &st.sync.mode {
                    Mode::Handing { to } => Some(to.clone()),
                    _ => None,
                }
            };
            if released {
                let to = to.unwrap_or_else(|| "the other computer".into());
                state.borrow_mut().sync.status.clear();
                read_only(app, state, Some(to.clone()), format!("Read-only: handed over to {to}. Take over to make changes here again."), None);
            } else {
                let mut st = state.borrow_mut();
                if st.sync.mode != Mode::Holding {
                    st.sync.mode = Mode::Holding;
                    drop(st);
                    holding(app, state, None);
                    watch(app, state);
                } else {
                    push(app, &st);
                }
            }
        }
        Outcome::Asked => {
            let mut st = state.borrow_mut();
            let holder = match &st.sync.mode {
                Mode::ReadOnly { holder: Some(h), .. } => h.clone(),
                _ => "the other computer".into(),
            };
            st.sync.mode = Mode::Asking { holder, since: Instant::now() };
            push(app, &st);
        }
        Outcome::Took { took: true, download, .. } => {
            holding(app, state, download);
            crate::notice::show(app, "This computer has the database now.".into());
        }
        Outcome::Took { holder, .. } => {
            if !matches!(state.borrow().sync.mode, Mode::Asking { .. }) {
                let name = holder.map(|(n, _)| n).unwrap_or_else(|| "another computer".into());
                run(app, state, Job::Ask);
                let mut st = state.borrow_mut();
                st.sync.mode = Mode::Asking { holder: name, since: Instant::now() };
                push(app, &st);
            }
        }
        Outcome::Released => {}
        Outcome::Contact { account, remote_db, holder } => {
            {
                let mut st = state.borrow_mut();
                st.sync.local.account = account;
                let path = st.sync.local_path.clone();
                let _ = st.sync.local.save(&path);
            }
            match remote_db {
                None => publish(app, state, None),
                Some(rev) => {
                    let mut st = state.borrow_mut();
                    st.sync.choice = Some(rev);
                    st.sync.status = match holder {
                        Holder::Other { device, .. } => format!("Dropbox already has a Ledgerly database, last opened on {device}. Which copy should this computer use?"),
                        _ => "Dropbox already has a Ledgerly database. Which copy should this computer use?".into(),
                    };
                    push(app, &st);
                }
            }
        }
        Outcome::Fetched(n) => {
            if n > 0 {
                crate::controller::after_import(app, &mut state.borrow_mut());
            }
        }
        Outcome::Failed(e) => {
            crate::applog::error(&format!("Dropbox: {e}"));
            let mode = state.borrow().sync.mode.clone();
            match mode {
                Mode::Checking => read_only(app, state, None, format!("Read-only: Dropbox could not be reached ({e})."), None),
                Mode::Handing { .. } | Mode::Asking { .. } => {
                    // Try again on the next tick.
                    state.borrow_mut().sync.status = format!("Dropbox: {e}");
                }
                _ => {
                    let mut st = state.borrow_mut();
                    st.sync.status = format!("Dropbox: {e}");
                    push(app, &st);
                }
            }
        }
    }
}

/// The holder was asked for the database: upload what is new, let go, turn read-only.
fn hand_over(app: &AppWindow, state: &Shared, to: String) {
    {
        let mut st = state.borrow_mut();
        if st.sync.mode != Mode::Holding {
            return;
        }
        st.sync.mode = Mode::Handing { to };
        push(app, &st);
    }
    upload(app, state, true);
}

/// Another computer has the lock: keep what could not go up, then show Dropbox's copy.
fn lost(app: &AppWindow, state: &Shared, by: String) {
    let kept = {
        let st = state.borrow();
        if !matches!(st.sync.mode, Mode::Holding | Mode::Handing { .. }) {
            return;
        }
        (st.db.changes() != st.sync.uploaded).then(|| backup(&st, "not-synced")).flatten()
    };
    let why = match kept {
        Some(p) => format!("Read-only: Ledgerly is open on {by} now. Changes made here since the last save are kept in {}.", p.display()),
        None => format!("Read-only: Ledgerly is open on {by} now."),
    };
    read_only(app, state, Some(by), why, None);
    run(app, state, Job::Refresh);
}

/// Sets Dropbox up with this computer's database (an empty folder, or "use this computer's").
fn publish(app: &AppWindow, state: &Shared, known: Option<String>) {
    let job = {
        let mut st = state.borrow_mut();
        let snapshot = st.sync.db_path.with_file_name("sync-upload.db");
        // A read-only connection can make the snapshot too.
        if let Err(e) = st.db.snapshot(&snapshot) {
            crate::notice::show(app, format!("Could not copy the database: {e:#}").into());
            return;
        }
        st.sync.busy = true;
        push(app, &st);
        let files = st.db.all_attachments().unwrap_or_default().into_iter().map(|a| (a.file.clone(), st.sync.attachments_dir.join(&a.file))).collect();
        Job::Upload { snapshot, files, known, changes: st.db.changes(), publish: true, release: false }
    };
    run(app, state, job);
}

/// Uploads the database if it changed since the last upload (always when `release`).
fn upload(app: &AppWindow, state: &Shared, release: bool) {
    let job = {
        let mut st = state.borrow_mut();
        let changes = st.db.changes();
        if changes == st.sync.uploaded && !release {
            return;
        }
        if changes == st.sync.uploaded {
            st.sync.busy = true;
            drop(st);
            run(app, state, Job::Release);
            let to = match &state.borrow().sync.mode {
                Mode::Handing { to } => to.clone(),
                _ => "the other computer".into(),
            };
            read_only(app, state, Some(to.clone()), format!("Read-only: handed over to {to}. Take over to make changes here again."), None);
            return;
        }
        let snapshot = st.sync.db_path.with_file_name("sync-upload.db");
        if let Err(e) = st.db.snapshot(&snapshot) {
            st.sync.status = format!("Could not copy the database for Dropbox: {e:#}");
            return;
        }
        st.sync.busy = true;
        push(app, &st);
        let have = st.sync.remote_files.clone().unwrap_or_default();
        let files = st
            .db
            .all_attachments()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| !have.contains(&a.file))
            .map(|a| (a.file.clone(), st.sync.attachments_dir.join(&a.file)))
            .collect();
        Job::Upload { snapshot, files, known: st.sync.local.db_rev.clone(), changes, publish: false, release }
    };
    run(app, state, job);
}

/// Every few seconds: upload settled changes, rewrite the lock, give up waiting for a hand-over.
pub fn tick(app: &AppWindow, state: &Shared, force: bool) {
    let mode = {
        let mut st = state.borrow_mut();
        let c = st.db.changes();
        if c != st.sync.changed.0 {
            st.sync.changed = (c, Instant::now());
        }
        st.sync.mode.clone()
    };
    if state.borrow().sync.busy {
        return;
    }
    match mode {
        Mode::Holding => {
            let (settled, beat_due) = {
                let st = state.borrow();
                (st.sync.changed.0 != st.sync.uploaded && (force || st.sync.changed.1.elapsed() >= SETTLE), st.sync.last_beat.elapsed() >= sync::HEARTBEAT)
            };
            if settled {
                upload(app, state, false);
            } else if beat_due {
                state.borrow_mut().sync.last_beat = Instant::now();
                run(app, state, Job::Beat);
            }
        }
        Mode::Asking { since, .. } => {
            if since.elapsed() >= state.borrow().sync.handover {
                run(app, state, Job::Take { force: true });
            } else {
                run(app, state, Job::Refresh);
            }
        }
        Mode::ReadOnly { holder: Some(_), .. } if force => run(app, state, Job::Refresh),
        _ => {}
    }
}

/// The folder changed (seen by the watcher): look at the lock.
pub fn changed(app: &AppWindow, state: &Shared) {
    let mode = state.borrow().sync.mode.clone();
    match mode {
        Mode::Holding => run(app, state, Job::Peek),
        Mode::ReadOnly { holder: Some(_), .. } | Mode::Asking { .. } => run(app, state, Job::Refresh),
        _ => {}
    }
}

/// Waits on Dropbox for changes in the folder, for as long as the app runs.
fn watch(app: &AppWindow, state: &Shared) {
    let remote = {
        let mut st = state.borrow_mut();
        if st.sync.watching || st.sync.inline {
            return;
        }
        let Some(r) = st.sync.remote.clone() else { return };
        st.sync.watching = true;
        r
    };
    let weak = app.as_weak();
    std::thread::spawn(move || {
        loop {
            let Ok(mut cursor) = remote.cursor() else {
                std::thread::sleep(Duration::from_secs(30));
                continue;
            };
            loop {
                match remote.wait(&cursor, 120) {
                    Ok(false) => {}
                    Ok(true) => {
                        let w = weak.clone();
                        let alive = slint::invoke_from_event_loop(move || {
                            if let (Some(app), Some(state)) = (w.upgrade(), SHARED.with(|s| s.borrow().clone())) {
                                changed(&app, &state);
                            }
                        });
                        if alive.is_err() {
                            return;
                        }
                        match remote.cursor() {
                            Ok(c) => cursor = c,
                            Err(_) => break,
                        }
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_secs(30));
                        break;
                    }
                }
            }
        }
    });
}

/// The banner's button: "Take over" or "Try again".
fn act(app: &AppWindow, state: &Shared) {
    let mode = state.borrow().sync.mode.clone();
    match mode {
        Mode::ReadOnly { holder: Some(_), .. } => run(app, state, Job::Take { force: false }),
        Mode::ReadOnly { holder: None, .. } => {
            {
                let mut st = state.borrow_mut();
                st.sync.mode = Mode::Checking;
                push(app, &st);
            }
            run(app, state, Job::Open);
        }
        _ => {}
    }
}

/// On closing: the last changes go up and the lock is let go (this waits for Dropbox).
pub fn closing(state: &Shared) {
    let (remote, c, job) = {
        let mut st = state.borrow_mut();
        if st.sync.mode != Mode::Holding {
            return;
        }
        let Some(r) = st.sync.remote.clone() else { return };
        let changes = st.db.changes();
        let job = if changes != st.sync.uploaded {
            let snapshot = st.sync.db_path.with_file_name("sync-upload.db");
            if st.db.snapshot(&snapshot).is_err() {
                return;
            }
            let have = st.sync.remote_files.clone().unwrap_or_default();
            let files = st.db.all_attachments().unwrap_or_default().into_iter().filter(|a| !have.contains(&a.file)).map(|a| (a.file.clone(), st.sync.attachments_dir.join(&a.file))).collect();
            Job::Upload { snapshot, files, known: st.sync.local.db_rev.clone(), changes, publish: false, release: true }
        } else {
            Job::Release
        };
        st.sync.mode = Mode::Off;
        (r, ctx(&st), job)
    };
    match exec(&*remote, &c, job) {
        Ok(Outcome::Uploaded { rev, sha, .. }) => {
            let mut st = state.borrow_mut();
            st.sync.local.db_rev = Some(rev);
            st.sync.local.db_sha = sha;
            let path = st.sync.local_path.clone();
            let _ = st.sync.local.save(&path);
        }
        Ok(_) => {}
        Err(e) => crate::applog::error(&format!("Dropbox, on closing: {e:#}")),
    }
}

// ---- Connecting ----

fn remote_from_keyring() -> anyhow::Result<Arc<dyn Remote>> {
    let token = secrets::read(&secrets::DROPBOX)?.ok_or_else(|| anyhow::anyhow!("no Dropbox sign-in saved"))?;
    Ok(Arc::new(Http::new(dropbox::APP_KEY, &token)))
}

fn connect(app: &AppWindow, state: &Shared) {
    if let Some(folder) = sync::Folder::from_env() {
        state.borrow_mut().sync.remote = Some(Arc::new(folder));
        return connected(app, state);
    }
    if dropbox::APP_KEY.is_empty() {
        return crate::notice::show(app, "This build of Ledgerly has no Dropbox app key, so it cannot connect.".into());
    }
    let pkce = match dropbox::Pkce::new(dropbox::APP_KEY) {
        Ok(p) => p,
        Err(e) => return crate::notice::show(app, format!("{e:#}").into()),
    };
    let listener = match dropbox::listen() {
        Ok(l) => l,
        Err(e) => return crate::notice::show(app, format!("Cannot connect: {e:#}").into()),
    };
    if let Err(e) = crate::platform::open_url(&pkce.url) {
        return crate::notice::show(app, format!("Could not open the browser: {e:#}").into());
    }
    {
        let mut st = state.borrow_mut();
        st.sync.status = "Waiting for you to allow Ledgerly in the browser…".into();
        push(app, &st);
    }
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let result = dropbox::wait_for_code(&listener, &pkce.state, Duration::from_secs(300)).and_then(|code| dropbox::finish_sign_in(dropbox::APP_KEY, &code, &pkce.verifier));
        let _ = slint::invoke_from_event_loop(move || {
            let (Some(app), Some(state)) = (weak.upgrade(), SHARED.with(|s| s.borrow().clone())) else { return };
            match result.and_then(|token| secrets::store("Ledgerly Dropbox sign-in", &secrets::DROPBOX, &token).map(|_| token)) {
                Ok(token) => {
                    state.borrow_mut().sync.remote = Some(Arc::new(Http::new(dropbox::APP_KEY, &token)));
                    connected(&app, &state);
                }
                Err(e) => {
                    let mut st = state.borrow_mut();
                    st.sync.status = format!("Not connected: {e:#}");
                    push(&app, &st);
                }
            }
        });
    });
}

/// Signed in (or, in the headless check, given a stand-in): look at what Dropbox has.
pub fn connected(app: &AppWindow, state: &Shared) {
    {
        let mut st = state.borrow_mut();
        st.sync.status = "Connected: looking at what Dropbox has…".into();
        push(app, &st);
    }
    run(app, state, Job::Contact);
}

/// The choice after connecting, when Dropbox has a database already.
fn choose(app: &AppWindow, state: &Shared, dropbox_copy: bool) {
    let Some(rev) = state.borrow_mut().sync.choice.take() else { return };
    {
        let mut st = state.borrow_mut();
        st.sync.status.clear();
        st.sync.local.enabled = true;
        // Unknown, so that Dropbox's copy comes down.
        st.sync.local.db_rev = None;
        st.sync.local.db_sha = None;
        let path = st.sync.local_path.clone();
        let _ = st.sync.local.save(&path);
        backup(&st, "before-connecting");
        push(app, &st);
    }
    if dropbox_copy {
        run(app, state, Job::Take { force: false });
    } else {
        publish(app, state, Some(rev));
    }
}

fn disconnect(app: &AppWindow, state: &Shared) {
    closing(state);
    {
        let mut st = state.borrow_mut();
        st.sync.local.enabled = false;
        st.sync.local.db_rev = None;
        st.sync.local.db_sha = None;
        let path = st.sync.local_path.clone();
        let _ = st.sync.local.save(&path);
        st.sync.remote = None;
        st.sync.choice = None;
        st.sync.status.clear();
        let _ = reopen(&mut st, true);
        st.sync.mode = Mode::Off;
        push(app, &st);
    }
    refresh_pages(app, state);
    crate::notice::show(app, "Dropbox is disconnected: this computer's database is its own again.".into());
}

/// Wires the banner and the Settings card, and starts the sync if it is on.
pub fn start(app: &AppWindow, state: &Shared, remote: Option<Arc<dyn Remote>>) {
    SHARED.with(|s| *s.borrow_mut() = Some(state.clone()));
    let ui = app.global::<SyncUi>();
    let (w, s) = (app.as_weak(), state.clone());
    ui.on_act(move || {
        if let Some(app) = w.upgrade() {
            act(&app, &s);
        }
    });
    let (w, s) = (app.as_weak(), state.clone());
    ui.on_connect(move || {
        if let Some(app) = w.upgrade() {
            connect(&app, &s);
        }
    });
    let (w, s) = (app.as_weak(), state.clone());
    ui.on_disconnect(move || {
        if let Some(app) = w.upgrade() {
            disconnect(&app, &s);
        }
    });
    let (w, s) = (app.as_weak(), state.clone());
    ui.on_choose(move |dropbox_copy| {
        if let Some(app) = w.upgrade() {
            choose(&app, &s, dropbox_copy);
        }
    });
    {
        let mut st = state.borrow_mut();
        if st.sync.device.is_empty() {
            st.sync.device = sync::device_name();
        }
        if st.sync.local_path.as_os_str().is_empty() {
            st.sync.local_path = Local::path().unwrap_or_default();
        }
        st.sync.local = Local::load(&st.sync.local_path);
        let enabled = st.sync.local.enabled;
        st.sync.remote = remote
            .or_else(|| sync::Folder::from_env().filter(|_| enabled).map(|f| Arc::new(f) as Arc<dyn Remote>))
            .or_else(|| if enabled && st.sync.keyring { remote_from_keyring().ok() } else { None });
        push(app, &st);
    }
    if !state.borrow().sync.inline {
        let (w, s) = (app.as_weak(), state.clone());
        TICK.with(|t| {
            t.start(TimerMode::Repeated, Duration::from_secs(4), move || {
                if let Some(app) = w.upgrade() {
                    tick(&app, &s, false);
                }
            })
        });
    }
    let enabled = state.borrow().sync.local.enabled;
    if !enabled {
        return;
    }
    let has_remote = state.borrow().sync.remote.is_some();
    {
        let mut st = state.borrow_mut();
        let _ = reopen(&mut st, false);
        st.sync.mode = if has_remote { Mode::Checking } else { Mode::ReadOnly { holder: None, why: "Read-only: the Dropbox sign-in could not be read from the keyring.".into() } };
        push(app, &st);
    }
    refresh_pages(app, state);
    if has_remote {
        run(app, state, Job::Open);
    }
}

/// For the read-only refusal message: what the banner says.
pub fn readonly_text(app: &AppWindow) -> SharedString {
    let why = app.global::<SyncUi>().get_readonly_why();
    if why.is_empty() { "This copy is read-only.".into() } else { why }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ledgerly_core::NewTx;
    use ledgerly_core::sync::Memory;

    fn tx(id: &str) -> NewTx {
        NewTx {
            id: id.into(),
            source: "s".into(),
            account: "Chequing".into(),
            date: "2026-01-05".into(),
            payee: "P".into(),
            category: "Food".into(),
            memo: String::new(),
            amount_cents: -100,
            external_id: String::new(),
        }
    }

    /// A computer with its own database in `dir`, as `exec` sees it.
    fn computer(dir: &std::path::Path, device: &str) -> Ctx {
        std::fs::create_dir_all(dir).unwrap();
        Ctx { device: device.into(), db_rev: None, db_path: dir.join("ledgerly.db"), db_sha: None, download_to: dir.join("sync-download.db"), attachments_dir: dir.join("attachments") }
    }

    /// Sends `c`'s database up (as `publish` or `upload` would) and records what was sent.
    fn send(r: &Memory, c: &mut Ctx, publish: bool) {
        let snapshot = c.db_path.with_file_name("sync-upload.db");
        Db::open(&c.db_path).unwrap().snapshot(&snapshot).unwrap();
        let job = Job::Upload { snapshot: snapshot.clone(), files: vec![], known: c.db_rev.clone(), changes: 1, publish, release: false };
        let Outcome::Uploaded { rev, sha, .. } = exec(r, c, job).unwrap() else { panic!("not uploaded") };
        assert!(!snapshot.exists(), "the upload copy is cleaned up");
        c.db_rev = Some(rev);
        c.db_sha = sha;
    }

    fn open(r: &Memory, c: &Ctx) -> (bool, Option<Download>, Option<bool>) {
        let Outcome::Opened { took, download, changed_here, .. } = exec(r, c, Job::Open).unwrap() else { panic!("not opened") };
        (took, download, changed_here)
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ledgerly-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn changes_made_while_not_syncing_are_noticed_at_start() {
        let dir = scratch("outside");
        let r = Memory::default();
        let mut c = computer(&dir, "box");
        Db::open(&c.db_path).unwrap().replace_source("s", &[tx("1")]).unwrap();
        send(&r, &mut c, true);
        assert!(c.db_sha.is_some(), "the upload records the fingerprint");

        // Untouched since: nothing to send, nothing to fetch.
        assert_eq!(open(&r, &c).2, Some(false));

        // An older Ledgerly imports something while Dropbox is not watching.
        Db::open(&c.db_path).unwrap().replace_source("s", &[tx("1"), tx("2")]).unwrap();
        let (took, download, changed_here) = open(&r, &c);
        assert!(took && download.is_none());
        assert_eq!(changed_here, Some(true), "the import must be noticed");

        // Sent, it matches again.
        send(&r, &mut c, false);
        assert_eq!(open(&r, &c).2, Some(false));

        // A sync.json from before fingerprints: not known either way.
        c.db_sha = None;
        assert_eq!(open(&r, &c).2, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_carries_its_fingerprint() {
        let dir = scratch("download");
        let r = Memory::default();
        let mut boxed = computer(&dir.join("box"), "box");
        Db::open(&boxed.db_path).unwrap().replace_source("s", &[tx("1")]).unwrap();
        send(&r, &mut boxed, true);
        exec(&r, &boxed, Job::Release).unwrap();

        // A second computer with an empty database takes Dropbox's copy.
        let surface = computer(&dir.join("surface"), "surface");
        Db::open(&surface.db_path).unwrap();
        let (took, download, _) = open(&r, &surface);
        let d = download.expect("Dropbox's copy should come down");
        assert!(took);
        assert_eq!(Some(d.rev), boxed.db_rev);
        assert_eq!(d.sha, boxed.db_sha, "what came down is what went up");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reading_the_database_is_not_a_change() {
        let dir = scratch("reading");
        let r = Memory::default();
        let mut c = computer(&dir, "box");
        Db::open(&c.db_path).unwrap().replace_source("s", &[tx("1")]).unwrap();
        send(&r, &mut c, true);
        {
            // What the app does at start: open read-only, read every page's data, reopen writable.
            let db = Db::open_read_only(&c.db_path).unwrap();
            db.budget_data().unwrap();
            db.all_attachments().unwrap();
            drop(db);
            Db::open(&c.db_path).unwrap().budget_data().unwrap();
        }
        assert_eq!(open(&r, &c).2, Some(false));
        let _ = std::fs::remove_dir_all(dir);
    }
}
