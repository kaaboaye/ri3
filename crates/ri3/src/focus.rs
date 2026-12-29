//! What the seat's keyboard focus points at. X11 windows need more than Wayland focus on their surface: the
//! window manager also gives them X input focus (or `WM_TAKE_FOCUS`), which smithay's `X11Surface` does when it
//! becomes the keyboard target.
//!
//! A new Wayland window has the focus as soon as it is in the tree, but hears of it only once it drew its first picture,
//! as from compositors that focus a window when it appears. Chromium 159 forgot a focus that came before that: its window
//! ignored every key until a click or another change of focus. What is typed meanwhile is kept for it ([`Withheld`]).

use std::any::Any;
use std::borrow::Cow;

use smithay::backend::input::KeyState;
use smithay::desktop::PopupKind;
use smithay::input::Seat;
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::reexports::wayland_server::protocol::{wl_keyboard, wl_seat};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{IsAlive, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::xwayland::X11Surface;

use crate::state::Ri3;

/// So many events are kept for a window that has not drawn yet: more would not fit into its socket at once.
const WITHHELD_EVENTS: usize = 200;

/// The keyboard focus a window will hear of with its first picture, and what was typed since it has it.
pub struct Withheld {
    surface: WlSurface,
    serial: Serial,
    /// The keys (xkb keycodes) that were down when it got the focus and still are.
    held: Vec<u32>,
    /// Those pressed since that still are.
    down: Vec<u32>,
    events: Vec<Event>,
}

#[derive(Debug, PartialEq)]
enum Event {
    Key { code: u32, state: KeyState, serial: Serial, time: u32 },
    Modifiers(ModifiersState, Serial),
}

impl Withheld {
    fn new(surface: WlSurface, serial: Serial, held: Vec<u32>) -> Self {
        Withheld { surface, serial, held, down: Vec::new(), events: Vec::new() }
    }

    fn key(&mut self, code: u32, state: KeyState, serial: Serial, time: u32) {
        let known = match state {
            KeyState::Pressed if self.events.len() >= WITHHELD_EVENTS => false,
            KeyState::Pressed => {
                self.down.push(code);
                true
            }
            // The window never hears of a key that was down before and is not any more.
            KeyState::Released => {
                self.held.retain(|&held| held != code);
                let before = self.down.len();
                self.down.retain(|&down| down != code);
                self.down.len() < before
            }
        };
        if known {
            self.events.push(Event::Key { code, state, serial, time });
        }
    }

    fn modifiers(&mut self, modifiers: ModifiersState, serial: Serial) {
        if let Some(Event::Modifiers(..)) = self.events.last() {
            self.events.pop();
        }
        self.events.push(Event::Modifiers(modifiers, serial));
    }
}

impl Ri3 {
    /// What is kept for `surface`, if it has the focus and does not know yet.
    fn withheld_from(&mut self, surface: &WlSurface) -> Option<&mut Withheld> {
        self.windows.withheld.as_mut().filter(|w| w.surface == *surface)
    }

    /// Whether the surface has the keyboard focus but has not drawn yet, so that it does not know.
    pub fn is_focus_withheld(&self, surface: &WlSurface) -> bool {
        self.windows.withheld.as_ref().is_some_and(|w| w.surface == *surface)
    }

    /// The window with the focus hears of it although it has not drawn yet, for what cannot wait until then.
    pub fn give_focus_now(&mut self) {
        if let Some(surface) = self.windows.withheld.as_ref().map(|w| w.surface.clone()) {
            self.give_withheld_focus(&surface);
        }
    }

    /// A client asks for another `wl_keyboard`, which smithay tells of the focus at once: the ones it has hear of it
    /// before, not once more later.
    pub fn focus_before_new_keyboard(&mut self, client: &Client, request: &dyn Any) {
        let Some(withheld) = &self.windows.withheld else { return };
        if matches!(request.downcast_ref(), Some(wl_seat::Request::GetKeyboard { .. }))
            && withheld.surface.client().is_some_and(|c| c == *client)
        {
            self.give_focus_now();
        }
    }

    /// A window drew its first picture: it hears that it has the keyboard focus, and gets what was typed since.
    pub fn give_withheld_focus(&mut self, surface: &WlSurface) {
        let Some(withheld) = self.windows.withheld.take_if(|w| w.surface == *surface) else { return };
        let Some(client) = surface.client() else { return };
        let (seat, keyboard) = (self.seat.clone(), self.seat.get_keyboard().unwrap());
        keyboard.with_pressed_keysyms(|mut keys| {
            keys.retain(|key| withheld.held.contains(&key.raw_code().raw()));
            KeyboardTarget::enter(surface, &seat, self, keys, withheld.serial);
        });
        let keyboards: Vec<_> = keyboard.client_keyboards(&client).collect();
        for event in withheld.events {
            match event {
                Event::Key { code, state, serial, time } => {
                    let state = match state {
                        KeyState::Pressed => wl_keyboard::KeyState::Pressed,
                        KeyState::Released => wl_keyboard::KeyState::Released,
                    };
                    keyboards.iter().for_each(|k| k.key(serial.into(), time, code - 8, state));
                }
                Event::Modifiers(modifiers, serial) => {
                    KeyboardTarget::modifiers(surface, &seat, self, modifiers, serial);
                }
            }
        }
    }
}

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
            KeyboardFocusTarget::Surface(s) if data.windows.is_undrawn(s) => {
                let held = keys.iter().map(|key| key.raw_code().raw()).collect();
                data.windows.withheld = Some(Withheld::new(s.clone(), serial, held));
            }
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::enter(s.as_ref(), seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<Ri3>, data: &mut Ri3, serial: Serial) {
        match self {
            KeyboardFocusTarget::Surface(s) if data.is_focus_withheld(s) => data.windows.withheld = None,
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
            KeyboardFocusTarget::Surface(s) => match data.withheld_from(s) {
                Some(withheld) => withheld.key(key.raw_code().raw(), state, serial, time.millis()),
                None => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            },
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
            KeyboardFocusTarget::Surface(s) if data.is_focus_withheld(s) => {}
            KeyboardFocusTarget::Surface(s) => KeyboardTarget::key_repeat(s, seat, data, key, serial, time),
            KeyboardFocusTarget::X11(s) => KeyboardTarget::key_repeat(s.as_ref(), seat, data, key, serial, time),
        }
    }

    fn modifiers(&self, seat: &Seat<Ri3>, data: &mut Ri3, modifiers: ModifiersState, serial: Serial) {
        match self {
            KeyboardFocusTarget::Surface(s) => match data.withheld_from(s) {
                Some(withheld) => withheld.modifiers(modifiers, serial),
                None => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            },
            KeyboardFocusTarget::X11(s) => KeyboardTarget::modifiers(s.as_ref(), seat, data, modifiers, serial),
        }
    }
}
