//! The clipboard for the controls' panel: copying an address, pasting a password. Only while the panel has the keyboard
//! does the compositor tell the bar what was copied, and the bar reads it only when the user pastes.

use std::io::{Read, Write};

use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{CopyPasteSource, DataSourceHandler};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
use smithay_client_toolkit::reexports::calloop::channel;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_data_device::WlDataDevice, wl_data_device_manager::DndAction, wl_data_source::WlDataSource};
use wayland_client::protocol::{wl_seat::WlSeat, wl_surface::WlSurface};
use wayland_client::{Connection, QueueHandle};

use crate::app::App;

const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// Longer than any password.
const MOST: u64 = 4096;

pub struct Clipboard {
    manager: Option<DataDeviceManagerState>,
    /// While the panel is open.
    device: Option<DataDevice>,
    /// What the bar has copied, as long as nobody copied something else.
    copied: Option<(CopyPasteSource, String)>,
}

impl Clipboard {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Clipboard {
        Clipboard { manager: DataDeviceManagerState::bind(globals, qh).ok(), device: None, copied: None }
    }

    /// The panel has the keyboard, or not any more.
    pub fn listen(&mut self, qh: &QueueHandle<App>, seat: Option<&WlSeat>) {
        self.device = self.manager.as_ref().zip(seat).map(|(manager, seat)| manager.get_data_device(qh, seat));
    }

    /// Returns whether it could.
    pub fn copy(&mut self, qh: &QueueHandle<App>, serial: u32, text: String) -> bool {
        let (Some(manager), Some(device)) = (&self.manager, &self.device) else { return false };
        let source = manager.create_copy_paste_source(qh, TEXT);
        source.set_selection(device, serial);
        self.copied = Some((source, text));
        true
    }
}

impl App {
    /// Reads the text that was copied last, on a thread: its owner may take its time. It arrives in
    /// [`App::pasted`](crate::app::App::pasted).
    pub fn paste(&mut self) {
        let Some(offer) = self.clipboard.device.as_ref().and_then(|d| d.data().selection_offer()) else { return };
        let Some(mime) = offer.with_mime_types(|offered| TEXT.into_iter().find(|t| offered.iter().any(|o| o == t))) else { return };
        let Ok(pipe) = offer.receive(mime.to_string()) else { return };
        let (sender, receiver) = channel::channel();
        let read = move || {
            let mut text = Vec::new();
            if pipe.take(MOST).read_to_end(&mut text).is_ok()
                && let Ok(text) = String::from_utf8(text)
            {
                let _ = sender.send(text);
            }
        };
        if std::thread::Builder::new().name("paste".into()).spawn(read).is_ok() {
            let _ = self.loop_handle.insert_source(receiver, |event, _, app| {
                if let channel::Event::Msg(text) = event {
                    app.pasted(&text);
                }
            });
        }
    }
}

impl DataSourceHandler for App {
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource, _: String, mut pipe: WritePipe) {
        let Some((_, text)) = self.clipboard.copied.as_ref().filter(|(own, _)| own.inner() == source) else { return };
        let text = text.clone();
        // Who pastes may not read at once.
        let _ = std::thread::Builder::new().name("copy".into()).spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.clipboard.copied.take_if(|(own, _)| own.inner() == source);
    }
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

/// The bar takes nothing that is dragged onto it.
impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64, _: &WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}
