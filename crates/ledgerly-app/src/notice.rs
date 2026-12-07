//! The message after an action, shown as a toast at the bottom of the window for a few seconds.

use crate::AppWindow;
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use std::time::Duration;

thread_local! {
    static HIDE: Timer = Timer::default();
}

pub fn show(app: &AppWindow, text: SharedString) {
    // SQLite refused a change because the database is open read-only (Dropbox): say why.
    let text = if text.contains("readonly database") { format!("Not saved. {}", crate::sync_ui::readonly_text(app)).into() } else { text };
    crate::applog::info(&text);
    // Long messages (errors, mostly) need longer to read.
    let secs = (5 + text.chars().count() / 25).min(15) as u64;
    app.set_notice(text);
    let weak = app.as_weak();
    HIDE.with(|t| {
        t.start(TimerMode::SingleShot, Duration::from_secs(secs), move || {
            if let Some(app) = weak.upgrade() {
                app.set_notice(SharedString::new());
            }
        })
    });
}
