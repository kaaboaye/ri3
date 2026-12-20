//! Keys for an X11 app under a keymap that is replaced soon after: characters the layout lacks, typed by the agent
//! (see [`crate::agent`]'s typing) or by a program with a virtual keyboard of its own (`wtype`, dictation tools).
//!
//! A Wayland app gets a new keymap in order with the keys and uses it from then on. An X11 app does not. Xwayland
//! applies a keymap as it reads it, but delivers keys later, from its input queue; and the app looks up what a key types
//! in the X server's keymap only when it handles the key, fetching the keymap anew after it heard that it changed
//! (GTK with `XkbGetUpdatedMap`, Xlib with `XGetKeyboardMapping`). A keymap put back right after the keys is the one it
//! finds: `Zażółć` came as `Za1234` (round 6 of the agent's tests), the keys the temporary keymap had put the letters
//! on, and whatever `wtype` typed into an X11 window came as digits.
//!
//! So the keymap stays until the app has handled the keys. It is asked with `_NET_WM_PING` after them: an app answers
//! once it handled what came before the question, and looked keys up on the way. Only questions that went out after
//! the keys were written to Xwayland count, and as Xwayland reads ri3's Wayland events and the window manager's
//! requests on two connections, where a question may overtake the keys, two answers in a row are needed (as for the
//! agent's input in `agent::ack`). A window that does not take `_NET_WM_PING` cannot confirm anything: the agent's
//! text is refused there, before a key is sent.
//!
//! One question can be out per window. Whoever finds one out already (the agent's own questions) waits for its answer
//! and asks then.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::Resource;
use smithay::xwayland::X11Surface;
use smithay::xwayland::xwm::PingError;
use smithay::xwayland::XWaylandClientData;

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;
use crate::windows::root_surface;

/// How long a keymap waits for an X11 app's answer before it is put back all the same: the app hangs.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// Timestamps of the questions: unique, never 0, and apart from those of `agent::ack`, which count up from 1.
static STAMP: AtomicU32 = AtomicU32::new(0x4000_0000);

fn next_stamp() -> u32 {
    STAMP.fetch_add(1, Ordering::Relaxed).max(1)
}

/// Waits until an X11 window has handled the keys it got.
pub struct Barrier {
    surface: X11Surface,
    /// The question out: its timestamp, and whether its answer counts (it went out after the keys).
    asked: Option<(u32, bool)>,
    /// Whether the keys went out: questions from now on count.
    keys_out: bool,
    /// Answers still needed.
    left: u8,
    pub started: Instant,
}

impl Barrier {
    /// Asks `surface` before keys go out to it, which tells whether it can answer at all: `None` if it cannot.
    pub fn new(surface: X11Surface) -> Option<Barrier> {
        let mut barrier = Barrier { surface, asked: None, keys_out: false, left: 2, started: Instant::now() };
        barrier.ask().then_some(barrier)
    }

    /// Sends a question unless one is out. `false`: the window does not take `_NET_WM_PING`.
    fn ask(&mut self) -> bool {
        let stamp = next_stamp();
        match self.surface.send_ping(stamp) {
            Ok(()) => {
                self.asked = Some((stamp, self.keys_out));
                true
            }
            // Ours or somebody else's: its answer comes, and then this one asks.
            Err(PingError::PingAlreadyPending(_)) => true,
            Err(_) => false,
        }
    }

    /// The keys went out, and were written to Xwayland: questions from now on count.
    pub fn keys_out(&mut self) {
        self.keys_out = true;
        if self.asked.is_none() {
            self.ask();
        }
    }

    /// An answer of `surface` to the question with `stamp`. Whether the window has handled the keys now.
    pub fn answered(&mut self, surface: &X11Surface, stamp: u32) -> bool {
        if *surface != self.surface || self.through() {
            return self.through();
        }
        if let Some((ours, counts)) = self.asked
            && ours == stamp
        {
            self.asked = None;
            if counts {
                self.left -= 1;
            }
        }
        // After ours or somebody else's answer: the next question.
        if !self.through() && self.asked.is_none() && self.keys_out && !self.ask() {
            // It stopped taking `_NET_WM_PING`: nothing more to wait for.
            self.left = 0;
        }
        self.through()
    }

    /// Whether the window has handled the keys.
    pub fn through(&self) -> bool {
        self.left == 0
    }

    /// Whether the window is still there to answer.
    pub fn alive(&self) -> bool {
        self.surface.alive() && self.surface.is_mapped()
    }

    pub fn is_for(&self, surface: &X11Surface) -> bool {
        self.surface == *surface
    }
}

impl Ri3 {
    /// The X11 window with the keyboard focus, if the focus is in one.
    pub fn keyboard_x11(&self) -> Option<X11Surface> {
        match self.seat.get_keyboard()?.current_focus()? {
            KeyboardFocusTarget::X11(surface) => Some(*surface),
            KeyboardFocusTarget::Surface(surface) => {
                surface.client()?.get_data::<XWaylandClientData>()?;
                self.windows.find_x11_by_surface(&root_surface(&surface))
            }
        }
    }

    /// Starts waiting until the X11 window with the keyboard focus has handled the keys about to go out, if the focus is
    /// in one. `Err(())`: it is one that cannot say so.
    pub fn x11_keymap_barrier(&self) -> Result<Option<Barrier>, ()> {
        match self.keyboard_x11() {
            Some(surface) => Barrier::new(surface).map(Some).ok_or(()),
            None => Ok(None),
        }
    }

    /// Writes what went to the apps to their sockets now, so that a question to an X11 window after it comes after the
    /// keys (see [`Barrier::keys_out`]).
    pub fn flush_for_x11(&mut self) {
        if let Err(err) = self.display_handle.flush_clients() {
            tracing::debug!(?err, "cannot flush the clients");
        }
    }

    /// An X11 window answered `_NET_WM_PING`: keymaps that waited for it may go.
    pub fn x11_keymap_answer(&mut self, surface: &X11Surface, stamp: u32) {
        if self.input.virtual_barrier.as_mut().is_some_and(|b| b.answered(surface, stamp)) {
            self.virtual_keymap_through();
        }
        self.typing_x11_answer(surface, stamp);
    }

    /// An X11 window went away: nothing waits for it any more.
    pub fn x11_keymap_gone(&mut self, surface: &X11Surface) {
        if self.input.virtual_barrier.as_ref().is_some_and(|b| b.is_for(surface)) {
            self.virtual_keymap_through();
        }
        self.typing_x11_gone(surface);
    }
}
