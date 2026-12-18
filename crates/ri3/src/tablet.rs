//! Drawing tablet input (`zwp_tablet_manager_v2` / tablet-v2): stylus proximity, motion, pressure, tilt,
//! distance, rotation, slider, wheel, tip down/up and stylus buttons routed from libinput to the surface under
//! the stylus.

use ri3_tree::Owner;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputBackend, ProximityState, TabletToolButtonEvent, TabletToolEvent,
    TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
};
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait, tool};
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::state::Ri3;

impl Ri3 {
    /// Maps a tablet tool's absolute coordinates onto the combined output layout.
    fn tablet_location<I: InputBackend, E: AbsolutePositionEvent<I>>(&self, event: &E) -> Option<Point<f64, Logical>> {
        let area: Rectangle<i32, Logical> =
            self.space.outputs().filter_map(|o| self.space.output_geometry(o)).reduce(|a, b| a.merge(b))?;
        Some(event.position_transformed(area.size) + area.loc.to_f64())
    }

    pub fn tablet_tool_proximity<I: InputBackend>(&mut self, event: I::TabletToolProximityEvent) {
        self.user_activity(true);
        let Some(location) = self.tablet_location(&event) else { return };
        let time = event.time();
        self.pointer_motion_to(location, time);

        let tablet_seat = self.seat.tablet_seat();
        let tablet_desc = TabletDescriptor::from(&event.device());
        let tablet = tablet_seat
            .get_tablet(&tablet_desc)
            .unwrap_or_else(|| tablet_seat.add_wp_tablet(&self.display_handle, &tablet_desc));
        let tool_desc = event.tool();
        let dh = self.display_handle.clone();
        let tool = tablet_seat.get_tool(&tool_desc).unwrap_or_else(|| tablet_seat.add_wp_tool(self, &dh, &tool_desc));
        let under = self.surface_under(location);
        let frame = axis_frame(&event);
        let serial = SERIAL_COUNTER.next_serial();

        match event.state() {
            ProximityState::In => {
                tool.proximity_in(
                    self,
                    under,
                    tablet,
                    &tool::ProximityInEvent { location, axis: Some(frame), serial, time },
                );
            }
            ProximityState::Out => {
                tool.proximity_out(self, &tool::ProximityOutEvent { serial, time });
            }
        }
        tool.frame(self, time);
    }

    pub fn tablet_tool_axis<I: InputBackend>(&mut self, event: I::TabletToolAxisEvent) {
        self.user_activity(true);
        let Some(location) = self.tablet_location(&event) else { return };
        let time = event.time();
        self.pointer_motion_to(location, time);

        let tablet_seat = self.seat.tablet_seat();
        let Some(tool) = tablet_seat.get_tool(&event.tool()) else { return };
        let under = self.surface_under(location);
        let frame = axis_frame(&event);

        tool.axis(self, frame);
        tool.motion(self, under, &tool::MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        tool.frame(self, time);
    }

    pub fn tablet_tool_tip<I: InputBackend>(&mut self, event: I::TabletToolTipEvent) {
        let down = event.tip_state() == TabletToolTipState::Down;
        self.user_activity(down);
        let time = event.time();
        let serial = SERIAL_COUNTER.next_serial();

        if down && !self.lock.locked && !self.prompts.is_open() {
            let location = self.seat.get_pointer().unwrap().current_location();
            let (x, y) = (location.x.floor() as i32, location.y.floor() as i32);
            if let Some(con) = self.tree.window_at(x, y)
                && self.tree.focused(&Owner::User) != Some(con)
            {
                self.tree.focus(con, &Owner::User);
                self.apply_layout();
            }
        }

        let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else { return };
        match event.tip_state() {
            TabletToolTipState::Down => tool.down(self, &tool::DownEvent { serial, time }),
            TabletToolTipState::Up => tool.up(self, &tool::UpEvent { serial, time }),
        }
        tool.frame(self, time);
    }

    pub fn tablet_tool_button<I: InputBackend>(&mut self, event: I::TabletToolButtonEvent) {
        self.user_activity(event.button_state() == ButtonState::Pressed);
        let time = event.time();
        let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else { return };
        tool.button(
            self,
            &tool::ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                button: event.button(),
                state: event.button_state(),
                time,
            },
        );
        tool.frame(self, time);
    }
}

fn axis_frame<I: InputBackend, E: TabletToolEvent<I>>(event: &E) -> tool::AxisFrame {
    tool::AxisFrame {
        pressure: event.pressure_has_changed().then(|| event.pressure()),
        distance: event.distance_has_changed().then(|| event.distance()),
        tilt: event.tilt_has_changed().then(|| event.tilt()),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event.slider_has_changed().then(|| event.slider_position()),
        wheel: event.wheel_has_changed().then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
    }
}
