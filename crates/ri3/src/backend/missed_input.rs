//! What the user typed and did with the mouse while one ri3 took over from another.
//!
//! The kernel keeps the events of an open input device until somebody reads them, and `ri3-session` keeps the devices
//! open. But libinput starts with the state a device has when it gets it: it drops what happened before, and never
//! tells of the release of a key that was down already. So ri3 reads the events itself first, and handles them once
//! the windows are back ([`Ri3::catch_up_on_input`]).
//!
//! The kernel also drops key events that wait to be read whenever somebody asks which keys are down, as libinput does
//! first. So ri3 has another look afterwards: a key that went down in between still is ([`MissedInput::look_again`]).
//!
//! A key that is still down by then counts as typed and released, so it does not stick in an app. Modifiers stay down
//! until they are up for real, which ri3 has to look up itself.

use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::{Duration, Instant};

use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::reexports::rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use smithay::reexports::rustix::io::{read, retry_on_intr};
use smithay::reexports::rustix::ioctl::{Opcode, Updater, ioctl, opcode};
use smithay::utils::{Clock, Monotonic};

use crate::backend::Backend;
use crate::input_config::is_mouse;
use crate::state::Ri3;

const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL_HI_RES: u16 = 0x0c;
const REL_WHEEL_HI_RES: u16 = 0x0b;
/// Keyboard keys have the codes below, mouse buttons the ones in the range.
const KEYS_END: u16 = 0x100;
const MOUSE_BUTTONS: std::ops::Range<u16> = 0x110..0x118;
/// Both Ctrl, Shift, Alt and Super keys.
const MODIFIERS: [u16; 8] = [29, 97, 42, 54, 56, 100, 125, 126];
/// xkb's numbers for keys are larger by this.
const XKB_OFFSET: u32 = 8;

/// `EVIOCGKEY`: which keys of a device are down, one bit each.
type KeyBits = [u8; 96];
const GET_KEYS: Opcode = opcode::read::<KeyBits>(b'E', 0x18);

/// How often to look whether a modifier is still down, and for how long.
const MODIFIER_CHECK: Duration = Duration::from_millis(10);
const MODIFIER_LIMIT: Duration = Duration::from_secs(10);

/// The kernel's `struct input_event`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}

#[derive(Debug, Clone, PartialEq)]
struct Event {
    /// Microseconds, on the monotonic clock.
    at: u64,
    /// The device's name, like `event4`.
    device: String,
    kind: u16,
    code: u16,
    value: i32,
}

#[derive(Default)]
pub struct MissedInput {
    events: Vec<Event>,
    /// Modifiers that were down when their device was opened.
    held: Vec<HeldKey>,
    /// Devices with the keys that were down when their events were read.
    opened: Vec<(String, OwnedFd, KeyBits)>,
}

struct HeldKey {
    name: String,
    device: OwnedFd,
    key: u16,
}

/// Which keys of a device are down. Forgets key events nobody read yet.
fn keys_down(device: &OwnedFd) -> Option<KeyBits> {
    let mut bits: KeyBits = [0; 96];
    // Safety: the kernel fills in as many bytes as the request says, which is the size of the array.
    unsafe { ioctl(device, Updater::<GET_KEYS, _>::new(&mut bits)) }.ok()?;
    Some(bits)
}

fn is_down(bits: &KeyBits, key: u16) -> bool {
    bits[usize::from(key / 8)] & (1 << (key % 8)) != 0
}

fn has_unread(device: &OwnedFd) -> bool {
    poll(&mut [PollFd::new(device, PollFlags::IN)], Some(&Timespec::default())).is_ok_and(|n| n > 0)
}

impl MissedInput {
    /// Reads what a device has to say, before libinput gets it.
    pub fn take_from(&mut self, path: &Path, device: &OwnedFd) {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
        // It must not wait for the next event. libinput wants it like this, too.
        let flags = fcntl_getfl(device).unwrap_or(OFlags::RDWR);
        if !flags.contains(OFlags::NONBLOCK) && fcntl_setfl(device, flags | OFlags::NONBLOCK).is_err() {
            return;
        }
        const SIZE: usize = size_of::<RawEvent>();
        let mut buffer = [0u8; SIZE * 64];
        while let Ok(count @ 1..) = retry_on_intr(|| read(device, &mut buffer)) {
            for bytes in buffer[..count].as_chunks::<SIZE>().0 {
                // Safety: plain numbers, any of which are valid.
                let event: RawEvent = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
                let at = event.time.tv_sec as u64 * 1_000_000 + event.time.tv_usec as u64;
                let wanted = match event.kind {
                    EV_KEY => event.value != 2 && (event.code < KEYS_END || MOUSE_BUTTONS.contains(&event.code)),
                    EV_REL => [REL_X, REL_Y, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES].contains(&event.code),
                    _ => false,
                };
                if wanted {
                    let RawEvent { kind, code, value, .. } = event;
                    self.events.push(Event { at, device: name.into(), kind, code, value });
                }
            }
        }
        let Some(down) = keys_down(device) else { return };
        for key in MODIFIERS.into_iter().filter(|key| is_down(&down, *key)) {
            self.hold(name, device, key);
        }
        if let Ok(device) = device.try_clone() {
            self.opened.push((name.into(), device, down));
        }
    }

    fn hold(&mut self, name: &str, device: &OwnedFd, key: u16) {
        if let Ok(device) = device.try_clone() {
            self.held.push(HeldKey { name: name.into(), device, key });
        }
    }

    /// Finds keys that went down while libinput opened the devices. From now on libinput tells about new ones. Returns
    /// ri3's own descriptors of the devices, which have done their job: closing them can take long (see
    /// `crate::backend::udev::close_spare_devices`).
    #[must_use]
    pub fn look_again(&mut self) -> Vec<OwnedFd> {
        let at = Duration::from(Clock::<Monotonic>::new().now()).as_micros() as u64;
        let mut spare = Vec::new();
        for (name, device, before) in std::mem::take(&mut self.opened) {
            // Events that wait now are libinput's, and looking would lose them.
            if let Some(now) = (!has_unread(&device)).then(|| keys_down(&device)).flatten() {
                let new = (0..KEYS_END).chain(MOUSE_BUTTONS).filter(|key| is_down(&now, *key) && !is_down(&before, *key));
                for key in new {
                    self.events.push(Event { at, device: name.clone(), kind: EV_KEY, code: key, value: 1 });
                    if MODIFIERS.contains(&key) {
                        self.hold(&name, &device, key);
                    }
                }
            }
            spare.push(device);
        }
        spare
    }

    /// All events in their order, and the modifiers that are still down. Every key and button goes up again, except for
    /// those modifiers.
    fn finish(mut self) -> (Vec<Event>, Vec<HeldKey>) {
        self.events.sort_by_key(|e| e.at);
        let mut down: Vec<Event> = Vec::new();
        let mut complete = Vec::new();
        for event in self.events {
            if event.kind == EV_KEY {
                let same = |e: &Event| e.device == event.device && e.code == event.code;
                if event.value == 0 {
                    // The press went to the previous ri3, which ended its part of it.
                    let Some(press) = down.iter().position(same) else { continue };
                    down.swap_remove(press);
                } else {
                    down.push(event.clone());
                }
            }
            complete.push(event);
        }
        // Modifiers go up last, they belong to the keys typed with them.
        down.sort_by_key(|e| MODIFIERS.contains(&e.code));
        let mut held = self.held;
        let is_held = |held: &[HeldKey], e: &Event| held.iter().any(|h| h.name == e.device && h.key == e.code);
        // Held since before: their press is missing.
        let pressed: Vec<(String, u16)> = down.iter().map(|e| (e.device.clone(), e.code)).collect();
        let first = complete.first().map_or(0, |e| e.at);
        for key in held.iter().filter(|h| !pressed.contains(&(h.name.clone(), h.key))) {
            complete.insert(0, Event { at: first, device: key.name.clone(), kind: EV_KEY, code: key.key, value: 1 });
        }
        let end = complete.last().map_or(0, |e| e.at);
        for press in down.iter().filter(|e| !is_held(&held, e)) {
            complete.push(Event { at: end, value: 0, ..press.clone() });
        }
        held.retain(|h| complete.iter().any(|e| e.device == h.name && e.code == h.key));
        (complete, held)
    }
}

impl Ri3 {
    /// Handles what the user did since the previous ri3 ended.
    pub fn catch_up_on_input(&mut self, missed: MissedInput) {
        let (events, held) = missed.finish();
        if !events.is_empty() {
            tracing::info!(events = events.len(), held = held.len(), "catching up on input");
        }
        for event in events {
            self.missed_event(&event);
        }
        if !held.is_empty() {
            self.watch_held_keys(held);
        }
    }

    fn missed_event(&mut self, event: &Event) {
        let Event { device, kind, code, value, .. } = event;
        let time = if event.at == 0 { InputTime::now() } else { InputTime::from_micros(event.at) };
        match *kind {
            EV_KEY if *code < KEYS_END => {
                self.keyboard_device_used(device);
                let state = if *value == 0 { KeyState::Released } else { KeyState::Pressed };
                self.handle_key((u32::from(*code) + XKB_OFFSET).into(), state, time);
            }
            // Touchpads speak another language.
            _ if !self.is_mouse(device) => {}
            EV_KEY => {
                let state = if *value == 0 { ButtonState::Released } else { ButtonState::Pressed };
                self.pointer_button(u32::from(*code), state, time);
            }
            EV_REL => {
                let value = f64::from(*value);
                let (axis, v120) = match *code {
                    REL_X => return self.pointer_motion_relative((value, 0.0).into(), (value, 0.0).into(), time),
                    REL_Y => return self.pointer_motion_relative((0.0, value).into(), (0.0, value).into(), time),
                    REL_WHEEL_HI_RES => (Axis::Vertical, -value),
                    _ => (Axis::Horizontal, value),
                };
                let v120 = v120 * self.scroll_factor(device);
                let frame = AxisFrame::new(time).source(AxisSource::Wheel).value(axis, v120 * 15.0 / 120.0);
                self.pointer_axis(frame.v120(axis, v120 as i32));
            }
            _ => {}
        }
    }

    fn is_mouse(&self, name: &str) -> bool {
        let Backend::Udev(udev) = &self.backend else { return false };
        udev.input_devices().iter().any(|d| d.sysname() == name && is_mouse(d))
    }

    /// Releases modifiers when the user does: libinput does not tell.
    fn watch_held_keys(&mut self, mut held: Vec<HeldKey>) {
        let started = Instant::now();
        let watch = self.loop_handle.insert_source(Timer::from_duration(MODIFIER_CHECK), move |_, _, state| {
            let expired = started.elapsed() > MODIFIER_LIMIT;
            let is_up = |h: &mut HeldKey| {
                // Looking loses events that wait to be read.
                expired || (!has_unread(&h.device) && keys_down(&h.device).is_none_or(|bits| !is_down(&bits, h.key)))
            };
            for key in held.extract_if(.., is_up).collect::<Vec<_>>() {
                state.handle_key((u32::from(key.key) + XKB_OFFSET).into(), KeyState::Released, InputTime::now());
            }
            if held.is_empty() { TimeoutAction::Drop } else { TimeoutAction::ToDuration(MODIFIER_CHECK) }
        });
        if watch.is_err() {
            tracing::warn!("cannot watch the keys that are down");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u16 = 42;

    fn key(at: u64, code: u16, value: i32) -> Event {
        Event { at, device: "event1".into(), kind: EV_KEY, code, value }
    }

    fn finish(events: Vec<Event>, held: &[u16]) -> Vec<(u16, i32)> {
        let device = || std::fs::File::open("/dev/null").unwrap().into();
        let held = held.iter().map(|key| HeldKey { name: "event1".into(), device: device(), key: *key }).collect();
        let (events, _) = MissedInput { events, held, opened: Vec::new() }.finish();
        events.iter().map(|e| (e.code, e.value)).collect()
    }

    #[test]
    fn typing_is_put_in_order() {
        assert_eq!(finish(vec![key(3, 30, 1), key(1, 16, 1), key(2, 16, 0), key(4, 30, 0)], &[]), [(16, 1), (16, 0), (30, 1), (30, 0)]);
    }

    #[test]
    fn no_key_gets_stuck() {
        assert_eq!(finish(vec![key(1, 30, 1)], &[]), [(30, 1), (30, 0)], "still down");
        assert_eq!(finish(vec![key(1, 30, 0), key(2, 16, 1), key(3, 16, 0)], &[]), [(16, 1), (16, 0)], "down since before");
    }

    #[test]
    fn modifiers_stay_down() {
        assert_eq!(finish(vec![key(1, SHIFT, 1), key(2, 30, 1), key(3, 30, 0)], &[SHIFT]), [(SHIFT, 1), (30, 1), (30, 0)]);
        assert_eq!(finish(vec![key(2, 30, 1), key(3, 30, 0)], &[SHIFT]), [(SHIFT, 1), (30, 1), (30, 0)], "down since before");
        assert_eq!(finish(vec![], &[SHIFT]), [(SHIFT, 1)], "nothing else happened");
        // Released between the last event and the look at the device.
        assert_eq!(finish(vec![key(1, SHIFT, 1), key(2, 30, 1)], &[]), [(SHIFT, 1), (30, 1), (30, 0), (SHIFT, 0)]);
    }

    /// The last close of an input device can take long, so the one who opened the devices does it, when it suits.
    #[test]
    fn a_second_look_leaves_closing_to_the_caller() {
        let device = || -> OwnedFd { std::fs::File::open("/dev/null").unwrap().into() };
        let opened = (0..3).map(|n| (format!("event{n}"), device(), [0; 96])).collect();
        let mut missed = MissedInput { events: Vec::new(), held: Vec::new(), opened };
        let spare = missed.look_again();
        assert_eq!(spare.len(), 3);
        assert!(missed.opened.is_empty());
        // Still open: a character device that tells no keys.
        assert!(spare.iter().all(|fd| fcntl_getfl(fd).is_ok()));
    }
}
