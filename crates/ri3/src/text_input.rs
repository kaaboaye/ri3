//! Text fields (`text-input-v3`): apps say which field has the text cursor, where that is and what is around it, and
//! the input method writes into it (see [`crate::input_method`]).
//!
//! smithay has this too, but loses text: when what the input method writes crosses a message of the app, it tells the
//! app so in a way that makes some (foot) drop the text. Here text goes out at the end of an event loop iteration,
//! when everything the apps said until then is read, and always counts as an answer to that.
//!
//! Apps only hear of it while there is an input method, like in other compositors. In an agent session the agent is one
//! (see `crate::agent::typing`).

use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

#[derive(Default)]
pub struct TextFields {
    fields: Vec<Field>,
    /// The surface with the keyboard, as its app was told with `enter`.
    focus: Option<WlSurface>,
    /// The field the user writes in.
    active: Option<ZwpTextInputV3>,
    /// Content hint and purpose of the active field, when reported by the app.
    active_content: Option<(ContentHint, ContentPurpose)>,
}

/// Snapshot of the currently active text-input field and its reported content type.
///
/// Compared at dispatch boundaries (`agent::typing::sync_focus_serial`) so routine per-keystroke
/// `Disable` -> `Enable` resets with identical `(field, hint, purpose)` within a single flush do not
/// trigger false aborts, while real blur, field-type changes (e.g. `Password` -> `Normal` or `Url`),
/// destruction, or surface changes immediately bump `focus_serial` and abort guarded typing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextFieldFocus {
    active: Option<ZwpTextInputV3>,
    content: Option<(ContentHint, ContentPurpose)>,
}

struct Field {
    object: ZwpTextInputV3,
    /// How often the app committed: events name the last one they know of.
    commits: u32,
    pending: Change,
}

/// What an app says about a field with one commit.
#[derive(Default)]
pub struct Change {
    enable: Option<bool>,
    /// Text around the cursor, with the positions of the cursor and the other end of the selection in bytes.
    pub surrounding: Option<(String, u32, u32)>,
    pub cause: Option<ChangeCause>,
    pub content: Option<(ContentHint, ContentPurpose)>,
    /// Where the text cursor is on the surface.
    pub cursor: Option<Rectangle<i32, Logical>>,
}

/// What an input method writes with one commit.
#[derive(Default)]
pub struct Text {
    /// Not final yet, with the range to mark as its cursor.
    pub preedit: Option<(String, i32, i32)>,
    pub commit: Option<String>,
    /// Bytes to delete before and after the cursor.
    pub delete: Option<(u32, u32)>,
}

impl TextFields {
    /// The surface with the field the user writes in.
    pub fn surface(&self) -> Option<&WlSurface> {
        self.focus.as_ref().filter(|surface| self.active.is_some() && surface.is_alive())
    }

    /// The fields of the app with the keyboard.
    fn focused(&self) -> impl Iterator<Item = (&ZwpTextInputV3, &WlSurface)> {
        let surface = self.focus.as_ref().filter(|surface| surface.is_alive());
        let of = |surface: &WlSurface, field: &Field| field.object.id().same_client_as(&surface.id());
        self.fields.iter().filter_map(move |f| Some((&f.object, surface.filter(|s| of(s, f))?)))
    }

    /// Whether the app with the keyboard has text fields, which it enables once the text cursor is in one.
    pub fn focused_app_has_fields(&self) -> bool {
        self.focused().next().is_some()
    }

    /// Whether the keyboard is with an X11 window, whose app does not speak text-input itself.
    pub fn surface_client_is_xwayland(&self) -> bool {
        let client = self.focus.as_ref().and_then(|surface| surface.client());
        client.is_some_and(|client| client.get_data::<smithay::xwayland::XWaylandClientData>().is_some())
    }

    /// Snapshot of the active text-input field and its reported `(ContentHint, ContentPurpose)`.
    pub fn focus_state(&self) -> TextFieldFocus {
        let alive = self.focus.as_ref().is_some_and(WlSurface::is_alive);
        TextFieldFocus {
            active: alive.then(|| self.active.clone()).flatten(),
            content: if alive && self.active.is_some() { self.active_content } else { None },
        }
    }

    /// How often the app committed the active field: it answers what it was written that way.
    pub fn active_commits(&self) -> Option<u32> {
        self.fields.iter().find(|f| Some(&f.object) == self.active.as_ref()).map(|f| f.commits)
    }

    /// Writes into the active field.
    pub fn write(&self, text: Text) {
        let Some(field) = self.fields.iter().find(|f| Some(&f.object) == self.active.as_ref()) else { return };
        if let Some((text, begin, end)) = text.preedit {
            field.object.preedit_string(Some(text), begin, end);
        }
        if let Some((before, after)) = text.delete {
            field.object.delete_surrounding_text(before, after);
        }
        if let Some(text) = text.commit {
            field.object.commit_string(Some(text));
        }
        field.object.done(field.commits);
    }
}

impl Ri3 {
    /// Tells apps whether their text fields are in use: those of the surface with the keyboard, while there is an input
    /// method and not behind the lock screen, whose password is none of its business. Runs after every dispatch.
    pub fn update_text_focus(&mut self) {
        let focus = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus())
            .filter(|_| (self.input_method.is_connected() || self.agent_name.is_some()) && !self.lock.locked)
            .and_then(|target| target.wl_surface().map(|surface| surface.into_owned()))
            .filter(|surface| !self.is_focus_withheld(surface));
        if focus == self.text_fields.focus {
            return;
        }
        for (field, surface) in self.text_fields.focused() {
            field.leave(surface);
        }
        if self.text_fields.active.take().is_some() {
            self.input_method.deactivate();
        }
        self.text_fields.active_content = None;
        self.text_fields.focus = focus;
        for (field, surface) in self.text_fields.focused() {
            field.enter(surface);
        }
    }

    fn text_field_changed(&mut self, field: &ZwpTextInputV3, change: Change) {
        let fields = &mut self.text_fields;
        if !fields.focused().any(|(focused, _)| focused == field) {
            return;
        }
        let is_active = fields.active.as_ref() == Some(field);
        // Only agent sessions bind typing to the kind of field (see `crate::agent::typing`).
        if self.agent_name.is_some() {
            match change.enable {
                Some(true) if is_active || fields.active.is_none() => fields.active_content = change.content,
                Some(false) if is_active => fields.active_content = None,
                None if is_active && change.content.is_some() => fields.active_content = change.content,
                _ => {}
            }
        }
        let had_text_activity = self.agent_name.is_some() && (change.surrounding.is_some() || change.cursor.is_some());
        match change.enable {
            // One at a time: the app has to switch the other one off first.
            Some(true) if is_active || fields.active.is_none() => {
                fields.active = Some(field.clone());
                self.input_method.activate(change);
            }
            Some(false) if is_active => {
                fields.active = None;
                self.input_method.deactivate();
            }
            None if is_active => self.input_method.tell(change),
            _ => {}
        }
        if had_text_activity {
            self.agent_text_activity();
        }
    }
}

// ----- protocol -----

const VERSION: u32 = 1;

pub struct TextInputGlobal;
pub struct TextInputManagerData;
pub struct TextFieldData;

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, ZwpTextInputManagerV3, _>(VERSION, TextInputGlobal);
}

impl GlobalDispatch2<ZwpTextInputManagerV3, Ri3> for TextInputGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV3>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, TextInputManagerData);
    }
}

impl Dispatch2<ZwpTextInputManagerV3, Ri3> for TextInputManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _manager: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            let object = data_init.init(id, TextFieldData);
            state.text_fields.fields.push(Field { object: object.clone(), commits: 0, pending: Change::default() });
            if let Some((_, surface)) = state.text_fields.focused().find(|(field, _)| **field == object) {
                object.enter(surface);
            }
        }
    }
}

impl Dispatch2<ZwpTextInputV3, Ri3> for TextFieldData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        object: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        use zwp_text_input_v3::Request;
        let Some(field) = state.text_fields.fields.iter_mut().find(|f| f.object == *object) else { return };
        let pending = &mut field.pending;
        match request {
            // Both start from scratch.
            Request::Enable => *pending = Change { enable: Some(true), ..Change::default() },
            Request::Disable => *pending = Change { enable: Some(false), ..Change::default() },
            Request::SetSurroundingText { text, cursor, anchor } => {
                pending.surrounding = Some((text, cursor.max(0) as u32, anchor.max(0) as u32));
            }
            Request::SetTextChangeCause { cause } => pending.cause = Some(cause.into_result().unwrap_or(ChangeCause::Other)),
            Request::SetContentType { hint, purpose } => {
                let hint = ContentHint::from_bits_truncate(u32::from(hint));
                pending.content = Some((hint, purpose.into_result().unwrap_or(ContentPurpose::Normal)));
            }
            Request::SetCursorRectangle { x, y, width, height } => {
                pending.cursor = Some(Rectangle::new((x, y).into(), (width.max(0), height.max(0)).into()));
            }
            Request::Commit => {
                field.commits = field.commits.wrapping_add(1);
                let change = std::mem::take(pending);
                state.text_field_changed(object, change);
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, object: &ZwpTextInputV3) {
        state.text_fields.fields.retain(|f| f.object != *object);
        if state.text_fields.active.take_if(|active| active == object).is_some() {
            state.text_fields.active_content = None;
            state.input_method.deactivate();
        }
    }
}
