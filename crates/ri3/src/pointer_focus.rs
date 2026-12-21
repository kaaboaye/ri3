//! What the seat's pointer points at: the surface under it and, if that belongs to an X11 window, the window.
//! Pointer events only need the surface. What is dragged over an X11 window is offered to it in X11's own protocol
//! (XDND), which smithay's window manager speaks.

use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;

use smithay::backend::input::InputTime;
use smithay::input::Seat;
use smithay::input::dnd::{DndFocus, OfferData, Source};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
    PointerTarget, RelativeMotionEvent,
};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface};
use smithay::utils::{IsAlive, Logical, Point, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::WlOfferData;
use smithay::xwayland::xwm::XwmOfferData;
use smithay::xwayland::{X11Surface, XWaylandClientData};

use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;
use crate::windows::root_surface;

#[derive(Debug, Clone, PartialEq)]
pub struct PointerFocusTarget {
    pub surface: WlSurface,
}

impl From<WlSurface> for PointerFocusTarget {
    fn from(surface: WlSurface) -> Self {
        PointerFocusTarget { surface }
    }
}

/// Popup grabs start from the keyboard target of the popup's parent.
impl From<KeyboardFocusTarget> for PointerFocusTarget {
    fn from(target: KeyboardFocusTarget) -> Self {
        WlSurface::from(target).into()
    }
}

impl IsAlive for PointerFocusTarget {
    fn alive(&self) -> bool {
        self.surface.alive()
    }
}

impl WaylandFocus for PointerFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.surface))
    }
}

impl Ri3 {
    /// What is under the pointer at `pos`, with where it starts.
    pub fn pointer_target_under(&self, pos: Point<f64, Logical>) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        let (surface, origin) = self.surface_under(pos)?;
        Some((self.pointer_target(surface), origin))
    }

    pub fn pointer_target(&self, surface: WlSurface) -> PointerFocusTarget {
        PointerFocusTarget { surface }
    }
}

impl PointerFocusTarget {
    /// Resolves the X11 window for `self.surface` on demand (only needed for XDND drag-and-drop, not pointer motion).
    fn x11_surface(&self, data: &Ri3) -> Option<X11Surface> {
        use smithay::reexports::wayland_server::Resource;
        if self.surface.client().is_none_or(|c| c.get_data::<XWaylandClientData>().is_none()) {
            return None;
        }
        data.windows.find_x11_by_surface(&root_surface(&self.surface))
    }
}

macro_rules! to_surface {
    ($($name:ident: $event:ty),* $(,)?) => {
        $(fn $name(&self, seat: &Seat<Ri3>, data: &mut Ri3, event: $event) {
            PointerTarget::$name(&self.surface, seat, data, event);
        })*
    };
}

impl PointerTarget<Ri3> for PointerFocusTarget {
    to_surface! {
        enter: &MotionEvent,
        motion: &MotionEvent,
        relative_motion: &RelativeMotionEvent,
        button: &ButtonEvent,
        axis: AxisFrame,
        gesture_swipe_begin: &GestureSwipeBeginEvent,
        gesture_swipe_update: &GestureSwipeUpdateEvent,
        gesture_swipe_end: &GestureSwipeEndEvent,
        gesture_pinch_begin: &GesturePinchBeginEvent,
        gesture_pinch_update: &GesturePinchUpdateEvent,
        gesture_pinch_end: &GesturePinchEndEvent,
        gesture_hold_begin: &GestureHoldBeginEvent,
        gesture_hold_end: &GestureHoldEndEvent,
    }

    fn frame(&self, seat: &Seat<Ri3>, data: &mut Ri3) {
        PointerTarget::frame(&self.surface, seat, data);
    }

    fn leave(&self, seat: &Seat<Ri3>, data: &mut Ri3, serial: Serial, time: InputTime) {
        PointerTarget::leave(&self.surface, seat, data, serial, time);
    }
}

/// What is dragged, as a Wayland or X11 client was told.
pub enum Offer<S: Source> {
    Wayland(WlOfferData<S>),
    X11(Box<X11Surface>, XwmOfferData<S>),
}

impl<S: Source> OfferData for Offer<S> {
    fn disable(&self) {
        match self {
            Offer::Wayland(offer) => offer.disable(),
            Offer::X11(_, offer) => offer.disable(),
        }
    }

    fn drop(&self) {
        match self {
            Offer::Wayland(offer) => offer.drop(),
            Offer::X11(_, offer) => offer.drop(),
        }
    }

    fn validated(&self) -> bool {
        match self {
            Offer::Wayland(offer) => offer.validated(),
            Offer::X11(_, offer) => offer.validated(),
        }
    }
}

impl DndFocus<Ri3> for PointerFocusTarget {
    type OfferData<S: Source> = Offer<S>;

    fn enter<S: Source>(
        &self,
        data: &mut Ri3,
        dh: &DisplayHandle,
        source: Arc<S>,
        seat: &Seat<Ri3>,
        location: Point<f64, Logical>,
        serial: &Serial,
    ) -> Option<Offer<S>> {
        let any: &dyn Any = &*source;
        if !any.is::<WlDataSource>() && !any.is::<WlSurface>() && !any.is::<crate::toplevel_drag::ToplevelDragSource>() {
            // smithay starts drags of X11 apps on its own.
            data.drag.started_by_x11();
        }
        if let Some(x11) = self.x11_surface(data) {
            // smithay asks for the window manager, which is gone if Xwayland just ended.
            if data.xwayland.wm.is_none() {
                return None;
            }
            DndFocus::enter(&x11, data, dh, source, seat, location, serial)
                .map(|offer| Offer::X11(Box::new(x11), offer))
        } else {
            DndFocus::enter(&self.surface, data, dh, source, seat, location, serial).map(Offer::Wayland)
        }
    }

    fn motion<S: Source>(
        &self,
        data: &mut Ri3,
        offer: Option<&mut Offer<S>>,
        seat: &Seat<Ri3>,
        location: Point<f64, Logical>,
        time: InputTime,
    ) {
        match offer {
            Some(Offer::X11(x11, offer)) => {
                if data.xwayland.wm.is_some() {
                    DndFocus::motion(x11.as_ref(), data, Some(offer), seat, location, time);
                }
            }
            Some(Offer::Wayland(offer)) => {
                DndFocus::motion(&self.surface, data, Some(offer), seat, location, time);
            }
            None => {
                if let Some(x11) = self.x11_surface(data) {
                    if data.xwayland.wm.is_some() {
                        DndFocus::motion::<S>(&x11, data, None, seat, location, time);
                    }
                } else {
                    DndFocus::motion::<S>(&self.surface, data, None, seat, location, time);
                }
            }
        }
    }

    fn leave<S: Source>(&self, data: &mut Ri3, offer: Option<&mut Offer<S>>, seat: &Seat<Ri3>) {
        match offer {
            Some(Offer::X11(x11, offer)) => {
                if data.xwayland.wm.is_some() {
                    DndFocus::leave(x11.as_ref(), data, Some(offer), seat);
                }
            }
            Some(Offer::Wayland(offer)) => {
                DndFocus::leave(&self.surface, data, Some(offer), seat);
            }
            None => {
                if let Some(x11) = self.x11_surface(data) {
                    if data.xwayland.wm.is_some() {
                        DndFocus::leave::<S>(&x11, data, None, seat);
                    }
                } else {
                    DndFocus::leave::<S>(&self.surface, data, None, seat);
                }
            }
        }
    }

    fn drop<S: Source>(&self, data: &mut Ri3, offer: Option<&mut Offer<S>>, seat: &Seat<Ri3>) {
        match offer {
            Some(Offer::X11(x11, offer)) => {
                if data.xwayland.wm.is_some() {
                    DndFocus::drop(x11.as_ref(), data, Some(offer), seat);
                }
            }
            Some(Offer::Wayland(offer)) => {
                DndFocus::drop(&self.surface, data, Some(offer), seat);
            }
            None => {
                if let Some(x11) = self.x11_surface(data) {
                    if data.xwayland.wm.is_some() {
                        DndFocus::drop::<S>(&x11, data, None, seat);
                    }
                } else {
                    DndFocus::drop::<S>(&self.surface, data, None, seat);
                }
            }
        }
    }
}
