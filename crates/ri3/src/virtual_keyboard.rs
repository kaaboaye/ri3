//! `zwp_virtual_keyboard_v1`: programs that type, like `wtype`, dictation tools or on-screen keyboards (what
//! xdotool and XTEST do on X11). Their keys take the way of real ones, so bindings and the lock screen treat them
//! the same.
//!
//! Such a program brings its own keymap, where any character can be a key. The seat uses it from the program's
//! first key until a key of a real keyboard, or until the program is done. An X11 app looks a key up in the X server's
//! keymap only when it handles it, so where the focus is in an X11 window, the program's keymap stays after it is done
//! until the window has looked up its keys (see [`crate::x11_keymap`]; before, `wtype` typed digits there). What
//! virtual keyboards send meanwhile waits, in order; a key of a real keyboard does not wait, and puts the seat's keymap
//! back at once.
//!
//! Agent sessions do not have it: what happens there goes through the agent's actions, which stop while the user
//! is in control. Nor do their programs if they connect to the user's ri3 (see [`crate::security`]).

use smithay::backend::input::{Event, InputEvent, KeyboardKeyEvent};
use smithay::input::keyboard::{KeymapFile, SerializedMods};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler, VirtualKeyboardManagerState,
    VirtualKeyboardSpecialEvent,
};

use crate::state::Ri3;

/// The seat's keyboard before a virtual one was used.
pub struct SeatKeymap {
    keymap: KeymapFile,
    num_lock: bool,
    caps_lock: bool,
    /// The virtual keyboard used since.
    pub device: VirtualKeyboardDevice,
}

pub fn create_global(dh: &DisplayHandle) {
    VirtualKeyboardManagerState::new::<Ri3, _>(dh, crate::security::may_make_input);
}

impl VirtualKeyboardHandler for Ri3 {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        // An X11 window has not looked up the keys of the keymap before yet: this comes after it.
        if self.input.virtual_barrier.is_some() {
            self.input.held_virtual.push_back(event);
            return;
        }
        self.virtual_keyboard_event(event, true);
    }
}

/// The text of a keymap.
fn keymap_text(keymap: &KeymapFile) -> Option<String> {
    let mut text = None;
    let _ = keymap.with_fd(true, |fd, size| {
        let Ok(file) = fd.try_clone_to_owned().map(std::fs::File::from) else { return };
        let mut buf = vec![0; size];
        if std::os::unix::fs::FileExt::read_exact_at(&file, &mut buf, 0).is_ok() {
            text = String::from_utf8(buf).ok().map(|s| s.trim_end_matches('\0').to_string());
        }
    });
    text
}

/// A virtual keyboard's keymap as Xwayland takes it. `wtype` sends one where no key does anything but type (no
/// modifier keys), which smithay hands on, as xkbcommon writes keymaps, without any `interpret` of what keys do: X11's
/// keymap compiler then leaves out the compatibility map, Xwayland does not load such a keymap ("Error loading
/// keymap", it falls back to its default), and X11 apps looked the keys up in another one: `wtype` typed digits into
/// them. A Shift key on a keycode the keymap does not use (never pressed) brings an `interpret` along. `None` if the
/// keymap has one, or is not as xkbcommon writes keymaps.
fn for_x11(keymap: &str) -> Option<String> {
    let section = |name: &str| -> Option<(usize, usize)> {
        let start = keymap.find(name)?;
        let body = start + keymap[start..].find('{')? + 1;
        Some((body, body + keymap[body..].find("\n};")?))
    };
    let (compat, compat_end) = section("xkb_compatibility")?;
    if keymap[compat..compat_end].contains("\n\tinterpret ") {
        return None;
    }
    let (keycodes, keycodes_end) = section("xkb_keycodes")?;
    let (symbols, _) = section("xkb_symbols")?;
    let used: Vec<u32> = keymap[keycodes..keycodes_end]
        .lines()
        .filter_map(|line| line.trim().strip_prefix('<')?.split_once("> = ")?.1.trim_end_matches(';').parse().ok())
        .collect();
    let free = (9..=255u32).rev().find(|code| !used.contains(code))?;
    // From the end, so that the places before stay.
    let mut fixed = keymap.to_string();
    fixed.insert_str(symbols, "\n\tkey <RI3S> { [ Shift_L ] };\n\tmodifier_map Shift { <RI3S> };");
    fixed.insert_str(compat, "\n\tinclude \"complete\"");
    fixed.insert_str(keycodes, &format!("\n\t<RI3S> = {free};"));
    Some(fixed)
}

impl Ri3 {
    /// `wait`: a keymap that is done with waits for an X11 window to look its keys up.
    fn virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>, wait: bool) {
        match event {
            InputEvent::Keyboard { event } if self.is_input_methods_keyboard(&event.device()) => {
                self.key_from_input_method(&event.device(), event.key_code(), event.state(), Event::time(&event));
            }
            InputEvent::Keyboard { event } => {
                // Its keys mean something only with its keymap: they are not kept for later.
                self.give_focus_now();
                self.use_virtual_keyboard(&event.device());
                self.handle_key(event.key_code(), event.state(), Event::time(&event));
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers {
                device,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            }) => {
                if self.is_input_methods_keyboard(&device) {
                    return self.modifiers_from_input_method(SerializedMods {
                        depressed: mods_depressed,
                        latched: mods_latched,
                        locked: mods_locked,
                        layout_effective: group,
                    });
                }
                self.use_virtual_keyboard(&device);
                self.local_mods.set_virtual_mods(mods_depressed);
                let keyboard = self.seat.get_keyboard().unwrap();
                keyboard.with_xkb_state(self, |mut xkb| {
                    xkb.set_modifier_mask(mods_depressed, mods_latched, mods_locked, group);
                });
            }
            // With a new keymap, its next key puts that to use.
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device })
            | InputEvent::DeviceRemoved { device } => {
                self.release_virtual_shortcuts(&device);
                if self.is_virtual_keyboard_used(&device) && !(wait && self.hold_virtual_keymap()) {
                    self.use_real_keyboard();
                }
            }
            _ => {}
        }
    }

    /// Keeps a virtual keyboard's keymap, which it is done with, until the X11 window with the focus has looked up its
    /// keys. Whether it waits: not for a Wayland window, nor for one that cannot answer.
    fn hold_virtual_keymap(&mut self) -> bool {
        let Ok(Some(mut barrier)) = self.x11_keymap_barrier() else { return false };
        self.flush_for_x11();
        barrier.keys_out();
        let started = barrier.started;
        self.input.virtual_barrier = Some(barrier);
        // Answers come as events, silence does not.
        let timer = Timer::from_duration(crate::x11_keymap::PATIENCE);
        let _ = self.loop_handle.insert_source(timer, move |_, _, state| {
            if state.input.virtual_barrier.as_ref().is_some_and(|b| b.started == started) {
                tracing::warn!("an X11 window did not answer for the keys of a virtual keyboard");
                state.virtual_keymap_through();
            }
            TimeoutAction::Drop
        });
        true
    }

    /// The X11 window looked up the keys (or went away, or did not answer): the seat's keymap back, and what virtual
    /// keyboards sent meanwhile, until that waits again.
    pub fn virtual_keymap_through(&mut self) {
        self.input.virtual_barrier = None;
        self.use_real_keyboard();
        while self.input.virtual_barrier.is_none()
            && let Some(event) = self.input.held_virtual.pop_front()
        {
            self.virtual_keyboard_event(event, true);
        }
    }

    fn is_virtual_keyboard_used(&self, device: &VirtualKeyboardDevice) -> bool {
        self.input.virtual_keyboard() == Some(device)
    }

    pub fn use_virtual_keyboard(&mut self, device: &VirtualKeyboardDevice) {
        if self.is_virtual_keyboard_used(device) {
            return;
        }
        self.use_real_keyboard();
        let keyboard = self.seat.get_keyboard().unwrap();
        let mods = keyboard.modifier_state();
        self.input.real_keymap = Some(SeatKeymap {
            keymap: keyboard.keymap_file(),
            num_lock: mods.num_lock,
            caps_lock: mods.caps_lock,
            device: device.clone(),
        });
        // Without a keymap its keys are meant for the seat's.
        if let Some(keymap) = device.keymap() {
            let result = match keymap_text(&keymap).as_deref().and_then(for_x11) {
                Some(widened) => keyboard.set_keymap_from_string(self, widened),
                None => keyboard.set_keymap_from_keymap_file(self, keymap),
            };
            if let Err(err) = result {
                tracing::warn!(?err, "cannot use the keymap of a virtual keyboard");
            }
        }
    }

    /// Goes back to the seat's own keymap, with no modifiers left over from a virtual keyboard. What virtual keyboards
    /// sent while their keymap waited for an X11 window goes first, without waiting more: a key of a real keyboard
    /// comes, and needs the seat's keymap.
    pub fn use_real_keyboard(&mut self) {
        self.release_typing_keymap();
        if self.input.virtual_barrier.take().is_some() {
            while let Some(event) = self.input.held_virtual.pop_front() {
                self.virtual_keyboard_event(event, false);
            }
        }
        self.local_mods.clear_virtual_mods();
        let Some(real) = self.input.real_keymap.take() else { return };
        let keyboard = self.seat.get_keyboard().unwrap();
        if let Err(err) = keyboard.set_keymap_from_keymap_file(self, real.keymap) {
            tracing::error!(?err, "cannot restore the keyboard layout");
        }
        self.set_key_locks(Some(real.num_lock), Some(real.caps_lock));
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::xkb;

    use super::for_x11;

    /// A keymap as xkbcommon writes it, which smithay hands on.
    fn written(keymap: &str) -> String {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(&ctx, keymap.into(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)
            .expect("a valid keymap");
        keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
    }

    /// What each keycode types alone.
    fn typed(keymap: &str) -> Vec<(u32, u32)> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_string(&ctx, keymap.into(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)
            .expect("a valid keymap");
        let state = xkb::State::new(&keymap);
        (9..=255).map(|code| (code, state.key_get_one_sym(code.into()).raw())).filter(|(_, sym)| *sym != 0).collect()
    }

    /// As `wtype` makes them: a key for each character, nothing else.
    const WTYPE: &str = "xkb_keymap {\nxkb_keycodes \"(unnamed)\" {\nminimum = 8;\nmaximum = 12;\n<K1> = 9;\n<K2> = 10;\n\
        <K3> = 11;\n};\nxkb_types \"(unnamed)\" { include \"complete\" };\n\
        xkb_compatibility \"(unnamed)\" { include \"complete\" };\nxkb_symbols \"(unnamed)\" {\n\
        key <K1> {[zabovedot]};\nkey <K2> {[a]};\nkey <K3> {[U1F98A]};\n};\n};\n";

    #[test]
    fn a_keymap_without_interprets_gets_one_xwayland_loads() {
        let original = written(WTYPE);
        assert!(!original.contains("\n\tinterpret "), "xkbcommon writes it without one");
        let fixed = for_x11(&original).expect("it needs one");
        let sent = written(&fixed);
        assert!(sent.contains("\n\tinterpret "), "{sent}");
        let keys = typed(&sent);
        for key in typed(&original) {
            assert!(keys.contains(&key), "{key:?} types the same");
        }
        // Its Shift is on a keycode the keymap does not use, and is no character.
        assert_eq!(keys.len(), 4);
        assert_eq!(for_x11(&sent), None);
    }

    #[test]
    fn a_whole_layout_stays_as_it_is() {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(&ctx, "", "", "pl", "", None, xkb::COMPILE_NO_FLAGS).unwrap();
        assert_eq!(for_x11(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)), None);
    }
}
