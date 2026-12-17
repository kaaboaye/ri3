//! Apps that want all keys for themselves, ri3's key bindings included: remote desktops and virtual machines. Wayland
//! apps ask with `keyboard-shortcuts-inhibit-v1`, X11 ones by grabbing the keyboard, which Xwayland passes on
//! (`xwayland-keyboard-grab-v1`).
//!
//! Like in sway, bindings with `--inhibited` work all the same, and `shortcuts_inhibitor enable|disable` decides for a
//! window. The user always gets out: Super+Escape gives ri3 its keys back (and, pressed again, the app), like in GNOME.
//! An app only has the keys while its window has the focus, so the mouse is another way. Switching the virtual terminal
//! and the lock screen never depend on any of this.
//!
//! smithay's own handling of X11 grabs is not used: it keeps the keyboard with that window whatever else gets the
//! focus, the lock screen included.

use std::collections::HashMap;

use ri3_tree::WindowId;
use smithay::desktop::find_popup_root_surface;
use smithay::input::Seat;
use smithay::reexports::wayland_protocols::xwayland::keyboard_grab::zv1::server::zwp_xwayland_keyboard_grab_v1::ZwpXwaylandKeyboardGrabV1;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::xwayland_keyboard_grab::{XWaylandKeyboardGrab, XWaylandKeyboardGrabHandler, XWaylandKeyboardGrabState};

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;
use crate::windows::Windows;

pub struct Shortcuts {
    state: KeyboardShortcutsInhibitState,
    inhibitors: Vec<KeyboardShortcutsInhibitor>,
    /// Keyboard grabs of X11 apps with the surface of the window that has them.
    grabs: Vec<(ZwpXwaylandKeyboardGrabV1, WlSurface)>,
    /// What the user decided for single windows; others get what they ask for.
    decided: HashMap<WindowId, bool>,
}

impl Shortcuts {
    pub fn new(dh: &DisplayHandle) -> Shortcuts {
        XWaylandKeyboardGrabState::new::<Ri3>(dh);
        Shortcuts {
            state: KeyboardShortcutsInhibitState::new::<Ri3>(dh),
            inhibitors: Vec::new(),
            grabs: Vec::new(),
            decided: HashMap::new(),
        }
    }

    fn allowed(&self, window: WindowId) -> bool {
        self.decided.get(&window).copied().unwrap_or(true)
    }

    pub fn decision(&self, window: WindowId) -> Option<bool> {
        self.decided.get(&window).copied()
    }

    /// `shortcuts_inhibitor enable|disable`.
    pub fn decide(&mut self, window: WindowId, allow: bool) {
        self.decided.insert(window, allow);
    }

    pub fn forget(&mut self, window: WindowId) {
        self.decided.remove(&window);
    }
}

impl KeyboardShortcutsInhibitHandler for Ri3 {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.shortcuts.state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.shortcuts.inhibitors.push(inhibitor);
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        self.shortcuts.inhibitors.retain(|i| *i != inhibitor);
    }
}

impl XWaylandKeyboardGrabHandler for Ri3 {
    fn grab(&mut self, surface: WlSurface, _seat: Seat<Self>, grab: XWaylandKeyboardGrab<Self>) {
        self.shortcuts.grabs.push((grab.grab().clone(), surface));
    }

    /// smithay only asks whether there is one.
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<KeyboardFocusTarget> {
        Some(surface.clone().into())
    }
}

impl Ri3 {
    fn window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        self.windows.find_by_surface(surface).and_then(|window| Windows::id_of(&window))
    }

    /// The focused window if it wants all keys, and whether it gets them. Its menus count as the window.
    pub fn shortcuts_wanted(&self) -> Option<(WindowId, bool)> {
        let wants = |surface: &WlSurface| {
            self.shortcuts.inhibitors.iter().any(|i| i.wl_surface() == surface)
                || self.shortcuts.grabs.iter().any(|(grab, s)| grab.is_alive() && s == surface)
        };
        if self.lock.locked || (self.shortcuts.inhibitors.is_empty() && self.shortcuts.grabs.is_empty()) {
            return None;
        }
        let focus = self.seat.get_keyboard()?.current_focus()?.wl_surface()?.into_owned();
        let menu = self.popups.find_popup(&focus);
        let surface = menu.and_then(|menu| find_popup_root_surface(&menu).ok()).unwrap_or(focus);
        let window = self.window_of(&surface).filter(|_| wants(&surface))?;
        Some((window, self.shortcuts.allowed(window)))
    }

    /// Super+Escape: takes the keys away from the window, or gives them back to it.
    pub fn toggle_shortcuts(&mut self) {
        if let Some((window, has_them)) = self.shortcuts_wanted() {
            tracing::info!(allowed = !has_them, "Super+Escape: whether the window gets ri3's keys");
            self.shortcuts.decide(window, !has_them);
            self.save_soon();
        }
    }

    /// Tells apps whether they get all keys while they have the focus. Runs after every dispatch: windows may ask
    /// before they are managed, and rules decide about them then.
    pub fn update_shortcuts(&mut self) {
        self.shortcuts.grabs.retain(|(grab, surface)| grab.is_alive() && surface.is_alive());
        for inhibitor in &self.shortcuts.inhibitors {
            let granted = self.window_of(inhibitor.wl_surface()).is_some_and(|window| self.shortcuts.allowed(window));
            if granted != inhibitor.is_active() {
                if granted {
                    inhibitor.activate();
                } else {
                    inhibitor.inactivate();
                }
            }
        }
    }
}
