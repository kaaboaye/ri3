//! Drawing tablet input (`zwp_tablet_manager_v2` / tablet-v2): stylus proximity, motion, pressure, tilt,
//! distance, rotation, slider, wheel, tip down/up and stylus buttons routed from libinput to the surface under
//! the stylus.
//!
//! Clients that bind a `zwp_tablet_seat_v2` receive only tablet tool events (their `wl_pointer` focus is cleared so
//! they never get duplicate samples). Surfaces without a tablet seat (such as terminals, bars, prompts, or ri3's
//! own titlebars and borders) receive emulated pointer motion and button clicks (`BTN_LEFT` on tip down/up,
//! `BTN_RIGHT`/`BTN_MIDDLE` on stylus buttons). The tool cursor is tracked separately so it never overwrites the
//! global pointer cursor.

use ri3_tree::Owner;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputBackend, ProximityState, TabletToolButtonEvent, TabletToolEvent,
    TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
};
use smithay::input::pointer::CursorImageStatus;
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait, tool};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::state::Ri3;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;

#[derive(Default)]
pub struct TabletState {
    in_proximity: bool,
    over_tablet_client: bool,
    tool_tip_down: bool,
    emulating_tip: bool,
    emulated_buttons: Vec<(u32, u32)>,
    showing_tool_cursor: bool,
    tool_cursor: Option<CursorImageStatus>,
}

impl TabletState {
    pub fn is_showing_tool_cursor(&self) -> bool {
        self.showing_tool_cursor
    }

    pub fn active_tool_cursor(&self) -> Option<CursorImageStatus> {
        self.showing_tool_cursor
            .then(|| self.tool_cursor.clone().unwrap_or_else(CursorImageStatus::default_named))
    }
}

impl Ri3 {
    /// Stores the cursor requested for the active tablet tool without clobbering the global pointer cursor.
    pub fn set_tablet_tool_cursor(&mut self, image: CursorImageStatus) {
        self.tablet.tool_cursor = Some(image);
        if self.tablet.in_proximity && self.tablet.over_tablet_client {
            self.tablet.showing_tool_cursor = true;
            self.apply_active_cursor();
        }
    }

    /// Restores the global pointer cursor once regular mouse motion takes over or the stylus leaves a tablet client.
    pub fn restore_pointer_cursor_from_tablet(&mut self) {
        if std::mem::take(&mut self.tablet.showing_tool_cursor) {
            self.apply_active_cursor();
        }
    }

    /// Maps a tablet tool's absolute coordinates onto the combined output layout.
    fn tablet_location<I: InputBackend, E: AbsolutePositionEvent<I>>(&self, event: &E) -> Option<Point<f64, Logical>> {
        let area: Rectangle<i32, Logical> =
            self.space.outputs().filter_map(|o| self.space.output_geometry(o)).reduce(|a, b| a.merge(b))?;
        Some(event.position_transformed(area.size) + area.loc.to_f64())
    }

    /// Returns the surface under `location` only if its client has a `zwp_tablet_tool_v2` for `tool` and ri3 is
    /// not running a prompt or mouse drag of its own.
    fn tablet_target(&self, tool: &tool::TabletToolHandle<Ri3>, location: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.prompts.is_open() || self.mouse_dragging() {
            return None;
        }
        let (surface, origin) = self.surface_under(location)?;
        let client = self.display_handle.get_client(surface.id()).ok()?;
        tool.client_tools(&client).next()?;
        Some((surface, origin))
    }

    pub fn tablet_tool_proximity<I: InputBackend>(&mut self, event: I::TabletToolProximityEvent) {
        self.user_activity(true);
        let Some(location) = self.tablet_location(&event) else { return };
        let time = event.time();

        let tablet_seat = self.seat.tablet_seat();
        let tablet_desc = TabletDescriptor::from(&event.device());
        let tablet = tablet_seat
            .get_tablet(&tablet_desc)
            .unwrap_or_else(|| tablet_seat.add_wp_tablet(&self.display_handle, &tablet_desc));
        let tool_desc = event.tool();
        let dh = self.display_handle.clone();
        let tool = tablet_seat.get_tool(&tool_desc).unwrap_or_else(|| tablet_seat.add_wp_tool(self, &dh, &tool_desc));
        let frame = axis_frame(&event);
        let serial = SERIAL_COUNTER.next_serial();

        match event.state() {
            ProximityState::In => {
                self.tablet.in_proximity = true;
                if let Some((surface, origin)) = (!self.tablet.emulating_tip)
                    .then(|| self.tablet_target(&tool, location))
                    .flatten()
                {
                    self.tablet.over_tablet_client = true;
                    self.move_cursor_without_pointer_focus(location, time);
                    tool.proximity_in(
                        self,
                        Some((surface, origin)),
                        tablet,
                        &tool::ProximityInEvent { location, axis: Some(frame), serial, time },
                    );
                    tool.frame(self, time);
                    if self.tablet.tool_cursor.is_some() {
                        self.tablet.showing_tool_cursor = true;
                        self.apply_active_cursor();
                    }
                } else {
                    self.tablet.over_tablet_client = false;
                    self.restore_pointer_cursor_from_tablet();
                    self.pointer_motion_to(location, time);
                }
            }
            ProximityState::Out => {
                self.tablet.in_proximity = false;
                let was_tablet = std::mem::take(&mut self.tablet.over_tablet_client);
                self.tablet.tool_cursor = None;
                self.restore_pointer_cursor_from_tablet();
                if std::mem::take(&mut self.tablet.emulating_tip) {
                    self.pointer_button(BTN_LEFT, ButtonState::Released, time);
                }
                for (_, ptr_btn) in std::mem::take(&mut self.tablet.emulated_buttons) {
                    self.pointer_button(ptr_btn, ButtonState::Released, time);
                }
                if std::mem::take(&mut self.tablet.tool_tip_down) {
                    tool.up(self, &tool::UpEvent { serial, time });
                }
                if was_tablet {
                    tool.proximity_out(self, &tool::ProximityOutEvent { serial, time });
                    tool.frame(self, time);
                }
            }
        }
    }

    pub fn tablet_tool_axis<I: InputBackend>(&mut self, event: I::TabletToolAxisEvent) {
        self.user_activity(true);
        let Some(location) = self.tablet_location(&event) else { return };
        let time = event.time();

        let tablet_seat = self.seat.tablet_seat();
        let Some(tool) = tablet_seat.get_tool(&event.tool()) else { return };
        let frame = axis_frame(&event);

        if self.tablet.emulating_tip {
            self.pointer_motion_to(location, time);
            return;
        }
        if self.tablet.tool_tip_down {
            // DownGrab keeps delivering events to the grabbed tablet surface even if the stylus moves off it.
            self.move_cursor_without_pointer_focus(location, time);
            let under = self.tablet_target(&tool, location);
            tool.axis(self, frame);
            tool.motion(self, under, &tool::MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
            tool.frame(self, time);
            return;
        }

        if let Some((surface, origin)) = self.tablet_target(&tool, location) {
            self.move_cursor_without_pointer_focus(location, time);
            let serial = SERIAL_COUNTER.next_serial();
            if !self.tablet.over_tablet_client {
                self.tablet.over_tablet_client = true;
                let tablet_desc = TabletDescriptor::from(&event.device());
                let tablet = tablet_seat
                    .get_tablet(&tablet_desc)
                    .unwrap_or_else(|| tablet_seat.add_wp_tablet(&self.display_handle, &tablet_desc));
                tool.proximity_in(
                    self,
                    Some((surface, origin)),
                    tablet,
                    &tool::ProximityInEvent { location, axis: Some(frame), serial, time },
                );
                if self.tablet.tool_cursor.is_some() {
                    self.tablet.showing_tool_cursor = true;
                    self.apply_active_cursor();
                }
            } else {
                tool.axis(self, frame);
                tool.motion(self, Some((surface, origin)), &tool::MotionEvent { location, serial, time });
            }
            tool.frame(self, time);
        } else {
            if std::mem::take(&mut self.tablet.over_tablet_client) {
                tool.proximity_out(self, &tool::ProximityOutEvent { serial: SERIAL_COUNTER.next_serial(), time });
                tool.frame(self, time);
                self.restore_pointer_cursor_from_tablet();
            }
            self.pointer_motion_to(location, time);
        }
    }

    pub fn tablet_tool_tip<I: InputBackend>(&mut self, event: I::TabletToolTipEvent) {
        let down = event.tip_state() == TabletToolTipState::Down;
        self.user_activity(down);
        let time = event.time();
        let serial = SERIAL_COUNTER.next_serial();

        if down {
            if self.tablet.over_tablet_client && !self.prompts.is_open() && !self.mouse_dragging() {
                if !self.lock.locked {
                    let location = self.seat.get_pointer().unwrap().current_location();
                    let (x, y) = (location.x.floor() as i32, location.y.floor() as i32);
                    if let Some(con) = self.tree.window_at(x, y)
                        && self.tree.focused(&Owner::User) != Some(con)
                    {
                        self.tree.focus(con, &Owner::User);
                        self.apply_layout();
                    }
                }
                if let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) {
                    self.tablet.tool_tip_down = true;
                    tool.down(self, &tool::DownEvent { serial, time });
                    tool.frame(self, time);
                }
            } else {
                self.tablet.emulating_tip = true;
                self.pointer_button(BTN_LEFT, ButtonState::Pressed, time);
            }
        } else {
            if std::mem::take(&mut self.tablet.emulating_tip) {
                self.pointer_button(BTN_LEFT, ButtonState::Released, time);
            }
            if std::mem::take(&mut self.tablet.tool_tip_down)
                && let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool())
            {
                tool.up(self, &tool::UpEvent { serial, time });
                tool.frame(self, time);
            }
        }
    }

    pub fn tablet_tool_button<I: InputBackend>(&mut self, event: I::TabletToolButtonEvent) {
        let pressed = event.button_state() == ButtonState::Pressed;
        self.user_activity(pressed);
        let time = event.time();
        let code = event.button();

        if !pressed
            && let Some(idx) = self.tablet.emulated_buttons.iter().position(|(stylus, _)| *stylus == code)
        {
            let (_, ptr_btn) = self.tablet.emulated_buttons.remove(idx);
            self.pointer_button(ptr_btn, ButtonState::Released, time);
            return;
        }

        if self.tablet.over_tablet_client && !self.tablet.emulating_tip {
            let Some(tool) = self.seat.tablet_seat().get_tool(&event.tool()) else { return };
            tool.button(
                self,
                &tool::ButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    button: code,
                    state: event.button_state(),
                    time,
                },
            );
            tool.frame(self, time);
        } else if pressed
            && let Some(ptr_btn) = emulate_stylus_button(code)
        {
            self.tablet.emulated_buttons.push((code, ptr_btn));
            self.pointer_button(ptr_btn, ButtonState::Pressed, time);
        }
    }
}

fn emulate_stylus_button(code: u32) -> Option<u32> {
    match code {
        BTN_STYLUS => Some(BTN_RIGHT),
        BTN_STYLUS2 => Some(BTN_MIDDLE),
        _ => None,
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
