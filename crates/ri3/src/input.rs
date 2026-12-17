//! Input from backends (winit, libinput) to the seat.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyboardKeyEvent,
    PointerAxisEvent, PointerButtonEvent,
};
use ri3_config::config::Binding;
use smithay::backend::input::KeyState;
use smithay::input::keyboard::FilterResult;

use crate::bindings::KeyEvent;
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::utils::SERIAL_COUNTER;

use crate::state::Ri3;

impl Ri3 {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time(&event);
                let release = event.state() == KeyState::Released;
                let keyboard = self.seat.get_keyboard().unwrap();
                let action = keyboard.input::<Option<Binding>, _>(self, event.key_code(), event.state(), serial, time, |state, mods, handle| {
                    let raw_syms = handle.raw_syms();
                    let key = KeyEvent {
                        keycode: handle.raw_code().raw(),
                        raw_syms: &raw_syms,
                        modified_sym: handle.modified_sym(),
                        release,
                    };
                    if let Some(binding) = state.match_binding(&key, mods) {
                        FilterResult::Intercept(Some(binding))
                    } else if !release && state.has_release_binding(&key, mods) {
                        FilterResult::Intercept(None)
                    } else {
                        FilterResult::Forward
                    }
                });
                self.update_bar_modifiers();
                if let Some(Some(binding)) = action {
                    self.run_binding(&binding);
                }
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let Some(output) = self.space.outputs().next().cloned() else { return };
                let Some(geo) = self.space.output_geometry(&output) else { return };
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                let under = self.surface_under(pos);
                pointer.motion(self, under, &MotionEvent { location: pos, serial, time: event.time() });
                pointer.frame(self);
            }
            InputEvent::PointerButton { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let serial = SERIAL_COUNTER.next_serial();
                if event.state() == ButtonState::Pressed && !pointer.is_grabbed() && !self.layer_click(pointer.current_location()) {
                    let target = self.space.element_under(pointer.current_location()).map(|(w, _)| w.clone());
                    if let Some(window) = target {
                        self.focus_window(&window);
                    }
                }
                pointer.button(
                    self,
                    &ButtonEvent { button: event.button_code(), state: event.state(), serial, time: event.time() },
                );
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                let source = event.source();
                let mut frame = AxisFrame::new(event.time()).source(source);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let amount = event
                        .amount(axis)
                        .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                    if amount != 0.0 {
                        frame = frame.value(axis, amount);
                        if let Some(discrete) = event.amount_v120(axis) {
                            frame = frame.v120(axis, discrete as i32);
                        }
                    }
                    if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}
