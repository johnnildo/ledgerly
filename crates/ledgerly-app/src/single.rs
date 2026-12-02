//! One Ledgerly at a time for opening files: a second one started with files hands them to the
//! first and ends. On Unix through a socket in the runtime directory; on Windows through a
//! loopback connection whose port the first one writes to its cache folder.

use slint::ComponentHandle;
use std::io::{Read, Write};
use std::path::PathBuf;

/// Marks the line carrying the launcher's activation token; the other lines are files.
const TOKEN: &str = "activation-token:";

fn as_text(files: &[PathBuf]) -> String {
    let mut lines: Vec<String> = files.iter().map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| f.clone()).to_string_lossy().into_owned()).collect();
    if let Some(token) = crate::raise::launch_token() {
        lines.insert(0, format!("{TOKEN}{token}"));
    }
    lines.join("\n")
}

/// Reads the files one connection sends and opens them in the window.
fn receive(mut stream: impl Read, weak: &slint::Weak<crate::AppWindow>) {
    let mut text = String::new();
    if stream.read_to_string(&mut text).is_err() {
        return;
    }
    // Windows long paths come back from canonicalize as \\?\C:\...; the plain form opens fine.
    let token = text.lines().find_map(|l| l.strip_prefix(TOKEN)).map(str::to_string);
    let files: Vec<slint::SharedString> = text.lines().filter(|l| !l.is_empty() && !l.starts_with(TOKEN)).map(|l| l.trim_start_matches(r"\\?\").into()).collect();
    show(files, token, weak);
}

/// Opens `files` in the window, as a second Ledgerly sending them would (macOS sends files
/// opened from the Finder to the running app itself: see macos_open.rs).
#[cfg(target_os = "macos")]
pub fn deliver(weak: &slint::Weak<crate::AppWindow>, files: &[PathBuf]) {
    show(files.iter().map(|f| f.to_string_lossy().as_ref().into()).collect(), None, weak);
}

/// Queues `files` for import and brings the window to the front.
fn show(files: Vec<slint::SharedString>, token: Option<String>, weak: &slint::Weak<crate::AppWindow>) {
    let _ = weak.upgrade_in_event_loop(move |app| {
        app.global::<crate::ImportUi>().invoke_files_opened(slint::ModelRc::new(slint::VecModel::from(files)));
        crate::raise::raise(&app, token);
    });
}

#[cfg(unix)]
mod channel {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    fn socket() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("ledgerly.sock")
    }

    pub fn forward(files: &[PathBuf]) -> bool {
        let Ok(mut s) = UnixStream::connect(socket()) else { return false };
        s.write_all(as_text(files).as_bytes()).is_ok()
    }

    pub fn listen(app: &crate::AppWindow) {
        let path = socket();
        // A socket left by a Ledgerly that did not exit cleanly: nobody answers on it.
        if UnixStream::connect(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let Ok(listener) = UnixListener::bind(&path) else { return };
        let weak = app.as_weak();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                receive(stream, &weak);
            }
        });
    }
}

#[cfg(not(unix))]
mod channel {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::time::Duration;

    fn port_file() -> Option<PathBuf> {
        ledgerly_core::paths::cache_dir().ok().map(|d| d.join("instance-port"))
    }

    pub fn forward(files: &[PathBuf]) -> bool {
        let Some(port) = port_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|p| p.trim().parse::<u16>().ok()) else { return false };
        let address = (Ipv4Addr::LOCALHOST, port).into();
        let Ok(mut s) = TcpStream::connect_timeout(&address, Duration::from_millis(500)) else { return false };
        s.write_all(as_text(files).as_bytes()).is_ok()
    }

    pub fn listen(app: &crate::AppWindow) {
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else { return };
        let (Ok(address), Some(file)) = (listener.local_addr(), port_file()) else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&file, address.port().to_string()).is_err() {
            return;
        }
        let weak = app.as_weak();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                receive(stream, &weak);
            }
        });
    }
}

/// Sends `files` to a running Ledgerly; false when there is none.
pub fn forward(files: &[PathBuf]) -> bool {
    crate::raise::allow_other_to_come_forward();
    channel::forward(files)
}

/// Listens for files sent by a second Ledgerly.
pub fn listen(app: &crate::AppWindow) {
    channel::listen(app)
}
