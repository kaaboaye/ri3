//! What the seat's keyboard focus points at. X11 windows need more than Wayland focus on their surface: the
//! window manager also gives them X input focus (or `WM_TAKE_FOCUS`), which smithay's `X11Surface` does when it
//! becomes the keyboard target.

use std::borrow::Cow;

use smithay::backend::input::KeyState;
use smithay::desktop::PopupKind;
use smithay::input::Seat;
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::xwayland::X11Surface;

use crate::state::Ri3;

#[derive(Clone, PartialEq)]
pub enum KeyboardFocusTarget {
    /// A Wayland toplevel, popup or other surface.
    Surface(WlSurface),
    /// A managed X11 window (boxed: an `X11Surface` is large).
    X11(Box<X11Surface>),
}

/// Compact representation: smithay's `KeyboardHandle::send_keymap` is `#[instrument]`ed at INFO level and formats
/// the focus on every key press/release even when the keymap is unchanged; deriving `Debug` dumped all of
/// `X11Surface` (~40 atoms, size hints, connection) on every keystroke.
impl std::fmt::Debug for KeyboardFocusTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyboardFocusTarget::Surface(s) => f.debug_tuple("Surface").field(&s.id()).finish(),
            KeyboardFocusTarget::X11(s) => f.debug_tuple("X11").field(&s.window_id()).finish(),
        }
    }
}

impl From<WlSurface> for KeyboardFocusTarget {
    fn from(surface: WlSurface) -> Self {
        KeyboardFocusTarget::Surface(surface)
    }
}

impl From<PopupKind> for KeyboardFocusTarget {
    fn from(popup: PopupKind) -> Self {
        KeyboardFocusTarget::Surface(popup.wl_surface().clone())
    }
}

/// Popup grabs start from the keyboard target of the popup's parent, which is never an X11 window.
impl From<KeyboardFocusTarget> for WlSurface {
    fn from(target: KeyboardFocusTarget) -> Self {
        match target {
            KeyboardFocusTarget::Surface(s) => s,
            KeyboardFocusTarget::X11(_) => unreachable!("X11 windows have no xdg popups"),
        }
    }
}

impl From<X11Surface> for KeyboardFocusTarget {
    fn from(surface: X11Surface) -> Self {
        KeyboardFocusTarget::X11(Box::new(surface))
    }
}

impl IsAlive for KeyboardFocusTarget {
    fn alive(&self) -> bool {
        match self {
            KeyboardFocusTarget::Surface(s) => s.alive(),
            KeyboardFocusTarget::X11(s) => s.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            KeyboardFocusTarget::Surface(s) => Some(Cow::Borrowed(s)),
            KeyboardFocusTarget::X11(s) => s.wl_surface().map(Cow::Owned),
        }
    }
}

impl KeyboardTarget<Ri3> for KeyboardFocusTarget {
    fn enter(&self, seat: &Seat<Ri3>, data: &mut Ri3, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
        match self {
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::enter(s.as_ref(), seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<Ri3>, data: &mut Ri3, serial: Serial) {
        match self {
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::leave(s, seat, data, serial),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::leave(s.as_ref(), seat, data, serial),
        }
    }

    fn key(
        &self,
        seat: &Seat<Ri3>,
        data: &mut Ri3,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: smithay::backend::input::InputTime,
    ) {
        match self {
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::key(s.as_ref(), seat, data, key, state, serial, time),
        }
    }

    fn key_repeat(
        &self,
        seat: &Seat<Ri3>,
        data: &mut Ri3,
        key: KeysymHandle<'_>,
        serial: Serial,
        time: smithay::backend::input::InputTime,
    ) {
        match self {
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::key_repeat(s, seat, data, key, serial, time),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::key_repeat(s.as_ref(), seat, data, key, serial, time),
        }
    }

    fn modifiers(&self, seat: &Seat<Ri3>, data: &mut Ri3, modifiers: ModifiersState, serial: Serial) {
        match self {
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::modifiers(s.as_ref(), seat, data, modifiers, serial),
        }
    }
}
