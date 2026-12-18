//! Input methods (`input-method-v2`): fcitx5 and ibus, emoji pickers, dictation. They write into the text field that
//! has the keyboard (see [`crate::text_input`], also for why this is not smithay's).
//!
//! - One at a time: a second one is told that it is not needed.
//! - What it wrote for a field the user has left since is dropped, not written into the next one.
//! - Its popup, with the candidates, goes below the text cursor, or above it where there is no room, in front of
//!   everything.
//! - It may take the keyboard, and gets it while the user is in a text field. ri3's key bindings come first. Keys it
//!   does not want come back through a virtual keyboard and go to the app, not around in circles.
//!
//! Agent sessions have none, for the same reason as they have no virtual keyboards: what happens there goes through the
//! agent's actions, which stop while the user is in control.

use smithay::backend::input::{InputTime, KeyState};
use smithay::desktop::PopupManager;
use smithay::desktop::utils::{bbox_from_surface_tree, under_from_surface_tree, with_surfaces_surface_tree};
use smithay::desktop::{WindowSurfaceType, find_popup_root_surface};
use smithay::input::keyboard::{KeyboardTarget, Keycode, KeymapFile, KeymapFileId, ModifiersState, SerializedMods};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER, Size};
use smithay::wayland::compositor::{get_role, give_role};
use smithay::wayland::virtual_keyboard::VirtualKeyboardDevice;
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;
use crate::text_input::{Change, Text};

const POPUP_ROLE: &str = "zwp_input_popup_surface_v2";

/// The user's input method, if one is connected.
#[derive(Default)]
pub struct InputMethod(Option<Connected>);

struct Connected {
    object: ZwpInputMethodV2,
    /// How many `done` events it got: its commits name the last one it knows of.
    done: u32,
    /// The `done` that told it of the field the user is in now.
    active_since: Option<u32>,
    pending: Text,
    /// What it wrote, to be passed on at the end of the event loop iteration.
    written: Vec<Text>,
    /// Where the text cursor is on its surface, if the app said so.
    cursor: Option<Rectangle<i32, Logical>>,
    popups: Vec<Popup>,
    grab: Option<Grab>,
}

struct Popup {
    object: ZwpInputPopupSurfaceV2,
    surface: WlSurface,
    /// Global position, while it is shown.
    position: Option<Point<i32, Logical>>,
    /// The text cursor relative to the popup, as it was told.
    cursor: Option<Rectangle<i32, Logical>>,
}

/// The input method's hold on the keyboard.
struct Grab {
    object: ZwpInputMethodKeyboardGrabV2,
    keymap: KeymapFileId,
    /// Keys whose press it got: it gets their release as well.
    keys: Vec<Keycode>,
}

impl InputMethod {
    pub fn is_connected(&self) -> bool {
        self.0.is_some()
    }

    /// The user is in another text field.
    pub fn activate(&mut self, change: Change) {
        let Some(input_method) = &mut self.0 else { return };
        input_method.object.activate();
        input_method.cursor = None;
        input_method.active_since = Some(input_method.done.wrapping_add(1));
        self.tell(change);
    }

    /// Something about the text field changed.
    pub fn tell(&mut self, change: Change) {
        let Some(input_method) = &mut self.0 else { return };
        let object = &input_method.object;
        if let Some((text, cursor, anchor)) = change.surrounding {
            object.surrounding_text(text, cursor, anchor);
        }
        if let Some(cause) = change.cause {
            object.text_change_cause(cause);
        }
        if let Some((hint, purpose)) = change.content {
            object.content_type(hint, purpose);
        }
        input_method.cursor = change.cursor.or(input_method.cursor);
        input_method.done();
    }

    /// The user left the text field.
    pub fn deactivate(&mut self) {
        let Some(input_method) = &mut self.0 else { return };
        input_method.active_since = None;
        input_method.written.clear();
        input_method.object.deactivate();
        input_method.done();
    }

    /// Its popups on the screen with their global positions.
    pub fn popups(&self) -> impl Iterator<Item = (&WlSurface, Point<i32, Logical>)> {
        let shown = |p: &'_ Popup| p.surface.is_alive().then_some(p.position).flatten();
        self.0.iter().flat_map(|im| &im.popups).filter_map(move |p| Some((&p.surface, shown(p)?)))
    }

    /// The popup at `pos` and where its surface starts.
    pub fn popup_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let mut popups = self.popups();
        popups.find_map(|(surface, at)| under_from_surface_tree(surface, pos, at, WindowSurfaceType::ALL)).map(|(s, p)| (s, p.to_f64()))
    }
}

impl Connected {
    fn done(&mut self) {
        self.object.done();
        self.done = self.done.wrapping_add(1);
    }

    /// The text for the active field, not for one before it.
    fn committed(&mut self, serial: u32) {
        let text = std::mem::take(&mut self.pending);
        if self.active_since.is_some_and(|since| serial >= since) {
            self.written.push(text);
        }
    }
}

impl Grab {
    fn send_keymap(&mut self, keymap: &KeymapFile) {
        let sent = keymap.with_fd(false, |fd, size| self.object.keymap(KeymapFormat::XkbV1, fd, size as u32));
        if let Err(err) = sent {
            tracing::warn!(%err, "cannot give the input method the keymap");
        }
        self.keymap = keymap.id();
    }

    fn send_modifiers(&self, modifiers: ModifiersState) {
        let SerializedMods { depressed, latched, locked, layout_effective } = modifiers.serialized;
        self.object.modifiers(SERIAL_COUNTER.next_serial().into(), depressed, latched, locked, layout_effective);
    }
}

/// Where a popup goes: below the text cursor, above it if that is off the screen, and never over an edge.
fn place(cursor: Rectangle<i32, Logical>, popup: Size<i32, Logical>, screen: Rectangle<i32, Logical>) -> Point<i32, Logical> {
    let (below, above) = (cursor.loc.y + cursor.size.h, cursor.loc.y - popup.h);
    let (right, bottom) = (screen.loc.x + screen.size.w, screen.loc.y + screen.size.h);
    let y = if below + popup.h <= bottom || above < screen.loc.y { below } else { above };
    (cursor.loc.x.min(right - popup.w).max(screen.loc.x), y.min(bottom - popup.h).max(screen.loc.y)).into()
}

impl Ri3 {
    /// Runs after every dispatch: passes on what the input method wrote and keeps its popups at the text cursor.
    pub fn update_input_method(&mut self) {
        if !self.input_method.is_connected() && self.agent_name.is_none() && self.text_fields.surface().is_none() {
            return;
        }
        self.update_text_focus();
        if self.pass_on_text() {
            // Drawing may come first otherwise, and the app has more time to say something this does not answer.
            let _ = self.display_handle.flush_clients();
        }
        if self.input_method.0.is_none() {
            return;
        }
        let field = self.text_fields.surface().and_then(|surface| self.surface_on_screen(surface));
        let Some(input_method) = &mut self.input_method.0 else { return };
        for popup in &mut input_method.popups {
            let area = bbox_from_surface_tree(&popup.surface, (0, 0));
            let shown = field.filter(|_| input_method.active_since.is_some() && !area.is_empty());
            let cursor = shown.map(|(surface, _)| {
                let on_surface = input_method.cursor.unwrap_or(Rectangle::from_size(surface.size));
                Rectangle::new(surface.loc + on_surface.loc, on_surface.size)
            });
            let position = shown.zip(cursor).map(|((_, screen), cursor)| place(cursor, area.size, screen));
            if position != popup.position {
                popup.position = position;
                self.needs_redraw = true;
            }
            match cursor.zip(position).map(|(cursor, position)| Rectangle::new(cursor.loc - position, cursor.size)) {
                Some(cursor) if popup.cursor != Some(cursor) => {
                    popup.object.text_input_rectangle(cursor.loc.x, cursor.loc.y, cursor.size.w, cursor.size.h);
                    popup.cursor = Some(cursor);
                }
                Some(_) => {}
                None => {
                    for output in self.space.outputs() {
                        with_surfaces_surface_tree(&popup.surface, |surface, _| output.leave(surface));
                    }
                }
            }
        }
    }

    /// Writes what the input method wrote into the text field. Returns whether there was anything.
    fn pass_on_text(&mut self) -> bool {
        let Some(input_method) = &mut self.input_method.0 else { return false };
        let any = !input_method.written.is_empty();
        for text in input_method.written.drain(..) {
            self.text_fields.write(text);
        }
        any
    }

    /// The area of a surface that can have the keyboard and of the screen it is on, in global coordinates.
    fn surface_on_screen(&self, surface: &WlSurface) -> Option<(Rectangle<i32, Logical>, Rectangle<i32, Logical>)> {
        let popup = self.popups.find_popup(surface);
        let root = popup.as_ref().map_or(Some(surface.clone()), |popup| find_popup_root_surface(popup).ok())?;
        let (output, origin) = self.popup_root(&root)?;
        // `origin` is where the window is without its shadow.
        let start = match popup {
            Some(_) => {
                let (popup, offset) = PopupManager::popups_for_surface(&root).find(|(p, _)| p.wl_surface() == surface)?;
                origin + offset - popup.geometry().loc
            }
            None => origin - self.windows.find_by_surface(&root).map(|w| w.geometry().loc).unwrap_or_default(),
        };
        let size = bbox_from_surface_tree(surface, (0, 0)).size;
        Some((Rectangle::new(start, size), self.space.output_geometry(&output)?))
    }

    // ----- the keyboard -----

    /// Gives the input method a key, if it holds the keyboard and the user is in a text field.
    pub fn input_method_takes_key(&mut self, keycode: Keycode, state: KeyState, time: InputTime, mods_changed: bool) -> bool {
        let Some(input_method) = &mut self.input_method.0 else { return false };
        let Some(grab) = &mut input_method.grab else { return false };
        let active = input_method.active_since.is_some();
        let held = grab.keys.iter().position(|key| *key == keycode);
        let takes = match state {
            KeyState::Pressed => active,
            KeyState::Released => held.is_some(),
        };
        let keyboard = self.seat.get_keyboard().unwrap();
        let keymap = keyboard.keymap_file();
        let new_keymap = (takes || active) && keymap.id() != grab.keymap;
        if new_keymap {
            grab.send_keymap(&keymap);
            grab.send_modifiers(keyboard.modifier_state());
        }
        if takes {
            match held {
                Some(i) if state == KeyState::Released => drop(grab.keys.swap_remove(i)),
                None => grab.keys.push(keycode),
                _ => {}
            }
            let serial = SERIAL_COUNTER.next_serial();
            grab.object.key(serial.into(), time.millis(), keycode.raw() - 8, state.into());
        }
        if (takes || active) && mods_changed && !new_keymap {
            grab.send_modifiers(keyboard.modifier_state());
        }
        takes
    }

    /// Whether `device` belongs to the input method that holds the keyboard.
    pub fn is_input_methods_keyboard(&self, device: &VirtualKeyboardDevice) -> bool {
        let holder = self.input_method.0.as_ref().filter(|im| im.grab.is_some()).and_then(|im| im.object.client());
        holder.is_some() && holder == device.client()
    }

    /// A key the input method does not want: the app gets it. Bindings had their chance before the input method.
    pub fn key_from_input_method(&mut self, device: &VirtualKeyboardDevice, keycode: Keycode, state: KeyState, time: InputTime) {
        // What it wrote before comes first.
        self.pass_on_text();
        let keyboard = self.seat.get_keyboard().unwrap();
        // Usually it is the key the user pressed, with the keymap ri3 gave the input method.
        if device.keymap().is_some_and(|keymap| keymap.id() != keyboard.keymap_file().id()) {
            self.use_virtual_keyboard(device);
        }
        keyboard.input_forward(self, keycode, state, SERIAL_COUNTER.next_serial(), time, false);
    }

    /// The modifiers for the keys it passes on. The seat's own stay what the user holds.
    pub fn modifiers_from_input_method(&mut self, serialized: SerializedMods) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let Some(focus) = keyboard.current_focus() else { return };
        let modifiers = ModifiersState { serialized, ..keyboard.modifier_state() };
        KeyboardTarget::modifiers(&focus, &self.seat.clone(), self, modifiers, SERIAL_COUNTER.next_serial());
    }
}

// ----- protocol -----

const VERSION: u32 = 1;

pub struct InputMethodGlobal;
pub struct InputMethodManagerData;
pub struct InputMethodData;
pub struct PopupData;
pub struct GrabData;

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, ZwpInputMethodManagerV2, _>(VERSION, InputMethodGlobal);
}

impl GlobalDispatch2<ZwpInputMethodManagerV2, Ri3> for InputMethodGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpInputMethodManagerV2>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, InputMethodManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Input)
    }
}

impl Dispatch2<ZwpInputMethodManagerV2, Ri3> for InputMethodManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _manager: &ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwp_input_method_manager_v2::Request::GetInputMethod { input_method, .. } = request {
            let object = data_init.init(input_method, InputMethodData);
            if state.input_method.is_connected() {
                return object.unavailable();
            }
            state.input_method.0 = Some(Connected {
                object,
                done: 0,
                active_since: None,
                pending: Text::default(),
                written: Vec::new(),
                cursor: None,
                popups: Vec::new(),
                grab: None,
            });
        }
    }
}

impl Dispatch2<ZwpInputMethodV2, Ri3> for InputMethodData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        object: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        use zwp_input_method_v2::Request;
        // One that is not needed can ask for what it wants, nothing comes of it.
        let mut connected = state.input_method.0.as_mut().filter(|im| im.object == *object);
        match request {
            Request::GetInputPopupSurface { id, surface } => {
                let popup = data_init.init(id, PopupData);
                if give_role(&surface, POPUP_ROLE).is_err() && get_role(&surface) != Some(POPUP_ROLE) {
                    // The protocol asks for an error but names none.
                    return object.post_error(0u32, "the surface has another role");
                }
                if let Some(input_method) = connected {
                    input_method.popups.push(Popup { object: popup, surface, position: None, cursor: None });
                }
            }
            Request::GrabKeyboard { keyboard: id } => {
                let grab = data_init.init(id, GrabData);
                let Some(input_method) = connected else { return };
                let keyboard = state.seat.get_keyboard().unwrap();
                let (rate, delay) = keyboard.repeat_info();
                grab.repeat_info(rate, delay);
                let keymap = keyboard.keymap_file();
                let mut grab = Grab { object: grab, keymap: keymap.id(), keys: Vec::new() };
                grab.send_keymap(&keymap);
                grab.send_modifiers(keyboard.modifier_state());
                input_method.grab = Some(grab);
            }
            request => {
                let Some(input_method) = connected.as_mut() else { return };
                match request {
                    Request::CommitString { text } => input_method.pending.commit = Some(text),
                    Request::SetPreeditString { text, cursor_begin, cursor_end } => {
                        input_method.pending.preedit = Some((text, cursor_begin, cursor_end));
                    }
                    Request::DeleteSurroundingText { before_length, after_length } => {
                        input_method.pending.delete = Some((before_length, after_length));
                    }
                    Request::Commit { serial } => input_method.committed(serial),
                    _ => {}
                }
            }
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, object: &ZwpInputMethodV2) {
        if let Some(input_method) = state.input_method.0.take_if(|im| im.object == *object) {
            state.needs_redraw = true;
            if input_method.grab.is_some() {
                state.input_method_let_go();
            }
        }
    }
}

impl Dispatch2<ZwpInputPopupSurfaceV2, Ri3> for PopupData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        _object: &ZwpInputPopupSurfaceV2,
        _request: <ZwpInputPopupSurfaceV2 as Resource>::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, object: &ZwpInputPopupSurfaceV2) {
        if let Some(input_method) = &mut state.input_method.0 {
            input_method.popups.retain(|popup| popup.object != *object);
            state.needs_redraw = true;
        }
    }
}

impl Dispatch2<ZwpInputMethodKeyboardGrabV2, Ri3> for GrabData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        _object: &ZwpInputMethodKeyboardGrabV2,
        _request: <ZwpInputMethodKeyboardGrabV2 as Resource>::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, object: &ZwpInputMethodKeyboardGrabV2) {
        let grab = state.input_method.0.as_mut().and_then(|im| im.grab.take_if(|grab| grab.object == *object));
        if grab.is_some() {
            state.input_method_let_go();
        }
    }
}

impl Ri3 {
    /// The app only heard of modifiers what the input method passed on.
    fn input_method_let_go(&mut self) {
        self.seat.get_keyboard().unwrap().advertise_modifier_state(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popups_stay_at_the_cursor_and_on_the_screen() {
        let screen = Rectangle::new((100, 0).into(), (1000, 700).into());
        let at = |x, y| {
            let p = place(Rectangle::new((x, y).into(), (2, 20).into()), (200, 80).into(), screen);
            (p.x, p.y)
        };
        assert_eq!(at(300, 300), (300, 320), "below");
        assert_eq!(at(300, 600), (300, 620), "just fits");
        assert_eq!(at(300, 601), (300, 521), "above");
        assert_eq!(at(1050, 300), (900, 320), "at the right edge");
        assert_eq!(at(50, 300), (100, 320), "at the left edge");
        let window = Rectangle::new((200, 0).into(), (500, 700).into());
        let p = place(window, (200, 80).into(), screen);
        assert_eq!((p.x, p.y), (200, 620), "in the corner of a window that does not say where its cursor is");
    }
}
