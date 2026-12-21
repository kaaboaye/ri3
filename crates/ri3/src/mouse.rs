//! The pointer like in i3: mouse bindings (`bindsym button1..9` with `--whole-window`, `--border`,
//! `--exclude-titlebar`, `--release`), clicks on titlebars and tabs, scrolling on tabs, `floating_modifier`
//! drags (move with the left button, resize with the right one), resizing by dragging borders, `tiling_drag`
//! with its drop targets and `swap_modifier`, and `focus_follows_mouse`. The decisions are the tree's
//! (`ri3_tree::mouse`, ported from i3's click.c, tiling_drag.c, resize.c and floating.c); this module feeds
//! it pointer events and runs drags.
//!
//! What i3 sees of a click follows X11: titlebars, tabs and borders are i3's own windows and every button
//! there reaches it; inside a client only buttons 1-3 and buttons with a `--whole-window` binding do (i3
//! grabs those), everything else goes straight to the client. Layer surfaces (bars, launchers), popup menus
//! and X11 override-redirect windows get their clicks directly, and so does the lock screen.

use ri3_config::config::{Binding, Modifiers};
use ri3_tree::con::Orientation;
use ri3_tree::mouse::{BindingScope, Click, ClickDest, ClickInput, ClickOutcome, Corner, DropTarget};
use ri3_tree::{ConId, Owner, Rect};
use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::layer_map_for_output;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorIcon, CursorImageStatus, MotionEvent, PointerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::{RectangleKind, SurfaceAttributes, get_children, get_parent, with_states};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::shell::wlr_layer::Layer;

use crate::protocols::ActiveConstraint;
use crate::app_shortcuts::Input;
use crate::state::Ri3;

/// i3 starts a drag with the threshold only after the pointer moved this far (logical pixels).
const DRAG_THRESHOLD: f64 = 15.0;
/// Scroll distance that counts as one wheel click for touchpads and other continuous sources.
const SCROLL_STEP: f64 = 15.0;
/// Maximum smooth scroll distance accepted per axis in a single frame.
pub const MAX_SCROLL_DELTA: f64 = 500.0;
/// Maximum discrete wheel clicks processed per axis in a single frame.
pub const MAX_WHEEL_CLICKS_PER_FRAME: i32 = 20;
/// Maximum v120 scroll units accepted per axis in a single frame.
pub const MAX_SCROLL_V120: i32 = MAX_WHEEL_CLICKS_PER_FRAME * 120;

pub struct Mouse {
    drag: Option<Drag>,
    /// Buttons (evdev codes) whose press ri3 took: their release does not reach the client either.
    consumed: Vec<u32>,
    /// `--release` bindings armed by a press, run on that button's release even if modifiers changed meanwhile.
    armed: Vec<(u32, Binding, Option<ConId>)>,
    /// What focus-follows-mouse last saw under the pointer (`None` until the pointer first moved).
    hover: Option<Option<ConId>>,
    /// Where `hover` stays what it is while the layout does: the pointer moving in there needs no look at the tree.
    /// Valid for `hover_changes` (see [`crate::layout::Layouts::changes`]).
    hover_rect: Option<Rect>,
    hover_changes: u64,
    /// Where the surface under the pointer stays the same, see [`UnderPointer`].
    under: Option<UnderPointer>,
    /// The output the pointer was last on, while [`Ri3::output_gen`] is the first.
    output_rect: Option<(u64, Rectangle<f64, Logical>)>,
    /// Continuous scrolling not yet turned into wheel clicks, per axis.
    scroll: [f64; 2],
    /// Global pointer cursor image (kept separate from stylus tool cursors).
    pointer_cursor: CursorImageStatus,
    /// Local pointer buttons currently pressed (excluding RemoteDesktop portal injection).
    local_buttons: Vec<u32>,
}

impl Default for Mouse {
    fn default() -> Self {
        Self {
            drag: None,
            consumed: Vec::new(),
            armed: Vec::new(),
            hover: None,
            hover_rect: None,
            hover_changes: 0,
            under: None,
            output_rect: None,
            scroll: [0.0; 2],
            pointer_cursor: CursorImageStatus::default_named(),
            local_buttons: Vec::new(),
        }
    }
}

impl Mouse {
    /// Whether any local pointer button or compositor drag/consumed/armed `--release` button is currently held.
    pub fn has_held_buttons(&self) -> bool {
        self.drag.is_some() || !self.consumed.is_empty() || !self.armed.is_empty() || !self.local_buttons.is_empty()
    }
}

/// The surface the pointer was found over, and the part of it where it stays that surface: inside a window's surface
/// that has no subsurfaces, where nothing is in front of it (another window, a layer surface above the windows). While
/// the layout on screen, the surfaces and the outputs stay as they are, a motion in there needs no look at the windows
/// and layer surfaces ([`Ri3::surface_under`] goes through every window from the top, and their surface trees): a
/// third of what a motion within a window cost.
struct UnderPointer {
    /// [`crate::layout::Layouts::changes`], [`Ri3::surface_gen`] and [`Ri3::output_gen`] when it was found.
    layout_changes: u64,
    surface_gen: u64,
    output_gen: u64,
    rect: Rectangle<f64, Logical>,
    surface: WlSurface,
    origin: Point<f64, Logical>,
}

struct Drag {
    kind: DragKind,
    /// The evdev code of the button holding the drag.
    button: u32,
    start: Point<f64, Logical>,
    /// Whether the pointer moved far enough (always true for drags without threshold).
    started: bool,
}

enum DragKind {
    FloatingMove { con: ConId, rect: Rect },
    FloatingResize { con: ConId, rect: Rect, corner: Corner, proportional: bool },
    /// Dragging the boundary between two tiling containers; applied on release, like i3.
    TilingResize { first: ConId, second: ConId, orientation: Orientation, initial: i32, position: i32 },
    /// Moving a tiling container to a drop target.
    TilingDrag { con: ConId, swap: bool, drop: Option<DropTarget> },
}

enum Routed {
    /// The client under the pointer gets the event.
    Forward,
    /// ri3 took it.
    Taken,
}

/// X11 button numbers, which i3's bindings use, for evdev button codes.
fn i3_button(code: u32) -> u32 {
    match code {
        0x110 => 1,         // BTN_LEFT
        0x112 => 2,         // BTN_MIDDLE
        0x111 => 3,         // BTN_RIGHT
        0x113 | 0x116 => 8, // BTN_SIDE, BTN_BACK
        0x114 | 0x115 => 9, // BTN_EXTRA, BTN_FORWARD
        other => other.saturating_sub(0x110) + 10,
    }
}

fn point(p: Point<f64, Logical>) -> (i32, i32) {
    (p.x.floor() as i32, p.y.floor() as i32)
}

impl Ri3 {
    /// Changes how the regular pointer looks, on the screen and in screen casts, without letting a stylus
    /// tool cursor clobber it.
    pub fn set_cursor_image(&mut self, image: CursorImageStatus) {
        self.mouse.pointer_cursor = image;
        if !self.tablet.is_showing_tool_cursor() {
            self.apply_active_cursor();
        }
    }

    /// Applies whichever cursor image is currently active (tablet tool cursor while the stylus is over a
    /// tablet-aware client, otherwise the global pointer cursor).
    pub fn apply_active_cursor(&mut self) {
        let image = self
            .tablet
            .active_tool_cursor()
            .unwrap_or_else(|| self.mouse.pointer_cursor.clone());
        // The same named cursor again (every motion over a window sets it) changes nothing on the screen.
        let same = match (&self.screencast.cursor_image, &image) {
            (CursorImageStatus::Hidden, CursorImageStatus::Hidden) => true,
            (CursorImageStatus::Named(a), CursorImageStatus::Named(b)) => a == b,
            _ => false,
        };
        if same {
            return;
        }
        self.screencast.cursor_image = image.clone();
        self.backend.set_cursor(image);
        // Called from inside smithay's pointer lock, so do not lock `PointerHandle` here.
        self.cursor_image_dirty |= self.draws_pointer();
    }

    pub fn mouse_dragging(&self) -> bool {
        self.mouse.drag.is_some()
    }

    fn modifiers(&self) -> smithay::input::keyboard::ModifiersState {
        self.seat.get_keyboard().map(|k| k.modifier_state()).unwrap_or_default()
    }

    /// Whether every modifier of `wanted` is held (i3's `(state & mod) == mod`); false for no modifiers.
    fn holds(&self, wanted: Modifiers) -> bool {
        let wanted = wanted.bits() & 0xff;
        let mods = self.modifiers();
        let held = [
            (mods.shift, Modifiers::SHIFT),
            (mods.ctrl, Modifiers::CONTROL),
            (mods.alt, Modifiers::MOD1),
            (mods.logo, Modifiers::MOD4),
            (mods.iso_level3_shift, Modifiers::MOD5),
            (mods.num_lock, Modifiers::MOD2),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .fold(0, |acc, (_, m)| acc | m.bits());
        wanted != 0 && held & wanted == wanted
    }

    /// Relative motion from a mouse or touchpad, limited by an active pointer lock or confinement.
    pub fn pointer_motion_relative(
        &mut self,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        time: InputTime,
    ) {
        self.user_activity(true);
        self.restore_pointer_cursor_from_tablet();
        self.pointer_used();
        if !self.remote_desktop.injecting
            && !self.lock.locked
            && self.is_capturing_capability(crate::eis::DEV_POINTER)
        {
            self.input_capture_forward_motion(delta.x, delta.y);
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let current = pointer.current_location();
        if !self.remote_desktop.injecting && self.input_capture_check_barrier(current, current + delta) {
            return;
        }
        let target = self.clamp_to_outputs_motion(current, current + delta);
        if self.mouse.drag.is_some() || self.lock.locked {
            return self.pointer_moved(target, time);
        }
        // Only look up the surface at `current` when the focused surface actually has a pointer constraint;
        // otherwise compute `surface_under(target)` once for both relative and absolute motion.
        let has_constraint = self.protocols.any_constraints
            && pointer.current_focus().is_some_and(|focus| self.has_pointer_constraint(&focus.surface, &pointer));
        if !has_constraint {
            let under = self.pointer_target_under_motion(target);
            pointer.relative_motion(self, under.clone(), &RelativeMotionEvent { delta, delta_unaccel, time });
            return self.pointer_moved_with_under(&pointer, target, under, time);
        }
        let under = self.surface_under(current);
        let constraint = self.pointer_constraint(&pointer, under.as_ref());
        let target_under = under.map(|(surface, origin)| (self.pointer_target(surface), origin));
        pointer.relative_motion(self, target_under, &RelativeMotionEvent { delta, delta_unaccel, time });
        match constraint {
            ActiveConstraint::Locked => pointer.frame(self),
            ActiveConstraint::Confined(surface, origin, region) => {
                let inside = self.surface_under(target).is_some_and(|(s, _)| s == surface)
                    && region.is_none_or(|r| r.contains((target - origin).to_i32_round()));
                if inside {
                    self.pointer_moved(target, time);
                } else {
                    pointer.frame(self);
                }
            }
            ActiveConstraint::None => self.pointer_moved(target, time),
        }
    }

    /// Moves the pointer to an absolute position (tablets in absolute mode, the nested window, agents).
    pub fn pointer_motion_to(&mut self, location: Point<f64, Logical>, time: InputTime) {
        self.user_activity(true);
        self.pointer_used();
        self.pointer_moved(location, time);
    }

    /// Moves the visible cursor to `location` and clears `wl_pointer` focus so a client receiving `tablet-v2`
    /// events does not also receive duplicate `wl_pointer` enter/motion events.
    pub fn move_cursor_without_pointer_focus(&mut self, location: Point<f64, Logical>, time: InputTime) {
        self.user_activity(true);
        self.pointer_used();
        let pointer = self.seat.get_pointer().unwrap();
        let previous = pointer.current_location();
        let serial = SERIAL_COUNTER.next_serial();
        if self.draws_pointer() {
            self.damage_cursor_near(previous, 64.0);
            self.damage_cursor_near(location, 64.0);
        }
        pointer.motion(self, None, &MotionEvent { location, serial, time });
        pointer.frame(self);
        let (x, y) = point(location);
        self.tree.set_pointer_position(&Owner::User, x, y);
        self.focus_follows_mouse_at(location);
    }

    /// Whether moving the pointer changes a picture ri3 draws: the screen itself or a screen cast.
    pub fn draws_pointer(&self) -> bool {
        self.backend.draws_pointer() || self.screencast.shows_cursor() || self.drag.has_icon()
    }

    fn pointer_moved(&mut self, location: Point<f64, Logical>, time: InputTime) {
        let pointer = self.seat.get_pointer().unwrap();
        if self.mouse.drag.is_some() {
            self.pointer_moved_with_under(&pointer, location, None, time);
            return;
        }
        let under = self.pointer_target_under_motion(location);
        self.pointer_moved_with_under(&pointer, location, under, time);
    }

    /// [`Ri3::clamp_to_outputs`] for a motion of the pointer: on the output it was last found on, while the outputs
    /// stay as they are, without a look at the others.
    fn clamp_to_outputs_motion(&mut self, from: Point<f64, Logical>, to: Point<f64, Logical>) -> Point<f64, Logical> {
        if let Some((generation, rect)) = self.mouse.output_rect
            && generation == self.output_gen
            && rect.contains(to)
        {
            debug_assert_eq!(to, self.clamp_to_outputs(from, to), "the remembered output of {to:?} is wrong");
            return to;
        }
        let geometry = |o| self.space.output_geometry(o).map(|g| g.to_f64());
        let on = self.space.outputs().find_map(|o| geometry(o).filter(|g| g.contains(to)));
        self.mouse.output_rect = on.map(|rect| (self.output_gen, rect));
        if on.is_some() { to } else { self.clamp_to_outputs(from, to) }
    }

    /// [`Ri3::pointer_target_under`] for a motion of the pointer: from [`UnderPointer`] where it holds, else looked up
    /// and remembered where that is safe.
    fn pointer_target_under_motion(
        &mut self,
        pos: Point<f64, Logical>,
    ) -> Option<(crate::pointer_focus::PointerFocusTarget, Point<f64, Logical>)> {
        let may_remember = self.may_remember_under();
        if may_remember
            && let Some(under) = &self.mouse.under
            && under.layout_changes == self.layouts.changes()
            && under.surface_gen == self.surface_gen
            && under.output_gen == self.output_gen
            && under.rect.contains(pos)
        {
            let hit = (under.surface.clone(), under.origin);
            debug_assert_eq!(Some(&hit), self.surface_under(pos).as_ref(), "the remembered surface under {pos:?} is wrong");
            return Some((self.pointer_target(hit.0), hit.1));
        }
        let hit = self.surface_under(pos);
        self.mouse.under = None;
        if may_remember && let Some((surface, origin)) = &hit {
            self.mouse.under = self.under_pointer(pos, surface, *origin);
        }
        hit.map(|(surface, origin)| (self.pointer_target(surface), origin))
    }

    /// Whether [`UnderPointer`] may be used: nothing is there that [`Ri3::surface_under`] looks at before the windows
    /// or that takes the pointer from them (a lock, a prompt, captured input, an input method's popup, menus, X11
    /// menus and tooltips, a window dragged by a client).
    fn may_remember_under(&self) -> bool {
        !self.lock.locked
            && !self.prompts.is_open()
            && !self.is_capturing_capability(crate::eis::DEV_POINTER)
            && !self.input_method.is_connected()
            && self.active_popups.is_empty()
            && self.windows.unmanaged.is_empty()
            && self.toplevel_drag.attached_surface().is_none()
    }

    /// Where `surface`, found under `pos` at `origin`, stays what is under the pointer while nothing changes: the part
    /// of its window's place that the surface covers and takes input in, if that is one rectangle, nothing is in front
    /// of it and the surface has no subsurfaces. `None` where that cannot be said as simply.
    fn under_pointer(&self, pos: Point<f64, Logical>, surface: &WlSurface, origin: Point<f64, Logical>) -> Option<UnderPointer> {
        if !get_children(surface).is_empty() {
            return None;
        }
        let window = self.windows.find_by_surface(surface)?;
        if window.wl_surface().is_none_or(|root| *root != *surface) {
            return None;
        }
        let place = crate::windows::Windows::id_of(&window).and_then(|id| self.layouts.shown_rect(id))?;
        let location = self.space.element_location(&window)? - window.geometry().loc;
        let inside = with_states(surface, |states| {
            let view = states.data_map.get::<RendererSurfaceStateUserData>()?.lock().unwrap().view()?;
            let at = location + view.offset;
            if at.to_f64() != origin {
                return None;
            }
            let mut inside = Rectangle::new(at, view.dst);
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            if let Some(region) = &attributes.current().input_region {
                let [(RectangleKind::Add, r)] = region.rects.as_slice() else { return None };
                inside = inside.intersection(Rectangle::new(at + r.loc, r.size))?;
            }
            Some(inside)
        })?;
        let inside = inside.intersection(Rectangle::new((place.x, place.y).into(), (place.width, place.height).into()))?;
        if !inside.to_f64().contains(pos) {
            return None;
        }
        // Windows above it (floating ones), and layer surfaces above the windows.
        for higher in self.space.elements().rev().take_while(|w| **w != window) {
            if self.space.element_bbox(higher).is_none_or(|b| b.overlaps(inside)) {
                return None;
            }
        }
        for output in self.space.outputs() {
            let Some(geometry) = self.space.output_geometry(output).filter(|g| g.overlaps(inside)) else { continue };
            let map = layer_map_for_output(output);
            for layer in [Layer::Overlay, Layer::Top].into_iter().flat_map(|kind| map.layers_on(kind)) {
                let place = map.layer_geometry(layer)?;
                let (at, bbox) = (geometry.loc + place.loc, layer.bbox());
                if Rectangle::new(at, place.size).overlaps(inside) || Rectangle::new(at + bbox.loc, bbox.size).overlaps(inside) {
                    return None;
                }
            }
        }
        Some(UnderPointer {
            layout_changes: self.layouts.changes(),
            surface_gen: self.surface_gen,
            output_gen: self.output_gen,
            rect: inside.to_f64(),
            surface: surface.clone(),
            origin,
        })
    }

    fn pointer_moved_with_under(
        &mut self,
        pointer: &PointerHandle<Ri3>,
        location: Point<f64, Logical>,
        under: Option<(crate::pointer_focus::PointerFocusTarget, Point<f64, Logical>)>,
        time: InputTime,
    ) {
        let previous = pointer.current_location();
        let serial = SERIAL_COUNTER.next_serial();
        if self.drag.has_icon() {
            self.needs_redraw = true;
        } else if self.draws_pointer() {
            self.damage_cursor_near(previous, 64.0);
            self.damage_cursor_near(location, 64.0);
        }
        if self.mouse.drag.is_some() {
            // Clients do not see the pointer during a drag (i3 grabs it).
            pointer.motion(self, None, &MotionEvent { location, serial, time });
            pointer.frame(self);
            self.drag_motion(location);
            return;
        }
        pointer.motion(self, under, &MotionEvent { location, serial, time });
        pointer.frame(self);
        let (x, y) = point(location);
        self.tree.set_pointer_position(&Owner::User, x, y);
        self.toplevel_drag_motion(location);
        self.focus_follows_mouse_at(location);
        self.prompt_motion(location);
    }

    /// focus_follows_mouse: like X11's EnterNotify, only when the pointer gets onto another container.
    fn focus_follows_mouse_at(&mut self, location: Point<f64, Logical>) {
        let (x, y) = point(location);
        let changes = self.layouts.changes();
        if self.mouse.hover_changes == changes && self.mouse.hover_rect.is_some_and(|r| r.contains(x, y)) {
            return;
        }
        let (hover, bounds) = self.tree.hover_target_with_bounds(x, y);
        (self.mouse.hover_rect, self.mouse.hover_changes) = (bounds, changes);
        if self.mouse.hover == Some(hover) {
            return;
        }
        self.mouse.hover = Some(hover);
        // While a client holds the pointer (a button is down in it), X11 reports no crossings to i3.
        let grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
        if grabbed || !self.config.config.focus_follows_mouse || self.lock.locked || self.over_unmanaged(location) {
            return;
        }
        if !self.prompts.is_open() && self.tree.focus_follows_mouse_onto(hover, x, y) {
            self.apply_pointer_focus();
        }
    }

    /// Whether `location` is on something outside the tree that takes the pointer itself: a layer surface in
    /// front of the windows, an X11 menu, or a popup.
    fn over_unmanaged(&self, location: Point<f64, Logical>) -> bool {
        if self.input_method.popup_under(location).is_some() || self.layer_surface_under(location, true).is_some() {
            return true;
        }
        if self.space.element_under(location).is_some_and(|(w, _)| self.windows.unmanaged.contains(w)) {
            return true;
        }
        let Some((surface, _)) = self.surface_under(location) else { return false };
        let mut root = surface;
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.popups.find_popup(&root).is_some()
    }

    /// Sends a button event to the client under the pointer.
    fn forward_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        let pointer = self.seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        pointer.button(self, &ButtonEvent { button, state, serial, time });
        pointer.frame(self);
    }

    /// A client that held the pointer may have let go of it: it belongs to what is under it now, also before it moves.
    fn pointer_let_go(&mut self, location: Point<f64, Logical>) {
        let pointer = self.seat.get_pointer().unwrap();
        if !pointer.is_grabbed() && pointer.current_focus().map(|f| f.surface) != self.surface_under(location).map(|(s, _)| s) {
            self.refresh_pointer_focus();
        }
    }

    /// A button press or release, routed like i3's `handle_button_press`.
    pub fn pointer_button(&mut self, button: u32, state: ButtonState, time: InputTime) {
        let pressed = state == ButtonState::Pressed;
        if pressed {
            self.frame_clock.last_action = Some(crate::frames::frame_time());
        }
        self.user_activity(pressed);
        self.pointer_used();
        if !self.remote_desktop.injecting {
            if pressed {
                if !self.mouse.local_buttons.contains(&button) {
                    self.mouse.local_buttons.push(button);
                }
            } else {
                self.mouse.local_buttons.retain(|&b| b != button);
            }
        }
        let location = self.seat.get_pointer().unwrap().current_location();
        // Clicking the `[Stop]` pill from a local device works even during active InputCapture,
        // a remote-started mouse drag, or an open prompt.
        if pressed
            && !self.lock.locked
            && !self.remote_desktop.injecting
            && let Some(target) = self.prompts.indicator.hit_stop(location)
        {
            self.cancel_mouse_drag();
            let err = match target {
                crate::prompt::indicator::StopTarget::RemoteDesktop(id) => {
                    self.end_remote_desktop_by_id(id, Some("stopped by the user"), true)
                }
                crate::prompt::indicator::StopTarget::InputCapture(id) => {
                    self.end_input_capture_by_id(id, Some("stopped by the user"), true)
                }
            };
            if let Some(err) = err {
                self.show_message(&format!(
                    "Session stopped, but revoking its remembered permission could not be saved (revoked until restart): {err}"
                ));
            }
            self.mouse.consumed.push(button);
            return;
        }
        if !self.remote_desktop.injecting
            && !self.lock.locked
            && self.is_capturing_capability(crate::eis::DEV_POINTER)
        {
            self.input_capture_forward_button(button, pressed);
            return;
        }
        if !pressed {
            self.release_shortcut_input(&Input::Button(i3_button(button)), time);
        }
        if let Some(drag) = &self.mouse.drag {
            if !pressed && drag.button == button {
                self.finish_mouse_drag();
            }
            return;
        }
        if self.lock.locked {
            return self.forward_button(button, state, time);
        }
        let i3b = i3_button(button);
        if !pressed {
            self.prompt_button_released(location);
            let consumed = self.mouse.consumed.iter().position(|&b| b == button).map(|i| self.mouse.consumed.remove(i));
            if let Some(i) = self.mouse.armed.iter().position(|(b, ..)| *b == button) {
                let (_, binding, con) = self.mouse.armed.remove(i);
                self.run_binding(&binding, con.filter(|&c| self.tree.exists(c)));
                if consumed.is_none() {
                    self.forward_button(button, state, time);
                }
                return;
            }
            if consumed.is_some() {
                return;
            }
        }
        if self.prompts.is_open() {
            self.mouse.consumed.push(button);
            return self.prompt_click(location);
        }
        if pressed && self.outside_popup_grab(location) == Some(true) {
            self.mouse.consumed.push(button);
            return self.dismiss_popups();
        }
        // A client holds the pointer (another button is down in it, or a drag and drop): it gets the event, as
        // X11 gives it to the client with the implicit grab rather than to i3.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            self.forward_button(button, state, time);
            return self.pointer_let_go(location);
        }
        if self.input_method.popup_under(location).is_some() || (pressed && self.layer_click(location)) || self.over_unmanaged(location) {
            return self.forward_button(button, state, time);
        }
        let (x, y) = point(location);
        let Some(click) = self.tree.click_at(x, y) else {
            // i3's root window: `--whole-window` bindings, and a press focuses the output's workspace.
            let binding = self.match_mouse_binding(i3b, &self.modifiers(), !pressed).filter(|b| b.whole_window);
            if let Some(binding) = binding {
                self.run_binding(&binding, None);
                if pressed {
                    self.mouse.consumed.push(button);
                }
                return;
            }
            if pressed {
                self.tree.click_on_root(x, y);
                self.apply_layout();
            }
            return self.forward_button(button, state, time);
        };
        if click.dest == ClickDest::Inside && !(1..=3).contains(&i3b) && !self.has_whole_window_binding(i3b) {
            return self.forward_button(button, state, time);
        }
        match self.route_click(click, i3b, !pressed, button) {
            Routed::Forward => self.forward_button(button, state, time),
            Routed::Taken => {
                if pressed && self.mouse.drag.is_none() {
                    self.mouse.consumed.push(button);
                }
            }
        }
    }

    /// Asks the tree what a click means and starts what it says: runs bindings, starts drags.
    fn route_click(&mut self, click: Click, button: u32, release: bool, code: u32) -> Routed {
        let mods = self.modifiers();
        let binding = self.match_mouse_binding(button, &mods, release);
        if !release
            && code != 0
            && let Some(armed) = self.match_mouse_binding(button, &mods, true)
            && BindingScope::from(&armed).applies_to(click.dest)
        {
            // A `--release` binding for this button runs on release, whatever happens to the modifiers.
            self.mouse.armed.retain(|(b, ..)| *b != code);
            self.mouse.armed.push((code, armed, Some(click.con)));
        }
        let input = ClickInput {
            button,
            release,
            mod_pressed: self.holds(self.config.config.floating_modifier),
            shift: mods.shift,
        };
        let location = self.seat.get_pointer().unwrap().current_location();
        let (x, y) = point(location);
        let outcome = self.tree.route_click(click, &input, binding.as_ref().map(BindingScope::from), x, y);
        let routed = match outcome {
            ClickOutcome::RunBinding => {
                if let Some(binding) = binding {
                    self.run_binding(&binding, Some(click.con));
                }
                Routed::Taken
            }
            ClickOutcome::PassThrough => Routed::Forward,
            ClickOutcome::Consume => Routed::Taken,
            ClickOutcome::FloatingMove { floating_con, use_threshold } => {
                let rect = self.tree.get(floating_con).rect;
                self.start_mouse_drag(DragKind::FloatingMove { con: floating_con, rect }, code, location, use_threshold);
                Routed::Taken
            }
            ClickOutcome::FloatingResize { floating_con, corner, proportional } => {
                let rect = self.tree.get(floating_con).rect;
                let kind = DragKind::FloatingResize { con: floating_con, rect, corner, proportional };
                self.start_mouse_drag(kind, code, location, false);
                Routed::Taken
            }
            ClickOutcome::TilingResize { first, second, orientation, initial_position, use_threshold } => {
                let kind = DragKind::TilingResize {
                    first,
                    second,
                    orientation,
                    initial: initial_position,
                    position: initial_position,
                };
                self.start_mouse_drag(kind, code, location, use_threshold);
                Routed::Taken
            }
            ClickOutcome::TilingDrag { con, use_threshold } => {
                let swap = self.holds(self.config.config.tiling_drag_swap_modifier);
                self.start_mouse_drag(DragKind::TilingDrag { con, swap, drop: None }, code, location, use_threshold);
                Routed::Taken
            }
        };
        self.apply_layout();
        routed
    }

    /// Scrolling: on tabs it switches tabs, wheel bindings (buttons 4-7) run where i3 would see them, and
    /// otherwise the client under the pointer scrolls.
    pub fn pointer_axis(&mut self, frame: AxisFrame) {
        self.user_activity(true);
        self.pointer_used();
        if !self.remote_desktop.injecting
            && !self.lock.locked
            && self.is_capturing_capability(crate::eis::DEV_POINTER)
        {
            self.input_capture_forward_axis(&frame);
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        if self.mouse.drag.is_some() || (self.prompts.is_open() && !self.lock.locked) {
            return;
        }
        let location = pointer.current_location();
        if !self.lock.locked && !self.over_unmanaged(location) {
            let (x, y) = point(location);
            let click = self.tree.click_at(x, y);
            let mut taken = false;
            for (index, axis) in [Axis::Horizontal, Axis::Vertical].into_iter().enumerate() {
                let clicks = self.wheel_clicks(&frame, axis, index);
                for _ in 0..clicks.unsigned_abs() {
                    let button = match (axis, clicks < 0) {
                        (Axis::Vertical, true) => 4,
                        (Axis::Vertical, false) => 5,
                        (Axis::Horizontal, true) => 6,
                        (Axis::Horizontal, false) => 7,
                    };
                    taken |= self.wheel_click(click, button);
                }
            }
            // Titlebars and borders are i3's: scrolling there never reaches a client.
            if taken || click.is_some_and(|c| c.dest != ClickDest::Inside) {
                return;
            }
        }
        if !frame.axis.0.is_finite() || !frame.axis.1.is_finite() {
            return;
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Releases a pointer button held by a RemoteDesktop session without running `--release` bindings.
    pub fn release_remote_button(&mut self, button: u32, time: InputTime) {
        if self.mouse.drag.as_ref().is_some_and(|d| d.button == button) {
            self.cancel_mouse_drag();
        }
        self.mouse.armed.retain(|(b, ..)| *b != button);
        let consumed = self.mouse.consumed.iter().position(|&b| b == button).map(|i| self.mouse.consumed.remove(i));
        if consumed.is_some() || self.lock.locked {
            return;
        }
        let location = self.seat.get_pointer().unwrap().current_location();
        self.forward_button(button, ButtonState::Released, time);
        self.pointer_let_go(location);
    }

    /// Wheel clicks in a frame on one axis: discrete steps from wheels, accumulated distance from touchpads.
    fn wheel_clicks(&mut self, frame: &AxisFrame, axis: Axis, index: usize) -> i32 {
        let (value, v120) = match axis {
            Axis::Horizontal => (frame.axis.0, frame.v120.map(|v| v.0)),
            Axis::Vertical => (frame.axis.1, frame.v120.map(|v| v.1)),
        };
        let wheel_source = frame.source.is_some_and(|s| matches!(s, AxisSource::Wheel | AxisSource::WheelTilt));
        compute_wheel_clicks(&mut self.mouse.scroll[index], value, v120, wheel_source)
    }

    /// One wheel click (button 4-7) where i3 would see it. Returns whether ri3 took it from the client.
    fn wheel_click(&mut self, click: Option<Click>, button: u32) -> bool {
        let Some(click) = click else {
            let binding = self.match_mouse_binding(button, &self.modifiers(), false).filter(|b| b.whole_window);
            if let Some(binding) = binding {
                self.run_binding(&binding, None);
                return true;
            }
            return false;
        };
        if click.dest == ClickDest::Inside && !self.has_whole_window_binding(button) {
            return false;
        }
        // X11 sends a press and a release for every wheel click.
        let press = self.route_click(click, button, false, 0);
        let release = self.route_click(click, button, true, 0);
        matches!(press, Routed::Taken) || matches!(release, Routed::Taken) || click.dest != ClickDest::Inside
    }

    /// A window asks to be moved or resized with the pointer while a button is held in it (X11's `_NET_WM_MOVERESIZE`,
    /// `xdg_toplevel.move` and `resize`; the press has `serial` if the client names one). As in i3 only floating windows
    /// can, like with `floating_modifier`: moving at once, resizing at the corner nearest to the pointer.
    pub fn client_drag(&mut self, con: ConId, resize: bool, serial: Option<smithay::utils::Serial>) {
        let pointer = self.seat.get_pointer().unwrap();
        let grabbed = match serial {
            Some(serial) => pointer.has_grab(serial),
            None => pointer.is_grabbed(),
        };
        let Some(floating_con) = self.tree.floating_con_of(con) else { return };
        let Some(start) = pointer.grab_start_data().filter(|_| grabbed && self.mouse.drag.is_none()) else { return };
        let location = pointer.current_location();
        pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), InputTime::now());
        let rect = self.tree.get(floating_con).rect;
        let kind = if resize {
            let (x, y) = point(location);
            let corner = match (x <= rect.x + rect.width / 2, y <= rect.y + rect.height / 2) {
                (true, true) => Corner::TopLeft,
                (false, true) => Corner::TopRight,
                (true, false) => Corner::BottomLeft,
                (false, false) => Corner::BottomRight,
            };
            DragKind::FloatingResize { con: floating_con, rect, corner, proportional: false }
        } else {
            DragKind::FloatingMove { con: floating_con, rect }
        };
        // From where the button went down, as the app waited for the pointer to move a little before it asked.
        self.start_mouse_drag(kind, start.button, start.location, false);
        self.drag_motion(location);
    }

    /// The tree container of a Wayland window.
    pub fn toplevel_con(&self, surface: &smithay::wayland::shell::xdg::ToplevelSurface) -> Option<ConId> {
        let window = self.windows.find_by_surface(surface.wl_surface())?;
        crate::windows::Windows::id_of(&window).and_then(|id| self.tree.find_window(id))
    }

    fn start_mouse_drag(&mut self, kind: DragKind, button: u32, start: Point<f64, Logical>, use_threshold: bool) {
        let icon = match &kind {
            DragKind::FloatingMove { .. } | DragKind::TilingDrag { .. } => CursorIcon::Move,
            DragKind::FloatingResize { corner, .. } => match corner {
                Corner::TopLeft => CursorIcon::NwResize,
                Corner::TopRight => CursorIcon::NeResize,
                Corner::BottomLeft => CursorIcon::SwResize,
                Corner::BottomRight => CursorIcon::SeResize,
            },
            DragKind::TilingResize { orientation: Orientation::Vertical, .. } => CursorIcon::RowResize,
            DragKind::TilingResize { .. } => CursorIcon::ColResize,
        };
        self.mouse.drag = Some(Drag { kind, button, start, started: !use_threshold });
        // The client under the pointer gets a leave; the pointer shows what the drag does.
        let pointer = self.seat.get_pointer().unwrap();
        let event = MotionEvent { location: start, serial: SERIAL_COUNTER.next_serial(), time: InputTime::now() };
        pointer.motion(self, None, &event);
        pointer.frame(self);
        self.backend.set_cursor(CursorImageStatus::Named(icon));
        self.cursor_image_dirty |= self.draws_pointer();
        self.drag_motion(start);
    }

    fn drag_motion(&mut self, location: Point<f64, Logical>) {
        let colors = self.colors;
        let Some(drag) = self.mouse.drag.as_mut() else { return };
        let delta = location - drag.start;
        if !drag.started {
            if delta.x * delta.x + delta.y * delta.y <= DRAG_THRESHOLD * DRAG_THRESHOLD {
                return;
            }
            drag.started = true;
        }
        let (dx, dy) = (delta.x.round() as i32, delta.y.round() as i32);
        let (x, y) = point(location);
        let mut overlays = Vec::new();
        let (mut relayout, mut moved) = (false, false);
        match &mut drag.kind {
            DragKind::FloatingMove { con, rect } => {
                if self.tree.exists(*con) {
                    self.tree.floating_drag_to(*con, *rect, dx, dy);
                    moved = true;
                }
            }
            DragKind::FloatingResize { con, rect, corner, proportional } => {
                if self.tree.exists(*con) {
                    self.tree.floating_resize_drag(*con, *rect, *corner, dx, dy, *proportional);
                    // While the window draws the size before, a new one would only wait behind it: it is laid out when
                    // the window has drawn, with where the pointer is then (or before a picture, whichever comes first).
                    if self.layouts.is_settled() {
                        relayout = true;
                    } else {
                        moved = true;
                    }
                }
            }
            DragKind::TilingResize { first, second, orientation, position, .. } => {
                if self.tree.exists(*first) && self.tree.exists(*second) {
                    let along = if *orientation == Orientation::Vertical { y } else { x };
                    if let Some(p) = self.tree.tiling_resize_clamp(*first, *orientation, along) {
                        *position = p;
                    }
                    let s = self.tree.get(*second).rect;
                    let bar = match orientation {
                        Orientation::Vertical => Rect::new(s.x, *position, s.width, 2),
                        _ => Rect::new(*position, s.y, 2, s.height),
                    };
                    overlays.push((bar, colors.focused.border));
                }
            }
            DragKind::TilingDrag { con, drop, .. } => {
                *drop = if self.tree.exists(*con) { self.tree.drop_target(*con, x, y) } else { None };
                if let Some(rect) = drop.as_ref().and_then(|d| d.indicator) {
                    let [r, g, b, _] = colors.focused.indicator;
                    overlays.push((rect, [r * 0.6, g * 0.6, b * 0.6, 0.6]));
                }
            }
        }
        self.overlays = overlays;
        if relayout {
            self.apply_layout();
        } else if moved {
            self.apply_layout_before_drawing();
        }
        self.needs_redraw = true;
    }

    /// The drag's button was released: applies a tiling resize or drop.
    fn finish_mouse_drag(&mut self) {
        let Some(drag) = self.mouse.drag.take() else { return };
        if drag.started {
            match drag.kind {
                DragKind::TilingResize { first, second, initial, position, .. }
                    if position != initial && self.tree.exists(first) && self.tree.exists(second) =>
                {
                    self.tree.tiling_resize_finish(first, second, position - initial);
                }
                DragKind::TilingDrag { con, swap, drop: Some(drop) } if self.tree.exists(con) => {
                    self.tree.apply_drop(con, &drop, swap);
                }
                _ => {}
            }
        }
        self.end_mouse_drag();
    }

    /// A key was pressed during a drag: undo it, like i3's DRAG_REVERT. The button is still down and its
    /// release is swallowed.
    pub fn cancel_mouse_drag(&mut self) {
        let Some(drag) = self.mouse.drag.take() else { return };
        match drag.kind {
            DragKind::FloatingMove { con, rect } | DragKind::FloatingResize { con, rect, .. } if self.tree.exists(con) => {
                self.tree.floating_revert(con, rect);
            }
            _ => {}
        }
        self.mouse.consumed.push(drag.button);
        self.end_mouse_drag();
    }

    fn end_mouse_drag(&mut self) {
        self.overlays.clear();
        self.backend.set_cursor(CursorImageStatus::default_named());
        self.cursor_image_dirty |= self.draws_pointer();
        self.apply_layout();
        // What is under the pointer now counts as entered, without focusing it (no EnterNotify in i3 either).
        let (x, y) = point(self.seat.get_pointer().unwrap().current_location());
        self.mouse.hover = Some(self.tree.hover_target(x, y));
        self.refresh_pointer_focus();
        self.needs_redraw = true;
    }
}

/// Bounded wheel-click calculation for one axis: rejects NaN/Inf and caps clicks per frame.
fn compute_wheel_clicks(acc: &mut f64, value: f64, v120: Option<i32>, wheel_source: bool) -> i32 {
    if !acc.is_finite() {
        *acc = 0.0;
    }
    if let Some(v120) = v120.filter(|v| *v != 0) {
        *acc = 0.0;
        let raw = v120 / 120 + if v120 % 120 != 0 { v120.signum() } else { 0 };
        return raw.clamp(-MAX_WHEEL_CLICKS_PER_FRAME, MAX_WHEEL_CLICKS_PER_FRAME);
    }
    if wheel_source || !value.is_finite() || value == 0.0 {
        return 0;
    }
    let clamped = value.clamp(-MAX_SCROLL_DELTA, MAX_SCROLL_DELTA);
    *acc = (*acc + clamped).clamp(-MAX_SCROLL_DELTA, MAX_SCROLL_DELTA);
    let clicks = (*acc / SCROLL_STEP).trunc();
    *acc -= clicks * SCROLL_STEP;
    (clicks as i32).clamp(-MAX_WHEEL_CLICKS_PER_FRAME, MAX_WHEEL_CLICKS_PER_FRAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_buttons_map_to_x11_numbers() {
        assert_eq!(i3_button(0x110), 1);
        assert_eq!(i3_button(0x112), 2);
        assert_eq!(i3_button(0x111), 3);
        assert_eq!(i3_button(0x113), 8);
        assert_eq!(i3_button(0x114), 9);
    }

    #[test]
    fn wheel_clicks_rejects_non_finite_and_bounds_extremes() {
        let mut acc = 0.0;
        assert_eq!(compute_wheel_clicks(&mut acc, f64::NAN, None, false), 0);
        assert_eq!(acc, 0.0);
        assert_eq!(compute_wheel_clicks(&mut acc, f64::INFINITY, None, false), 0);
        assert_eq!(acc, 0.0);
        assert_eq!(compute_wheel_clicks(&mut acc, f64::NEG_INFINITY, None, false), 0);
        assert_eq!(acc, 0.0);

        let huge = compute_wheel_clicks(&mut acc, 1e300, None, false);
        assert_eq!(huge, MAX_WHEEL_CLICKS_PER_FRAME);
        assert!(acc.is_finite());

        let neg_huge = compute_wheel_clicks(&mut acc, -1e300, None, false);
        assert_eq!(neg_huge, -MAX_WHEEL_CLICKS_PER_FRAME);
        assert!(acc.is_finite());

        assert_eq!(compute_wheel_clicks(&mut acc, 0.0, Some(i32::MAX), true), MAX_WHEEL_CLICKS_PER_FRAME);
        assert_eq!(compute_wheel_clicks(&mut acc, 0.0, Some(i32::MIN), true), -MAX_WHEEL_CLICKS_PER_FRAME);

        // Subsequent normal scrolling still works after extreme/NaN inputs.
        acc = 0.0;
        assert_eq!(compute_wheel_clicks(&mut acc, 10.0, None, false), 0);
        assert_eq!(compute_wheel_clicks(&mut acc, 10.0, None, false), 1);
    }
}
