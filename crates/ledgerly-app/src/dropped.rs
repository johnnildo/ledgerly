//! Files dropped on the window: bank files and Splitwise exports are imported; with the
//! attachments panel open, anything dropped is attached to its transaction, and on the
//! Attachments page it is added there, unattached.
//!
//! winit reports dropped files on X11, Windows and macOS (`main.rs` passes them on). It does not
//! on Wayland, so there Ledgerly listens on the seat's data device itself (`wayland`).

use crate::{AppWindow, ImportUi};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::PathBuf;

const IMPORTABLE: [&str; 4] = ["ofx", "qfx", "qbo", "csv"];

fn list(paths: &[PathBuf]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(paths.iter().map(|p| SharedString::from(p.to_string_lossy().as_ref())).collect::<Vec<_>>()))
}

pub fn route(app: &AppWindow, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    if app.get_att_open() {
        app.invoke_att_files_picked(list(&paths));
        return;
    }
    // On the Attachments page anything dropped is kept, for a transaction to come.
    if app.get_page() == 3 {
        app.invoke_all_att_files_picked(list(&paths));
        return;
    }
    let (import, other): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|p| p.extension().is_some_and(|e| IMPORTABLE.iter().any(|x| e.eq_ignore_ascii_case(x))));
    if !import.is_empty() {
        app.global::<ImportUi>().invoke_files_opened(list(&import));
    }
    if !other.is_empty() {
        crate::notice::show(app, 
            format!(
                "{} not imported: drop bank files (OFX, QFX) or Splitwise exports (CSV) here, or open a transaction's attachments (or the Attachments page) to add files.",
                if other.len() == 1 { "1 file was".to_string() } else { format!("{} files were", other.len()) }
            )
            .into(),
        );
    }
}

// Only Wayland drops arrive as a uri-list.
#[cfg(any(target_os = "linux", test))]
/// The paths in a text/uri-list: local file:// URIs, percent-decoded; comments and other
/// schemes left out.
pub fn uri_list_paths(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // file://host/path: only this machine's files.
        .filter_map(|rest| rest.find('/').map(|i| &rest[i..]))
        .map(|p| PathBuf::from(percent_decode(p)))
        .collect()
}

#[cfg(any(target_os = "linux", test))]
fn percent_decode(s: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
pub mod wayland {
    //! Wayland drag and drop: a data device per seat on its own event queue over winit's
    //! connection, accepting text/uri-list over Ledgerly's window.

    use std::io::Read;
    use std::os::fd::AsFd;
    use std::path::PathBuf;
    use wayland_client::backend::Backend;
    use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
    use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
    use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::protocol::wl_seat::{self, WlSeat};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};

    const URI_LIST: &str = "text/uri-list";

    struct State {
        conn: Connection,
        /// Ledgerly's wl_surface, as a pointer: the window the drop must be over.
        surface: usize,
        manager: Option<WlDataDeviceManager>,
        seats: Vec<WlSeat>,
        /// Offers made so far and whether they carry a file list.
        offers: Vec<(WlDataOffer, bool)>,
        /// The drag in progress: its offer, and whether it is over our window with files.
        over: Option<(WlDataOffer, bool)>,
        deliver: Box<dyn Fn(Vec<PathBuf>) + Send>,
    }

    impl State {
        fn has_files(&self, offer: &WlDataOffer) -> bool {
            self.offers.iter().any(|(o, files)| o == offer && *files)
        }

        fn forget(&mut self, offer: &WlDataOffer) {
            self.offers.retain(|(o, _)| o != offer);
            offer.destroy();
        }
    }

    impl Dispatch<WlRegistry, ()> for State {
        fn event(state: &mut Self, registry: &WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            if let wl_registry::Event::Global { name, interface, version } = event {
                match interface.as_str() {
                    "wl_data_device_manager" => state.manager = Some(registry.bind(name, version.min(3), qh, ())),
                    "wl_seat" => state.seats.push(registry.bind(name, version.min(5), qh, ())),
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<WlSeat, ()> for State {
        fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlDataDeviceManager, ()> for State {
        fn event(_: &mut Self, _: &WlDataDeviceManager, _: <WlDataDeviceManager as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }

    impl Dispatch<WlDataOffer, ()> for State {
        fn event(state: &mut Self, offer: &WlDataOffer, event: wl_data_offer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let wl_data_offer::Event::Offer { mime_type } = event
                && mime_type == URI_LIST
                && let Some(entry) = state.offers.iter_mut().find(|(o, _)| o == offer)
            {
                entry.1 = true;
            }
        }
    }

    impl Dispatch<WlDataDevice, ()> for State {
        fn event(state: &mut Self, _: &WlDataDevice, event: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match event {
                wl_data_device::Event::DataOffer { id } => state.offers.push((id, false)),
                wl_data_device::Event::Enter { serial, surface, id, .. } => {
                    let Some(offer) = id else { return };
                    let ours = surface.id().as_ptr() as usize == state.surface && state.has_files(&offer);
                    if ours {
                        offer.accept(serial, Some(URI_LIST.into()));
                        if offer.version() >= 3 {
                            offer.set_actions(DndAction::Copy, DndAction::Copy);
                        }
                    } else {
                        offer.accept(serial, None);
                    }
                    state.over = Some((offer, ours));
                }
                wl_data_device::Event::Leave => {
                    if let Some((offer, _)) = state.over.take() {
                        state.forget(&offer);
                    }
                }
                wl_data_device::Event::Drop => {
                    let Some((offer, ours)) = state.over.take() else { return };
                    let paths = if ours { receive(&state.conn, &offer) } else { Vec::new() };
                    if offer.version() >= 3 {
                        offer.finish();
                    }
                    state.forget(&offer);
                    if !paths.is_empty() {
                        (state.deliver)(paths);
                    }
                }
                // Clipboard offers are not ours to keep.
                wl_data_device::Event::Selection { id: Some(offer) } => state.forget(&offer),
                _ => {}
            }
        }

        event_created_child!(State, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
        ]);
    }

    /// Reads the dropped file list. The dragging app writes it into a pipe and closes it.
    fn receive(conn: &Connection, offer: &WlDataOffer) -> Vec<PathBuf> {
        let Ok((mut reader, writer)) = std::io::pipe() else { return Vec::new() };
        offer.receive(URI_LIST.into(), writer.as_fd());
        drop(writer);
        if conn.flush().is_err() {
            return Vec::new();
        }
        let mut text = String::new();
        if reader.read_to_string(&mut text).is_err() {
            return Vec::new();
        }
        super::uri_list_paths(&text)
    }

    /// Starts listening for drops on the window with this wl_display and wl_surface.
    ///
    /// # Safety
    /// Both pointers must be the live ones of the window, and outlive the program.
    pub unsafe fn listen(display: *mut std::ffi::c_void, surface: *mut std::ffi::c_void, deliver: Box<dyn Fn(Vec<PathBuf>) + Send>) -> anyhow::Result<()> {
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let conn = Connection::from_backend(backend);
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut state = State { conn: conn.clone(), surface: surface as usize, manager: None, seats: Vec::new(), offers: Vec::new(), over: None, deliver };
        queue.roundtrip(&mut state)?;
        let Some(manager) = state.manager.clone() else { anyhow::bail!("the compositor offers no drag and drop") };
        for seat in state.seats.clone() {
            manager.get_data_device(&seat, &qh, ());
        }
        std::thread::Builder::new().name("wayland-dnd".into()).spawn(move || {
            while queue.blocking_dispatch(&mut state).is_ok() {}
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_local_files_from_a_uri_list() {
        let text = "# from the file manager\r\nfile:///home/sam/Downloads/bank%20statement.qfx\r\nfile://localhost/tmp/a.csv\r\nhttps://example.com/x.ofx\r\n";
        assert_eq!(uri_list_paths(text), [PathBuf::from("/home/sam/Downloads/bank statement.qfx"), PathBuf::from("/tmp/a.csv")]);
        assert_eq!(percent_decode("caf%C3%A9%2"), "café%2");
    }
}
