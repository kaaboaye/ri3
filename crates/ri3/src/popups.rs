//! Popup menus: where they go on the screen, and the input grab of the ones that ask for it (`xdg_popup.grab`).
//!
//! While a menu holds the grab, keys go to the topmost popup and the pointer only reaches its client. A press
//! anywhere else closes the menu and does nothing more, like with the pointer grabs of X11 menus, and so does a
//! change of the focused window (a workspace switch by a binding, for instance). Afterwards the keyboard returns
//! to where it belongs.

use smithay::backend::input::InputTime;
use smithay::desktop::{
    PopupGrab, PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
    WindowSurfaceType, find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
};
use smithay::input::pointer::Focus;
use smithay::output::Output;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Serial};
use smithay::wayland::shell::xdg::PopupSurface;

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;

/// The menu that holds the input, if one does.
#[derive(Default)]
pub struct OpenMenu(Option<PopupGrab<Ri3>>);

impl Ri3 {
    /// Gives a popup the grab it asked for, or closes it when something else holds the input.
    pub fn grab_popup(&mut self, popup: PopupSurface, serial: Serial) {
        let kind = PopupKind::Xdg(popup);
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        let (keyboard, pointer) = (self.seat.get_keyboard().unwrap(), self.seat.get_pointer().unwrap());
        let target = KeyboardFocusTarget::Surface(root.clone());
        let Ok(grab) = self.popups.grab_popup(target, kind.clone(), &self.seat, serial) else { return };
        let previous = grab.previous_serial().unwrap_or(serial);
        let ours = |has_grab: &dyn Fn(Serial) -> bool| has_grab(serial) || has_grab(previous);
        let busy = (keyboard.is_grabbed() && !ours(&|s| keyboard.has_grab(s)))
            || (pointer.is_grabbed() && !ours(&|s| pointer.has_grab(s)));
        if self.lock.locked || self.mouse_dragging() || self.screencast.picker.is_some() || busy {
            let _ = PopupManager::dismiss_popup(&root, &kind);
            return;
        }
        // The pointer first: replacing the parent menu's pointer grab also ends its keyboard grab.
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        self.popup_grab.0 = Some(grab);
    }

    /// Closes the menus that hold the input.
    pub fn dismiss_popups(&mut self) {
        if let Some(grab) = &mut self.popup_grab.0 {
            grab.ungrab(PopupUngrabStrategy::All);
            self.finish_popup_grab();
        }
    }

    /// Gives the input back once the last grabbing popup is gone. Runs after every dispatch.
    pub fn finish_popup_grab(&mut self) {
        let Some(grab) = self.popup_grab.0.take_if(|g| g.has_ended()) else { return };
        let (keyboard, pointer) = (self.seat.get_keyboard().unwrap(), self.seat.get_pointer().unwrap());
        let held = |has_grab: &dyn Fn(Serial) -> bool| {
            has_grab(grab.serial()) || grab.previous_serial().is_some_and(has_grab)
        };
        if held(&|s| pointer.has_grab(s)) {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        }
        if held(&|s| keyboard.has_grab(s)) {
            keyboard.unset_grab(self);
        }
        // Ending the grab leaves the keyboard with the menu's parent, which may be a bar.
        self.windows.keyboard_focus = None;
        self.update_keyboard_focus();
        if self.windows.keyboard_focus.is_none() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
        self.refresh_pointer_focus();
    }

    /// Whether `location` is outside of the client whose menu holds the input. `None` if no menu does.
    pub fn outside_popup_grab(&self, location: Point<f64, Logical>) -> Option<bool> {
        let popup = self.popup_grab.0.as_ref()?.current_grab()?;
        let client = match &popup {
            KeyboardFocusTarget::Surface(s) => s.client(),
            KeyboardFocusTarget::X11(_) => None,
        };
        Some(self.surface_under(location).is_none_or(|(s, _)| s.client() != client))
    }

    /// Moves a popup so that it fits on the output its window or layer surface is on.
    pub fn unconstrain_popup(&self, popup: &PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        let Some((output, origin)) = self.popup_root(&root) else { return };
        let Some(mut target) = self.space.output_geometry(&output) else { return };
        // The output in the coordinates of the popup's parent.
        target.loc -= origin;
        target.loc -= get_popup_toplevel_coords(&kind);
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }

    /// The output of the window or layer surface `root`, and where its popups' coordinates start.
    pub fn popup_root(&self, root: &WlSurface) -> Option<(Output, Point<i32, Logical>)> {
        if let Some(window) = self.space.elements().find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == root)) {
            let output = self.space.outputs_for_element(window).into_iter().next()?;
            return Some((output, self.space.element_geometry(window)?.loc));
        }
        self.space.outputs().find_map(|output| {
            let map = layer_map_for_output(output);
            let layer = map.layer_for_surface(root, WindowSurfaceType::TOPLEVEL)?;
            let on_output: Rectangle<i32, Logical> = map.layer_geometry(layer)?;
            Some((output.clone(), self.space.output_geometry(output)?.loc + on_output.loc))
        })
    }

    /// The output whose scale a surface that belongs to no managed window is drawn at: the one of the layer
    /// surface or window it is (a popup) of.
    pub fn output_of_surface(&self, surface: &WlSurface) -> Option<Output> {
        let root = match self.popups.find_popup(surface) {
            Some(popup) => find_popup_root_surface(&popup).ok()?,
            None => surface.clone(),
        };
        let window = self.windows.find_by_surface(&root).and_then(|w| crate::windows::Windows::id_of(&w));
        match window.and_then(|id| self.tree.find_window(id)) {
            Some(con) => self.output_of_con(con),
            None => self
                .space
                .outputs()
                .find(|o| layer_map_for_output(o).layer_for_surface(&root, WindowSurfaceType::TOPLEVEL).is_some())
                .cloned(),
        }
    }
}
