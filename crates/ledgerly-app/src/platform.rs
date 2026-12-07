//! What differs between Linux and Windows outside the window itself: opening a file with its
//! default app. No helper program is started for it: on Linux the desktop portal opens the file
//! (over D-Bus), on Windows the shell does (ShellExecuteW).

use std::path::Path;

/// Opens `path` with the desktop's default app for it.
pub fn open_path(path: &Path) -> anyhow::Result<()> {
    open::open(path)
}

/// Opens a web page in the default browser.
pub fn open_url(url: &str) -> anyhow::Result<()> {
    open::open_url(url)
}

#[cfg(target_os = "linux")]
mod open {
    use anyhow::{Context, Result};
    use std::collections::HashMap;
    use std::os::fd::AsFd;
    use std::path::Path;
    use zbus::zvariant::{Fd, Value};

    /// org.freedesktop.portal.OpenURI.OpenFile: the portal picks the app the desktop has for the
    /// file's type and starts it, as a file manager would.
    pub fn open(path: &Path) -> Result<()> {
        let file = std::fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
        let bus = zbus::blocking::Connection::session().context("no D-Bus session")?;
        let portal = zbus::blocking::Proxy::new(&bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.OpenURI")?;
        let options: HashMap<&str, Value> = HashMap::from([("ask", Value::from(false))]);
        let _request: zbus::zvariant::OwnedObjectPath =
            portal.call("OpenFile", &("", Fd::from(file.as_fd()), options)).context("the desktop portal could not open it")?;
        Ok(())
    }

    /// org.freedesktop.portal.OpenURI.OpenURI: the desktop's browser opens the page.
    pub fn open_url(url: &str) -> Result<()> {
        let bus = zbus::blocking::Connection::session().context("no D-Bus session")?;
        let portal = zbus::blocking::Proxy::new(&bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.OpenURI")?;
        let options: HashMap<&str, Value> = HashMap::new();
        let _request: zbus::zvariant::OwnedObjectPath = portal.call("OpenURI", &("", url, options)).context("the desktop portal could not open the browser")?;
        Ok(())
    }
}

#[cfg(windows)]
mod open {
    use anyhow::{Result, bail};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    pub fn open(path: &Path) -> Result<()> {
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let (verb, file) = (wide("open".as_ref()), wide(path.as_os_str()));
        // ShellExecuteW returns a value above 32 on success.
        let code = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) } as isize;
        if code <= 32 {
            bail!("Windows could not open it (error {code})");
        }
        Ok(())
    }

    pub fn open_url(url: &str) -> Result<()> {
        open(Path::new(url))
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod open {
    use std::path::Path;

    pub fn open(path: &Path) -> anyhow::Result<()> {
        std::process::Command::new("open").arg(path).spawn()?;
        Ok(())
    }

    pub fn open_url(url: &str) -> anyhow::Result<()> {
        std::process::Command::new("open").arg(url).spawn()?;
        Ok(())
    }
}

/// A Windows GUI app has no console; `--screenshots` and `--demo-shots` print progress, so they
/// borrow the console of the terminal that started them, if there is one.
pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}
