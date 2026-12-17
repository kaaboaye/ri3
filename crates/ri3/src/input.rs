//! Input from backends (winit, libinput) to the seat.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyboardKeyEvent,
    PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
};
use ri3_config::config::Binding;
use smithay::backend::input::KeyState;
use smithay::input::keyboard::{FilterResult, Keysym, xkb};

use crate::backend::Backend;
use crate::bindings::KeyEvent;
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent, RelativeMotionEvent};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

use crate::state::Ri3;

/// What a key press does besides reaching the focused client.
enum KeyAction {
    Binding(Binding),
    /// Ctrl+Alt+F<n>: switch to VT n (when ri3 owns the seat).
    SwitchVt(i32),
    /// Ctrl+Alt+BackSpace: leave ri3 (when ri3 owns the seat), a way out while the config has no exit binding.
    Quit,
}

impl Ri3 {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        let Some(event) = self.picker_input(event) else { return };
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time(&event);
                let release = event.state() == KeyState::Released;
                let keyboard = self.seat.get_keyboard().unwrap();
                let owns_seat = matches!(self.backend, Backend::Udev(_));
                let action = keyboard.input::<Option<KeyAction>, _>(self, event.key_code(), event.state(), serial, time, |state, mods, handle| {
                    let raw_syms = handle.raw_syms();
                    if owns_seat && !release {
                        let sym = handle.modified_sym().raw();
                        if (xkb::keysyms::KEY_XF86Switch_VT_1..=xkb::keysyms::KEY_XF86Switch_VT_12).contains(&sym) {
                            return FilterResult::Intercept(Some(KeyAction::SwitchVt((sym - xkb::keysyms::KEY_XF86Switch_VT_1 + 1) as i32)));
                        }
                        if mods.ctrl && mods.alt && raw_syms.contains(&Keysym::BackSpace) {
                            return FilterResult::Intercept(Some(KeyAction::Quit));
                        }
                    }
                    let key = KeyEvent {
                        keycode: handle.raw_code().raw(),
                        raw_syms: &raw_syms,
                        modified_sym: handle.modified_sym(),
                        release,
                    };
                    if let Some(binding) = state.match_binding(&key, mods) {
                        FilterResult::Intercept(Some(KeyAction::Binding(binding)))
                    } else if !release && state.has_release_binding(&key, mods) {
                        FilterResult::Intercept(None)
                    } else {
                        FilterResult::Forward
                    }
                });
                self.update_bar_modifiers();
                match action {
                    Some(Some(KeyAction::Binding(binding))) => self.run_binding(&binding),
                    Some(Some(KeyAction::SwitchVt(vt))) => self.backend.change_vt(vt),
                    Some(Some(KeyAction::Quit)) => {
                        tracing::info!("Ctrl+Alt+BackSpace pressed, exiting");
                        self.loop_signal.stop();
                    }
                    _ => {}
                }
            }
            InputEvent::PointerMotion { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let current = pointer.current_location();
                let location = self.clamp_to_outputs(current, current + event.delta());
                let serial = SERIAL_COUNTER.next_serial();
                let under = self.surface_under(location);
                pointer.motion(self, under.clone(), &MotionEvent { location, serial, time: event.time() });
                let relative =
                    RelativeMotionEvent { delta: event.delta(), delta_unaccel: event.delta_unaccel(), time: event.time() };
                pointer.relative_motion(self, under, &relative);
                pointer.frame(self);
                // The pointer is drawn by the compositor on real hardware.
                self.needs_redraw = true;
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
                self.needs_redraw = true;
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

    /// `to` if it is on an output, else `to` moved back onto the output `from` is on, so the pointer stops at
    /// screen edges without gaps between outputs.
    fn clamp_to_outputs(&self, from: Point<f64, Logical>, to: Point<f64, Logical>) -> Point<f64, Logical> {
        let geometries: Vec<_> = self.space.outputs().filter_map(|o| self.space.output_geometry(o)).collect();
        if geometries.iter().any(|g| g.to_f64().contains(to)) {
            return to;
        }
        let Some(g) = geometries.iter().find(|g| g.to_f64().contains(from)).or(geometries.first()) else { return from };
        let max_x = (g.loc.x + g.size.w) as f64 - 1.0;
        let max_y = (g.loc.y + g.size.h) as f64 - 1.0;
        (to.x.clamp(g.loc.x as f64, max_x), to.y.clamp(g.loc.y as f64, max_y)).into()
    }
}
