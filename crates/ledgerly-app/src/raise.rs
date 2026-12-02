//! Bringing the window to the front when a file is opened while Ledgerly is already running, so a
//! double-click in the file manager shows the import right away.
//!
//! winit raises windows on X11 and Windows, but not on Wayland, where a window may only take focus
//! with an xdg-activation token. The launcher may hand one over in `XDG_ACTIVATION_TOKEN` (the
//! second Ledgerly forwards it); otherwise Ledgerly asks the compositor for one itself, which
//! COSMIC grants to programs that are not sandboxed.

use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;

/// The token the launcher gave this process, to pass on to the Ledgerly already running.
pub fn launch_token() -> Option<String> {
    std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty())
}

/// Lets the Ledgerly already running take the foreground. Windows gives that right to the program
/// the user just started, which is this one, not the one that will show the file.
pub fn allow_other_to_come_forward() {
    #[cfg(windows)]
    // SAFETY: a plain call with no pointers.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY);
    }
}

/// Shows the window, unminimized and in front.
pub fn raise(app: &crate::AppWindow, token: Option<String>) {
    let _ = app.show();
    app.window().set_minimized(false);
    #[cfg(target_os = "linux")]
    if let Some((display, surface)) = wayland_handles(app) {
        // SAFETY: winit's display and surface live as long as the window, which is the program's.
        if let Err(e) = unsafe { wayland::activate(display, surface, token) } {
            crate::applog::error(&format!("Could not bring the window forward: {e:#}"));
        }
        return;
    }
    let _ = token;
    app.window().with_winit_window(|w| w.focus_window());
}

/// The window's wl_display and wl_surface, under Wayland.
#[cfg(target_os = "linux")]
pub fn wayland_handles(app: &crate::AppWindow) -> Option<(*mut std::ffi::c_void, *mut std::ffi::c_void)> {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    app.window()
        .with_winit_window(|w| match (w.display_handle().ok()?.as_raw(), w.window_handle().ok()?.as_raw()) {
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) => Some((d.display.as_ptr(), s.surface.as_ptr())),
            _ => None,
        })
        .flatten()
}

#[cfg(target_os = "linux")]
mod wayland {
    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_surface::WlSurface;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{self, XdgActivationTokenV1};
    use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::{self, XdgActivationV1};

    #[derive(Default)]
    struct State {
        activation: Option<XdgActivationV1>,
        token: Option<String>,
    }

    impl Dispatch<WlRegistry, ()> for State {
        fn event(state: &mut Self, registry: &WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, .. } = event
                && interface == XdgActivationV1::interface().name
            {
                state.activation = Some(registry.bind(name, 1, qh, ()));
            }
        }
    }

    impl Dispatch<XdgActivationV1, ()> for State {
        fn event(_: &mut Self, _: &XdgActivationV1, _: xdg_activation_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<XdgActivationTokenV1, ()> for State {
        fn event(state: &mut Self, _: &XdgActivationTokenV1, event: xdg_activation_token_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let xdg_activation_token_v1::Event::Done { token } = event {
                state.token = Some(token);
            }
        }
    }

    /// Activates the window with this wl_display and wl_surface, with `token` or one asked for.
    ///
    /// # Safety
    /// Both pointers must be the live ones of the window.
    pub unsafe fn activate(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, token: Option<String>) -> anyhow::Result<()> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let conn = Connection::from_backend(backend);
        let surface_id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast())? };
        let surface = WlSurface::from_id(&conn, surface_id)?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        let Some(activation) = state.activation.clone() else { anyhow::bail!("the compositor does not offer xdg-activation") };
        let token = match token {
            Some(t) => t,
            None => {
                let request = activation.get_activation_token(&qh, ());
                request.set_app_id("ledgerly".into());
                request.set_surface(&surface);
                request.commit();
                while state.token.is_none() {
                    queue.blocking_dispatch(&mut state)?;
                }
                request.destroy();
                state.token.take().unwrap_or_default()
            }
        };
        activation.activate(token, &surface);
        activation.destroy();
        conn.flush()?;
        Ok(())
    }
}
