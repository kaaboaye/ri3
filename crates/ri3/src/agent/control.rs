//! Who works in a session: the agent, or the user for a while.
//!
//! The session's window is one of the user's windows, so their pointer passes over it and it gets their focus without
//! them meaning anything by it. They take control by doing something in it: pressing a key or a button, or scrolling.
//! Until then nothing of theirs reaches the session, not even where their pointer is. Control goes back when the window
//! loses the focus, or the pointer leaves it if it never had the focus, and after [`IDLE`] without any input, so a
//! window left focused does not keep the agent waiting forever.

use std::time::{Duration, Instant};

use smithay::backend::input::{Axis, ButtonState, InputTime, KeyState};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point};

use crate::backend::Backend;
use crate::state::Ri3;

/// Long enough to look something up or wait for a code on the phone.
const IDLE: Duration = Duration::from_secs(120);
/// Overrides [`IDLE`] in milliseconds, for tests.
const IDLE_ENV: &str = "RI3_CONTROL_IDLE_MS";

/// After how long without input the user loses control.
pub fn idle_limit() -> Duration {
    std::env::var(IDLE_ENV).ok().and_then(|v| v.parse().ok()).map_or(IDLE, Duration::from_millis)
}

/// Something the user did with the session's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UserInput {
    /// The window got or lost the keyboard focus.
    Focus(bool),
    /// Where the pointer is on the session's desktop, or that it left.
    Pointer(Option<(f64, f64)>),
    /// `modifier`: a key like Shift, which does nothing alone.
    Key { keycode: u32, pressed: bool, modifier: bool },
    Button { button: u32, pressed: bool },
    Scroll { horizontal: f64, vertical: f64 },
    /// NumLock and CapsLock of the user's keyboard.
    Locks { num: bool, caps: bool },
}

/// What that means for the session.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Effect {
    /// The user takes control.
    Take,
    GiveBack,
    Locks { num: bool, caps: bool },
    Pointer(f64, f64),
    Key { keycode: u32, pressed: bool },
    Button { button: u32, pressed: bool },
    Scroll { horizontal: f64, vertical: f64 },
}

#[derive(Default)]
pub struct UserControl {
    active: bool,
    focused: bool,
    pointer: Option<(f64, f64)>,
    /// Pressed modifiers the session does not know of yet.
    modifiers: Vec<u32>,
    /// What is pressed in the session.
    keys: Vec<u32>,
    buttons: Vec<u32>,
    locks: (bool, bool),
    last_input: Option<Instant>,
    /// The session's own NumLock and CapsLock, for afterwards.
    agents_locks: (bool, bool),
}

impl UserControl {
    /// Whether the user is in control: the agent has to wait.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// How long ago the user did something.
    pub fn idle(&self, now: Instant) -> Duration {
        self.last_input.map_or(Duration::ZERO, |at| now.saturating_duration_since(at))
    }

    fn input(&mut self, input: UserInput, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        match input {
            UserInput::Focus(focused) => {
                self.focused = focused;
                if !focused {
                    self.modifiers.clear();
                    self.give_back(&mut effects);
                }
            }
            UserInput::Pointer(position) => {
                self.pointer = position;
                match position {
                    Some((x, y)) if self.active => effects.push(Effect::Pointer(x, y)),
                    None if !self.focused => self.give_back(&mut effects),
                    _ => {}
                }
            }
            UserInput::Key { keycode, pressed: true, modifier: true } if !self.active => self.modifiers.push(keycode),
            UserInput::Key { keycode, pressed: true, .. } => {
                self.take(&mut effects);
                self.keys.push(keycode);
                effects.push(Effect::Key { keycode, pressed: true });
            }
            UserInput::Key { keycode, pressed: false, .. } => {
                self.modifiers.retain(|key| *key != keycode);
                if self.keys.extract_if(.., |key| *key == keycode).count() > 0 {
                    effects.push(Effect::Key { keycode, pressed: false });
                }
            }
            // On the bars beside the desktop there is nothing to click.
            UserInput::Button { pressed: true, .. } | UserInput::Scroll { .. } if self.pointer.is_none() => {}
            UserInput::Button { button, pressed: true } => {
                self.take(&mut effects);
                self.buttons.push(button);
                effects.push(Effect::Button { button, pressed: true });
            }
            UserInput::Button { button, pressed: false } => {
                if self.buttons.extract_if(.., |b| *b == button).count() > 0 {
                    effects.push(Effect::Button { button, pressed: false });
                }
            }
            UserInput::Scroll { horizontal, vertical } => {
                self.take(&mut effects);
                effects.push(Effect::Scroll { horizontal, vertical });
            }
            UserInput::Locks { num, caps } => {
                self.locks = (num, caps);
                if self.active {
                    effects.push(Effect::Locks { num, caps });
                }
            }
        }
        if self.active {
            self.last_input = Some(now);
        }
        effects
    }

    fn take(&mut self, effects: &mut Vec<Effect>) {
        if std::mem::replace(&mut self.active, true) {
            return;
        }
        effects.push(Effect::Take);
        effects.push(Effect::Locks { num: self.locks.0, caps: self.locks.1 });
        effects.extend(self.pointer.map(|(x, y)| Effect::Pointer(x, y)));
        effects.extend(self.modifiers.iter().map(|&keycode| Effect::Key { keycode, pressed: true }));
        self.keys.append(&mut self.modifiers);
    }

    /// Releases what the user holds down, and the session with it.
    fn give_back(&mut self, effects: &mut Vec<Effect>) {
        if !std::mem::replace(&mut self.active, false) {
            return;
        }
        effects.extend(self.buttons.drain(..).map(|button| Effect::Button { button, pressed: false }));
        effects.extend(self.keys.drain(..).map(|keycode| Effect::Key { keycode, pressed: false }));
        effects.push(Effect::GiveBack);
    }
}

impl Ri3 {
    /// The user did something with the session's window.
    pub fn user_input(&mut self, input: UserInput) {
        let effects = self.agent.control.input(input, Instant::now());
        self.apply_control(effects);
    }

    fn apply_control(&mut self, effects: Vec<Effect>) {
        let time = InputTime::now();
        for effect in effects {
            match effect {
                Effect::Take => {
                    let locks = self.seat.get_keyboard().unwrap().modifier_state();
                    self.agent.control.agents_locks = (locks.num_lock, locks.caps_lock);
                    self.show_who_is_in_control();
                    self.watch_idle();
                }
                Effect::GiveBack => {
                    let (num, caps) = self.agent.control.agents_locks;
                    self.set_key_locks(Some(num), Some(caps));
                    self.show_who_is_in_control();
                }
                Effect::Locks { num, caps } => self.set_key_locks(Some(num), Some(caps)),
                Effect::Pointer(x, y) => self.pointer_motion_to(Point::<f64, Logical>::from((x, y)), time),
                Effect::Key { keycode, pressed } => {
                    self.handle_key(keycode.into(), if pressed { KeyState::Pressed } else { KeyState::Released }, time)
                }
                Effect::Button { button, pressed } => {
                    self.pointer_button(button, if pressed { ButtonState::Pressed } else { ButtonState::Released }, time)
                }
                Effect::Scroll { horizontal, vertical } => {
                    let mut frame = AxisFrame::new(time);
                    for (axis, amount) in [(Axis::Horizontal, horizontal), (Axis::Vertical, vertical)] {
                        if amount != 0.0 {
                            frame = frame.value(axis, amount);
                        }
                    }
                    self.pointer_axis(frame);
                }
            }
        }
    }

    fn show_who_is_in_control(&self) {
        let user = self.agent.control.is_active();
        tracing::info!(user, "control of the session");
        if let (Backend::Nested(nested), Some(name)) = (&self.backend, &self.agent_name) {
            nested.set_title(&super::window_title(name, user));
        }
    }

    /// Gives control back once the user has not done anything for long.
    fn watch_idle(&mut self) {
        let _ = self.loop_handle.insert_source(Timer::from_duration(idle_limit()), |_, _, state| {
            let control = &mut state.agent.control;
            if !control.active {
                return TimeoutAction::Drop;
            }
            let left = idle_limit().saturating_sub(control.idle(Instant::now()));
            if !left.is_zero() {
                return TimeoutAction::ToDuration(left);
            }
            let mut effects = Vec::new();
            control.give_back(&mut effects);
            state.apply_control(effects);
            TimeoutAction::Drop
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What taking control starts with.
    const TAKE: [Effect; 2] = [Effect::Take, Effect::Locks { num: false, caps: false }];

    fn control(inputs: &[UserInput]) -> (UserControl, Vec<Effect>) {
        let mut control = UserControl::default();
        let effects = inputs.iter().flat_map(|input| control.input(*input, Instant::now())).collect();
        (control, effects)
    }

    fn key(keycode: u32, pressed: bool) -> UserInput {
        UserInput::Key { keycode, pressed, modifier: keycode == 50 }
    }

    #[test]
    fn passing_by_changes_nothing() {
        let (control, effects) = control(&[
            UserInput::Pointer(Some((5.0, 5.0))),
            UserInput::Focus(true),
            UserInput::Pointer(Some((9.0, 9.0))),
            key(50, true),
            key(50, false),
            UserInput::Focus(false),
            UserInput::Pointer(None),
        ]);
        assert!(!control.is_active());
        assert_eq!(effects, []);
    }

    #[test]
    fn a_click_takes_control_where_the_pointer_is() {
        let click = UserInput::Button { button: 1, pressed: true };
        let (control, effects) = control(&[UserInput::Focus(true), UserInput::Pointer(Some((5.0, 6.0))), click]);
        assert!(control.is_active());
        assert_eq!(effects[..2], TAKE);
        assert_eq!(effects[2..], [Effect::Pointer(5.0, 6.0), Effect::Button { button: 1, pressed: true }]);
    }

    #[test]
    fn clicks_beside_the_desktop_do_nothing() {
        let (control, effects) = control(&[UserInput::Focus(true), UserInput::Button { button: 1, pressed: true }]);
        assert!(!control.is_active() && effects.is_empty());
    }

    #[test]
    fn a_key_brings_the_modifiers_held_before() {
        let (_, effects) = control(&[UserInput::Focus(true), key(50, true), key(38, true)]);
        let pressed = |keycode| Effect::Key { keycode, pressed: true };
        assert_eq!(effects[..2], TAKE);
        assert_eq!(effects[2..], [pressed(50), pressed(38)]);
    }

    #[test]
    fn leaving_gives_control_back_and_releases_everything() {
        let (control, effects) = control(&[UserInput::Focus(true), key(38, true), UserInput::Focus(false), key(38, false)]);
        assert!(!control.is_active());
        assert_eq!(effects[3..], [Effect::Key { keycode: 38, pressed: false }, Effect::GiveBack]);
    }

    #[test]
    fn scrolling_without_the_focus_lasts_until_the_pointer_leaves() {
        let scroll = UserInput::Scroll { horizontal: 0.0, vertical: 1.0 };
        let (mut control, _) = control(&[UserInput::Pointer(Some((1.0, 1.0))), scroll]);
        assert!(control.is_active());
        assert_eq!(control.input(UserInput::Pointer(None), Instant::now()), [Effect::GiveBack]);
        assert!(!control.is_active());
    }
}
