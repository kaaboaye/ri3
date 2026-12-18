//! Drag and drop between apps: the picture under the pointer, and how a drag ends other than by a drop.
//!
//! smithay moves the offers around (Wayland's and, for X11 windows, XDND, see [`crate::pointer_focus`]). Dragging
//! titlebars and borders is ri3's own business, in `mouse.rs`.
//!
//! Escape cancels a drag. Other keys work as always, so a binding can switch the workspace on the way. X11 apps see to
//! their own drags, Escape included, but a Wayland app they are over has to hear of it from ri3.

use std::any::Any;

use smithay::desktop::utils::with_surfaces_surface_tree;
use smithay::input::Seat;
use smithay::input::SeatHandler;
use smithay::input::dnd::{DnDGrab, DndGrabHandler, DndTarget, GrabType, Source};
use smithay::input::pointer::{Focus, GrabStartData};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use smithay::wayland::selection::data_device::WaylandDndGrabHandler;

use crate::state::Ri3;

/// The drag in progress.
#[derive(Default)]
pub struct Drag {
    origin: Option<Origin>,
    icon: Option<Icon>,
}

enum Origin {
    /// What a Wayland app offers.
    Source(WlDataSource),
    /// A window that only drags within its own app.
    Window(WlSurface),
    X11,
}

/// The picture the app gave for what it drags. X11 apps move a window of their own.
struct Icon {
    surface: WlSurface,
    /// Where it starts, from the pointer.
    offset: Point<i32, Logical>,
}

impl Drag {
    pub fn started_by_x11(&mut self) {
        self.origin = Some(Origin::X11);
    }

    pub fn is_active(&self) -> bool {
        self.origin.is_some()
    }

    pub fn is_from_x11(&self) -> bool {
        matches!(self.origin, Some(Origin::X11))
    }

    pub fn has_icon(&self) -> bool {
        self.icon.is_some()
    }

    /// The picture and where it is while the pointer is at `pointer`.
    pub fn icon_at(&self, pointer: Point<f64, Logical>) -> Option<(&WlSurface, Point<f64, Logical>)> {
        self.icon.as_ref().filter(|i| i.surface.is_alive()).map(|i| (&i.surface, pointer + i.offset.to_f64()))
    }
}

impl WaylandDndGrabHandler for Ri3 {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        let pointer = seat.get_pointer().unwrap();
        let Some(start) = pointer.grab_start_data().filter(|_| type_ == GrabType::Pointer) else {
            return source.cancel();
        };
        let any: &dyn Any = &source;
        let origin = match any.downcast_ref::<WlDataSource>() {
            Some(source) => Some(Origin::Source(source.clone())),
            None => any.downcast_ref::<WlSurface>().map(|window| Origin::Window(window.clone())),
        };
        // Prepare without overwriting `toplevel_drag.active` yet so `set_grab` can cancel any prior drag first.
        let toplevel_drag = match &origin {
            Some(Origin::Source(wl_source)) => self.toplevel_drag.prepare(wl_source),
            _ => None,
        };
        if let Some((wrapped, dropping, source_id)) = toplevel_drag {
            let grab = crate::toplevel_drag::ToplevelDndGrab::new(
                DnDGrab::new_pointer(&self.display_handle, start, wrapped, seat),
                dropping,
                source_id.clone(),
            );
            pointer.set_grab(self, grab, serial, Focus::Keep);
            self.drag.origin = origin;
            self.drag.icon = icon.map(|surface| Icon { surface, offset: Point::default() });
            self.toplevel_drag.activate(source_id);
            self.toplevel_drag_started();
        } else {
            pointer.set_grab(self, DnDGrab::new_pointer(&self.display_handle, start, source, seat), serial, Focus::Keep);
            self.drag.origin = origin;
            self.drag.icon = icon.map(|surface| Icon { surface, offset: Point::default() });
        }
        self.needs_redraw = true;
        // The window under the pointer hears of the drag right away, not only once the pointer moves.
        self.refresh_pointer_focus();
    }
}

impl DndGrabHandler for Ri3 {
    fn dropped(&mut self, _: Option<DndTarget<'_, Self>>, _: bool, _: Seat<Self>, location: Point<f64, Logical>) {
        self.toplevel_drag_dropped(location);
        self.drag_ended();
    }

    fn cancelled(&mut self, _: Seat<Self>, _: Point<f64, Logical>) {
        self.toplevel_drag_cancelled();
        self.drag_ended();
    }
}

impl Ri3 {
    /// Runs while smithay holds the pointer, which must not be asked for anything here.
    fn drag_ended(&mut self) {
        self.drag.origin = None;
        if let Some(icon) = self.drag.icon.take() {
            for output in self.space.outputs() {
                with_surfaces_surface_tree(&icon.surface, |surface, _| output.leave(surface));
            }
            self.needs_redraw = true;
        }
    }

    /// Cancels the drag; the button is still down.
    pub fn cancel_drag(&mut self) {
        let pointer = self.seat.get_pointer().unwrap();
        let Some(start) = pointer.grab_start_data().filter(|_| self.drag.is_active()) else { return };
        // What is left is a press. Its release goes to an X11 app that started the drag, as Xwayland would otherwise
        // take the button for pressed forever, and to nobody else: Wayland apps lost the pointer as the drag began.
        let focus = start.focus.filter(|_| self.drag.is_from_x11());
        let press = GrabStartData { focus, button: start.button, location: pointer.current_location() };
        let grab = self.click_grab(press);
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Keep);
        self.needs_redraw = true;
    }

    /// Runs after every dispatch: notices that the app gave up the drag.
    pub fn update_drag(&mut self) {
        let given_up = match &self.drag.origin {
            Some(Origin::Source(source)) => !source.is_alive(),
            Some(Origin::Window(window)) => !window.is_alive(),
            Some(Origin::X11) | None => false,
        };
        if given_up {
            self.cancel_drag();
        }
    }

    /// Called on every commit: `wl_surface.offset` moves the picture.
    pub fn drag_icon_committed(&mut self, surface: &WlSurface) {
        let Some(icon) = self.drag.icon.as_mut().filter(|i| i.surface == *surface) else { return };
        let moved = with_states(surface, |states| {
            states.cached_state.get::<SurfaceAttributes>().current().buffer_delta.take()
        });
        icon.offset += moved.unwrap_or_default();
    }
}
