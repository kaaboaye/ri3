//! The tray: StatusNotifierItem icons of other programs at the right end of the bar.
//!
//! This module has no Wayland in it: the D-Bus side runs on a thread ([`host`]) that only exists while a tray is
//! wanted, and talks to the bar in [`Command`]s and [`Event`]s.

pub mod dbusmenu;
mod host;
pub mod item;
mod watcher;

use futures_channel::mpsc::{self, UnboundedSender};
use ri3_icons::Image;
use smithay_client_toolkit::reexports::calloop::channel::{self, Channel};

use dbusmenu::Entry;
pub use host::{Click, Command};
use host::Input;
use item::Look;

/// Numbers the items as they come.
pub type ItemId = u32;

pub enum Event {
    /// A new item, or one that looks different now.
    Item { id: ItemId, name: String, icon: Option<Image>, opens_menu: bool },
    Gone(ItemId),
    /// The menu that was asked for (`opening`), or a new version of it.
    Menu { item: ItemId, root: Entry, opening: bool },
    MenuClosed(ItemId),
}

/// The bar's end of the tray thread, which ends when this is dropped.
pub struct Tray {
    commands: UnboundedSender<Input>,
}

impl Tray {
    pub fn start(look: Look) -> std::io::Result<(Tray, Channel<Event>)> {
        let (commands, inputs) = mpsc::unbounded();
        let (events, channel) = channel::channel();
        let to_self = commands.clone();
        std::thread::Builder::new().name("tray".into()).spawn(move || {
            if let Err(err) = zbus::block_on(host::run(look, events, to_self, inputs)) {
                eprintln!("ri3-bar: no tray: {err}");
            }
        })?;
        Ok((Tray { commands }, channel))
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.unbounded_send(Input::Command(command));
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.commands.unbounded_send(Input::Stop);
    }
}
