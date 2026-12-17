//! `wlr-virtual-pointer-unstable-v1`: remote control and automation (wayvnc, wlrctl, KDE Connect's Wayland mode, …)
//! move the pointer, click and scroll. Their events take the way of a real mouse, so bindings, drags,
//! `focus_follows_mouse` and the lock screen treat them the same. Absolute motion is mapped onto the output the
//! program named, else onto all of them.
//!
//! Like virtual keyboards: not in agent sessions, whose input are the agent's actions (they stop while the user is in
//! control), and not for programs of a session that connect to the user's ri3 (see [`crate::security`]).

use smithay::backend::input::{AbsolutePositionEvent, Event, InputEvent};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::virtual_pointer::{VirtualPointerBackend, VirtualPointerHandler, VirtualPointerManagerState};

use crate::state::Ri3;

pub fn create_global(dh: &DisplayHandle) {
    VirtualPointerManagerState::new::<Ri3, _>(dh, crate::security::may_make_input);
}

impl VirtualPointerHandler for Ri3 {
    fn process_virtual_pointer_event(&mut self, event: InputEvent<VirtualPointerBackend>) {
        match event {
            InputEvent::PointerMotionAbsolute { event } => {
                let output = event.device().output();
                let area = match output.and_then(|o| self.space.output_geometry(&o)) {
                    Some(geometry) => Some(geometry),
                    None => self.space.outputs().filter_map(|o| self.space.output_geometry(o)).reduce(|a, b| a.merge(b)),
                };
                let Some(area): Option<Rectangle<i32, Logical>> = area else { return };
                let position = event.position_transformed(area.size) + area.loc.to_f64();
                self.pointer_motion_to(position, event.time());
            }
            event => self.process_input_event(event),
        }
    }
}
