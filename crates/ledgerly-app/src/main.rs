// A window app on Windows: no console behind it.
#![cfg_attr(windows, windows_subsystem = "windows")]

slint::include_modules!();

mod accounts;
mod applog;
mod attachments;
mod bills;
mod budget;
mod cashflow;
mod clipboard;
mod preview;
mod categories;
mod controller;
mod demo;
mod dropped;
mod headless;
mod labels_ui;
mod links_ui;
mod notice;
mod parts_ui;
mod picker;
mod raise;
mod register;
mod reports_ui;
#[cfg(target_os = "macos")]
mod macos_open;
mod platform;
mod single;
mod splitwise_ui;
mod sync_ui;

use ledgerly_core::paths;

fn is_bank_file(arg: &str) -> bool {
    let lower = arg.to_lowercase();
    [".ofx", ".qfx", ".qbo", ".csv"].iter().any(|e| lower.ends_with(e))
}


fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--screenshots" || a == "--demo-shots") {
        platform::attach_console();
    }
    if let Some(pos) = args.iter().position(|a| a == "--screenshots") {
        let dir = args.get(pos + 1).map(std::path::PathBuf::from).unwrap_or_else(|| "spike-shots".into());
        return headless::run(&dir);
    }
    // For trying things out: writes the demo household to <dir>/demo.db.
    if let Some(pos) = args.iter().position(|a| a == "--demo-db") {
        let dir = args.get(pos + 1).map(std::path::PathBuf::from).unwrap_or_else(|| ".".into());
        println!("{}", demo::create(&dir)?.display());
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--demo-shots") {
        let dir = args.get(pos + 1).map(std::path::PathBuf::from).unwrap_or_else(|| "demo-shots".into());
        return demo::run(&dir);
    }
    applog::init();
    let result = run(&args);
    match &result {
        Ok(()) => applog::info("Ledgerly closed"),
        Err(e) => {
        // Opened from the Finder, the Start menu or a dock, nobody sees stderr: say it in a
        // window too.
        let text = format!("Ledgerly stopped: {e:#}");
        applog::error(&text);
        let log = applog::path().map(|p| format!("\n\nThe log is {}.", p.display())).unwrap_or_default();
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Ledgerly").set_description(format!("{text}{log}")).show();
        }
    }
    result
}

fn run(args: &[String]) -> anyhow::Result<()> {
    // Bank files given on the command line (a double-click in the file manager). If Ledgerly is
    // running already, they go to it and this one ends.
    let files: Vec<std::path::PathBuf> = args[1..].iter().filter(|a| is_bank_file(a)).map(std::path::PathBuf::from).collect();
    if !files.is_empty() && single::forward(&files) {
        return Ok(());
    }
    // Wayland app id: the compositor matches it to ledgerly.desktop for the dock icon. It must be
    // set before the window exists (later it is ignored) and after a backend is chosen (before,
    // it fails), so the backend is chosen here rather than on the first window.
    slint::BackendSelector::new().select()?;
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("ledgerly")?;
    let (app, state) = controller::build(&paths::database()?, &paths::attachments_dir()?)?;
    single::listen(&app);
    // macOS sends files opened from the Finder as an Apple Event rather than arguments.
    #[cfg(target_os = "macos")]
    macos_open::listen(&app);
    if !files.is_empty() {
        app.set_page(0);
        controller::open_import_files(&app, &mut state.borrow_mut(), files);
    }
    app.window().set_maximized(true);
    // The zoom from last time, applied once the window exists and knows the desktop's scale.
    let zoom_file = paths::config_dir()?.join("zoom");
    let saved: f32 = std::fs::read_to_string(&zoom_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(1.0);
    state.borrow_mut().zoom_file = Some(zoom_file);
    state.borrow_mut().splitwise.keyring = true;
    state.borrow_mut().sync.keyring = true;
    sync_ui::start(&app, &state, None);
    {
        // Closing: the last changes go to Dropbox and the lock is let go first.
        let state = state.clone();
        app.window().on_close_requested(move || {
            sync_ui::closing(&state);
            slint::CloseRequestResponse::HideWindow
        });
    }
    if (saved - 1.0).abs() > 0.01 {
        let (weak, state) = (app.as_weak(), state.clone());
        slint::Timer::single_shot(std::time::Duration::from_millis(150), move || {
            if let Some(app) = weak.upgrade() {
                controller::set_zoom(&app, &mut state.borrow_mut(), saved);
            }
        });
    }
    catch_zoom_keys(&app, state.clone());
    #[cfg(target_os = "linux")]
    listen_for_drops(app.as_weak(), 0);
    slint::ComponentHandle::run(&app)?;
    Ok(())
}

/// Ctrl+scroll and Ctrl with + − 0 zoom the whole window. They are taken from winit before Slint
/// sees them: Slint gives scroll events to the list under the pointer, and keys to whatever has
/// focus, which may be nothing.
fn catch_zoom_keys(app: &AppWindow, state: controller::Shared) {
    use slint::winit_030::winit::event::{MouseScrollDelta, WindowEvent};
    use slint::winit_030::winit::keyboard::Key;
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    use std::cell::Cell;

    let weak = app.as_weak();
    let dropped = app.as_weak();
    let ctrl = Cell::new(false);
    // Touchpads send many small pixel steps; one zoom step per 60 pixels.
    let pixels = Cell::new(0.0f64);
    let zoom = move |step: i32| {
        let weak = weak.clone();
        // Not while winit's event is being handled: the zoom changes the window's scale.
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(app) = weak.upgrade() {
                app.invoke_zoom(step);
            }
        });
    };
    // The desktop sets the window's scale again when it moves to another screen, and Slint lays
    // out a resized window at that scale: put the zoom back on top each time.
    let reapply = {
        let weak = app.as_weak();
        move |desktop: Option<f32>| {
            let (weak, state) = (weak.clone(), state.clone());
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                let Some(app) = weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                if (st.zoom - 1.0).abs() < 0.01 {
                    return;
                }
                let desktop = desktop.unwrap_or_else(|| app.window().scale_factor() / st.zoom);
                let zoom = st.zoom;
                controller::apply_zoom(&app, &mut st, zoom, desktop);
            });
        }
    };
    app.window().on_winit_window_event(move |_, event| match event {
        WindowEvent::Resized(_) => {
            reapply(None);
            EventResult::Propagate
        }
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            reapply(Some(*scale_factor as f32));
            EventResult::Propagate
        }
        // X11, Windows and macOS: one event per file (Wayland goes through `listen_for_drops`).
        WindowEvent::DroppedFile(path) => {
            let (weak, path) = (dropped.clone(), path.clone());
            slint::Timer::single_shot(std::time::Duration::ZERO, move || {
                if let Some(app) = weak.upgrade() {
                    dropped::route(&app, vec![path]);
                }
            });
            EventResult::Propagate
        }
        WindowEvent::ModifiersChanged(m) => {
            ctrl.set(m.state().control_key());
            EventResult::Propagate
        }
        WindowEvent::MouseWheel { delta, .. } if ctrl.get() => {
            match delta {
                MouseScrollDelta::LineDelta(_, y) if *y != 0.0 => zoom(if *y > 0.0 { 1 } else { -1 }),
                MouseScrollDelta::PixelDelta(p) => {
                    pixels.set(pixels.get() + p.y);
                    if pixels.get().abs() >= 60.0 {
                        zoom(if pixels.get() > 0.0 { 1 } else { -1 });
                        pixels.set(0.0);
                    }
                }
                _ => {}
            }
            EventResult::PreventDefault
        }
        WindowEvent::KeyboardInput { event, .. } if ctrl.get() && event.state.is_pressed() => {
            let step = match &event.logical_key {
                Key::Character(c) if c == "=" || c == "+" => Some(1),
                Key::Character(c) if c == "-" || c == "_" => Some(-1),
                Key::Character(c) if c == "0" => Some(0),
                _ => None,
            };
            match step {
                Some(s) => {
                    zoom(s);
                    EventResult::PreventDefault
                }
                None => EventResult::Propagate,
            }
        }
        _ => EventResult::Propagate,
    });
}

/// Under Wayland, listens for files dropped on the window once winit has created it (it does so
/// after the event loop starts). Under X11 winit reports drops itself.
#[cfg(target_os = "linux")]
fn listen_for_drops(weak: slint::Weak<AppWindow>, attempt: u32) {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    slint::Timer::single_shot(std::time::Duration::from_millis(200), move || {
        let Some(app) = weak.upgrade() else { return };
        let handles = app.window().with_winit_window(|w| {
            let display = w.display_handle().ok()?.as_raw();
            let window = w.window_handle().ok()?.as_raw();
            match (display, window) {
                (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) => Some(Some((d.display.as_ptr(), s.surface.as_ptr()))),
                _ => Some(None),
            }
        });
        match handles.flatten() {
            None if attempt < 20 => listen_for_drops(weak, attempt + 1),
            Some(Some((display, surface))) => {
                let weak = app.as_weak();
                let deliver = Box::new(move |paths: Vec<std::path::PathBuf>| {
                    let _ = weak.upgrade_in_event_loop(move |app| dropped::route(&app, paths));
                });
                // SAFETY: winit's display and surface live as long as the window, which is the
                // program's.
                if let Err(e) = unsafe { dropped::wayland::listen(display, surface, deliver) } {
                    let text = format!("Dropping files on the window will not work: {e:#}");
                    applog::error(&text);
                    eprintln!("{text}");
                }
            }
            _ => {}
        }
    });
}
