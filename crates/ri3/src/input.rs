//! Input from backends (winit, libinput) to the seat. Real devices and the Computer Use actions of agent
//! sessions go through the same entry points ([`Ri3::handle_key`] and the pointer functions in `mouse.rs`),
//! so bindings, the session lock, focus-follows-mouse and drags behave the same for both.

use ri3_config::config::Binding;
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent as _,
    GestureSwipeUpdateEvent as _, InputBackend, InputEvent, InputTime, KeyState, KeyboardKeyEvent, PointerAxisEvent,
    PointerButtonEvent, PointerMotionEvent, TouchSlot,
};
use smithay::input::keyboard::{FilterResult, KeyboardSource, Keycode, Keysym, ModifiersState, xkb};
use smithay::input::pointer::{
    AxisFrame, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, PointerHandle,
};
use smithay::input::touch::{DownEvent as TouchDownEvent, MotionEvent as TouchMotionEvent, UpEvent as TouchUpEvent};
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};

use crate::backend::Backend;
use crate::bindings::{KeyEvent, current_modifiers};
use crate::prompt::Key;
use crate::app_shortcuts::trigger::modifier_of;
use crate::state::Ri3;

/// What a key press does besides reaching the focused client.
enum KeyAction {
    Binding(Binding),
    /// Ctrl+Alt+F<n>: switch to VT n (when ri3 owns the seat).
    SwitchVt(i32),
    /// Ctrl+Alt+BackSpace: leave ri3 (when ri3 owns the seat), a way out while the config has no exit binding.
    Quit,
    /// A key pressed during a mouse drag cancels it (like i3) and goes nowhere else.
    CancelDrag,
    /// Super+Escape: takes keys back from a shortcut-inhibiting window, stops active RemoteDesktop control, or
    /// releases active InputCapture.
    WayOut,
    /// Super+Escape pressed while InputCapture is actively capturing.
    ReleaseCapture,
    /// A key intercepted by an active InputCapture session (evdev keycode).
    CapturedKey(u32),
    /// A key for the question on the screen.
    Prompt(Key),
    /// The shortcut of an app (app id and shortcut id).
    Shortcut(String, String),
}

impl Ri3 {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        match event {
            InputEvent::Keyboard { event, .. } => {
                self.use_real_keyboard();
                self.timings.input(Event::time(&event));
                self.handle_key(event.key_code(), event.state(), Event::time(&event));
                self.timings.handled();
            }
            InputEvent::PointerMotion { event, .. } => {
                self.frame_clock.last_action = None;
                let delta = event.delta();
                self.pointer_motion_relative(delta, event.delta_unaccel(), event.time());
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                self.frame_clock.last_action = None;
                let Some(output) = self.space.outputs().next().cloned() else { return };
                let Some(geo) = self.space.output_geometry(&output) else { return };
                let pos = event.position_transformed(geo.size) + geo.loc.to_f64();
                self.pointer_motion_to(pos, event.time());
            }
            InputEvent::PointerButton { event, .. } => {
                self.timings.input(event.time());
                self.pointer_button(event.button_code(), event.state(), event.time());
                self.timings.handled();
            }
            InputEvent::PointerAxis { event, .. } => {
                self.frame_clock.last_action = None;
                use smithay::backend::input::Device;
                let factor = self.scroll_factor(&event.device().id());
                let source = event.source();
                let mut frame = AxisFrame::new(event.time()).source(source);
                for axis in [Axis::Horizontal, Axis::Vertical] {
                    let amount = factor
                        * event.amount(axis).unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
                    if amount != 0.0 {
                        frame = frame.value(axis, amount);
                        if let Some(discrete) = event.amount_v120(axis) {
                            frame = frame.v120(axis, (discrete * factor) as i32);
                        }
                    }
                    if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                        frame = frame.stop(axis);
                    }
                }
                self.pointer_axis(frame);
            }
            InputEvent::GestureSwipeBegin { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_swipe_begin(state, &GestureSwipeBeginEvent { serial, time, fingers: event.fingers() });
            }),
            InputEvent::GestureSwipeUpdate { event } => self.gesture(event.time(), |pointer, state, _, time| {
                pointer.gesture_swipe_update(state, &GestureSwipeUpdateEvent { time, delta: event.delta() });
            }),
            InputEvent::GestureSwipeEnd { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_swipe_end(state, &GestureSwipeEndEvent { serial, time, cancelled: event.cancelled() });
            }),
            InputEvent::GesturePinchBegin { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_pinch_begin(state, &GesturePinchBeginEvent { serial, time, fingers: event.fingers() });
            }),
            InputEvent::GesturePinchUpdate { event } => self.gesture(event.time(), |pointer, state, _, time| {
                let (delta, scale, rotation) = (event.delta(), event.scale(), event.rotation());
                pointer.gesture_pinch_update(state, &GesturePinchUpdateEvent { time, delta, scale, rotation });
            }),
            InputEvent::GesturePinchEnd { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_pinch_end(state, &GesturePinchEndEvent { serial, time, cancelled: event.cancelled() });
            }),
            InputEvent::GestureHoldBegin { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_hold_begin(state, &GestureHoldBeginEvent { serial, time, fingers: event.fingers() });
            }),
            InputEvent::GestureHoldEnd { event } => self.gesture(event.time(), |pointer, state, serial, time| {
                pointer.gesture_hold_end(state, &GestureHoldEndEvent { serial, time, cancelled: event.cancelled() });
            }),
            InputEvent::TabletToolProximity { event } => self.tablet_tool_proximity::<I>(event),
            InputEvent::TabletToolAxis { event } => self.tablet_tool_axis::<I>(event),
            InputEvent::TabletToolTip { event } => self.tablet_tool_tip::<I>(event),
            InputEvent::TabletToolButton { event } => self.tablet_tool_button::<I>(event),
            // Not handled yet, but the user is there.
            InputEvent::TouchDown { .. } => self.user_activity(true),
            _ => {}
        }
    }

    /// A touchpad gesture, for the client under the pointer (`pointer-gestures`). Not while a drag of ri3's own holds the
    /// pointer.
    fn gesture(&mut self, time: InputTime, send: impl FnOnce(&PointerHandle<Ri3>, &mut Ri3, Serial, InputTime)) {
        self.user_activity(true);
        if self.mouse_dragging() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        send(&pointer, self, SERIAL_COUNTER.next_serial(), time);
    }

    /// A key press or release: bindings of the active mode (none while the session is locked), else the
    /// focused client.
    pub fn handle_key(&mut self, keycode: Keycode, key_state: KeyState, time: InputTime) {
        if key_state == KeyState::Pressed {
            self.frame_clock.last_action = Some(crate::frames::frame_time());
        }
        let serial = SERIAL_COUNTER.next_serial();
        let release = key_state == KeyState::Released;
        let from_remote = self.remote_desktop.injecting;
        let capturing = !from_remote && !self.lock.locked && self.input_capture.is_capturing();
        self.user_activity(!release);
        if !capturing && self.shortcut_key(keycode, key_state, time) {
            return;
        }
        let keyboard = self.seat.get_keyboard().unwrap();
        let locks = keyboard.modifier_state();
        let owns_seat = matches!(self.backend, Backend::Udev(_)) && !from_remote;
        let locked = self.lock.locked;
        let dragging = self.mouse_dragging();
        let mut cancel_drop = false;
        let shortcuts = self.shortcuts_wanted();
        let inhibited = shortcuts.is_some_and(|(_, has_them)| has_them);
        let handled = keyboard.input_intercept(KeyboardSource::MAIN, self, keycode, key_state, |state, mods, handle| {
            let raw_syms = handle.raw_syms();
            if owns_seat && !release {
                let sym = handle.modified_sym().raw();
                if (xkb::keysyms::KEY_XF86Switch_VT_1..=xkb::keysyms::KEY_XF86Switch_VT_12).contains(&sym) {
                    return FilterResult::Intercept(Some(KeyAction::SwitchVt((sym - xkb::keysyms::KEY_XF86Switch_VT_1 + 1) as i32)));
                }
                // Not while locked: on a console login, leaving ri3 would leave the user's shell open.
                if !locked && mods.ctrl && mods.alt && raw_syms.contains(&Keysym::BackSpace) {
                    return FilterResult::Intercept(Some(KeyAction::Quit));
                }
            }
            if locked {
                return FilterResult::Forward;
            }
            if capturing {
                if !release && is_way_out(&raw_syms, mods) {
                    return FilterResult::Intercept(Some(KeyAction::ReleaseCapture));
                }
                let evdev = handle.raw_code().raw().saturating_sub(8);
                return FilterResult::Intercept(Some(KeyAction::CapturedKey(evdev)));
            }
            if state.prompts.is_open() {
                if release {
                    // Nobody has the focus, but a key pressed before the question came is up now.
                    return FilterResult::Forward;
                }
                let sym = handle.modified_sym();
                let plain = raw_syms.first().copied().unwrap_or(sym);
                let code = handle.raw_code().raw();
                return FilterResult::Intercept(Some(KeyAction::Prompt(Key { code, sym, plain, modifiers: current_modifiers(mods) })));
            }
            if state.drag.is_active() && !release && raw_syms.contains(&Keysym::Escape) {
                cancel_drop = true;
                // An X11 app has to end its side itself.
                return if state.drag.is_from_x11() { FilterResult::Forward } else { FilterResult::Intercept(None) };
            }
            let key = KeyEvent {
                keycode: handle.raw_code().raw(),
                raw_syms: &raw_syms,
                modified_sym: handle.modified_sym(),
                release,
            };
            let shortcut = |state: &Ri3| state.match_shortcut(&key, mods, inhibited).map(|(app, id)| KeyAction::Shortcut(app, id));
            if dragging {
                // Modifiers may change (e.g. the swap modifier), other keys cancel the drag.
                let is_modifier = raw_syms.iter().any(|s| is_modifier_keysym(*s));
                return match (release, is_modifier) {
                    (_, true) => FilterResult::Forward,
                    (false, false) => FilterResult::Intercept(Some(shortcut(state).unwrap_or(KeyAction::CancelDrag))),
                    (true, false) => FilterResult::Intercept(None),
                };
            }
            if let Some(binding) = state.match_binding(&key, mods, inhibited) {
                FilterResult::Intercept(Some(KeyAction::Binding(binding)))
            } else if !from_remote
                && !release
                && is_way_out(&raw_syms, mods)
                && (shortcuts.is_some() || state.remote_desktop.is_active())
            {
                FilterResult::Intercept(Some(KeyAction::WayOut))
            } else if !release && state.has_release_binding(&key, mods, inhibited) {
                FilterResult::Intercept(None)
            } else if let Some(action) = shortcut(state) {
                FilterResult::Intercept(Some(action))
            } else {
                FilterResult::Forward
            }
        });
        let action = match handled {
            Some((FilterResult::Intercept(action), _)) => action,
            Some((FilterResult::Forward, mods_changed)) => {
                // An input method must not see the password.
                if locked || !self.input_method_takes_key(keycode, key_state, time, mods_changed) {
                    keyboard.input_forward(self, keycode, key_state, serial, time, mods_changed);
                }
                None
            }
            None => None,
        };
        self.update_bar_modifiers();
        if cancel_drop {
            self.cancel_drag();
        }
        match action {
            Some(KeyAction::Binding(binding)) => self.run_binding(&binding, None),
            Some(KeyAction::SwitchVt(vt)) => self.backend.change_vt(vt),
            Some(KeyAction::Quit) => {
                tracing::info!("Ctrl+Alt+BackSpace pressed, exiting");
                self.loop_signal.stop();
            }
            Some(KeyAction::CancelDrag) => self.cancel_mouse_drag(),
            Some(KeyAction::ReleaseCapture) => {
                tracing::info!("Super+Escape: releasing active input capture");
                self.deactivate_input_capture(true);
            }
            Some(KeyAction::CapturedKey(evdev)) => {
                self.input_capture_forward_key(evdev, !release);
            }
            Some(KeyAction::WayOut) => {
                if self.shortcuts_wanted().is_some_and(|(_, has_them)| has_them) {
                    self.toggle_shortcuts();
                } else if self.remote_desktop.is_active() {
                    tracing::info!("Super+Escape: stopping active remote desktop control");
                    self.end_all_remote_desktop("stopped with Super+Escape");
                } else {
                    self.toggle_shortcuts();
                }
            }
            Some(KeyAction::Prompt(key)) => {
                if modifier_of(key.plain) == 0 {
                    // Its release must not reach the window that has the focus afterwards.
                    self.forget_pressed_key(keycode);
                }
                self.prompt_key(key);
            }
            Some(KeyAction::Shortcut(app_id, id)) => self.press_shortcut(&app_id, &id, self.app_shortcuts.last_key()),
            _ if release => self.prompt_key_released(keycode.raw()),
            _ => {}
        }
        if !release && self.app_shortcuts.holds_key(keycode.raw()) {
            // With CapsLock or NumLock as the key of a shortcut, pressing it locks nothing.
            let now = self.seat.get_keyboard().unwrap().modifier_state();
            if (now.num_lock, now.caps_lock) != (locks.num_lock, locks.caps_lock) {
                self.set_key_locks(Some(locks.num_lock), Some(locks.caps_lock));
            }
        }
    }

    /// `to` if it is on an output, else `to` moved back onto the output `from` is on, so the pointer stops at
    /// screen edges without gaps between outputs.
    pub fn clamp_to_outputs(&self, from: Point<f64, Logical>, to: Point<f64, Logical>) -> Point<f64, Logical> {
        let geometries: Vec<_> = self.space.outputs().filter_map(|o| self.space.output_geometry(o)).collect();
        if geometries.iter().any(|g| g.to_f64().contains(to)) {
            return to;
        }
        let Some(g) = geometries.iter().find(|g| g.to_f64().contains(from)).or(geometries.first()) else { return from };
        let max_x = (g.loc.x + g.size.w) as f64 - 1.0;
        let max_y = (g.loc.y + g.size.h) as f64 - 1.0;
        (to.x.clamp(g.loc.x as f64, max_x), to.y.clamp(g.loc.y as f64, max_y)).into()
    }

    /// Touch input on the seat (used by RemoteDesktop portal touch injection).
    pub fn touch_down(&mut self, slot: u32, location: Point<f64, Logical>, time: InputTime) {
        self.user_activity(true);
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(location);
        let serial = SERIAL_COUNTER.next_serial();
        touch.down(self, under, &TouchDownEvent { slot: TouchSlot::from(Some(slot)), location, serial, time });
    }

    pub fn touch_motion(&mut self, slot: u32, location: Point<f64, Logical>, time: InputTime) {
        self.user_activity(true);
        let Some(touch) = self.seat.get_touch() else { return };
        let under = self.surface_under(location);
        touch.motion(self, under, &TouchMotionEvent { slot: TouchSlot::from(Some(slot)), location, time });
    }

    pub fn touch_up(&mut self, slot: u32, time: InputTime) {
        self.user_activity(false);
        let Some(touch) = self.seat.get_touch() else { return };
        let serial = SERIAL_COUNTER.next_serial();
        touch.up(self, &TouchUpEvent { slot: TouchSlot::from(Some(slot)), serial, time });
    }

    pub fn touch_cancel(&mut self) {
        if let Some(touch) = self.seat.get_touch() {
            touch.cancel(self);
        }
    }

    pub fn touch_frame(&mut self) {
        if let Some(touch) = self.seat.get_touch() {
            touch.frame(self);
        }
    }
}

/// Super+Escape, and no other modifier.
fn is_way_out(syms: &[Keysym], mods: &ModifiersState) -> bool {
    syms.contains(&Keysym::Escape) && mods.logo && !(mods.ctrl || mods.alt || mods.shift)
}

fn is_modifier_keysym(sym: Keysym) -> bool {
    matches!(
        sym,
        Keysym::Shift_L
            | Keysym::Shift_R
            | Keysym::Control_L
            | Keysym::Control_R
            | Keysym::Alt_L
            | Keysym::Alt_R
            | Keysym::Super_L
            | Keysym::Super_R
            | Keysym::Meta_L
            | Keysym::Meta_R
            | Keysym::Hyper_L
            | Keysym::Hyper_R
            | Keysym::ISO_Level3_Shift
            | Keysym::Mode_switch
            | Keysym::Caps_Lock
            | Keysym::Num_Lock
    )
}
