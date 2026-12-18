//! `zwp_virtual_keyboard_v1`: programs that type, like `wtype`, dictation tools or on-screen keyboards (what
//! xdotool and XTEST do on X11). Their keys take the way of real ones, so bindings and the lock screen treat them
//! the same.
//!
//! Such a program brings its own keymap, where any character can be a key. The seat uses it from the program's
//! first key until a key of a real keyboard, or until the program is done. Xwayland tells X11 apps about a new
//! keymap only after the first keys, so X11 windows may get the wrong ones.
//!
//! Agent sessions do not have it: what happens there goes through the agent's actions, which stop while the user
//! is in control. Nor do their programs if they connect to the user's ri3 (see [`crate::security`]).

use smithay::backend::input::{Event, InputEvent, KeyboardKeyEvent};
use smithay::input::keyboard::{KeymapFile, SerializedMods};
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
        match event {
            InputEvent::Keyboard { event } if self.is_input_methods_keyboard(&event.device()) => {
                self.key_from_input_method(&event.device(), event.key_code(), event.state(), Event::time(&event));
            }
            InputEvent::Keyboard { event } => {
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
                if self.is_virtual_keyboard_used(&device) {
                    self.use_real_keyboard();
                }
            }
            _ => {}
        }
    }
}

impl Ri3 {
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
        if let Some(keymap) = device.keymap()
            && let Err(err) = keyboard.set_keymap_from_keymap_file(self, keymap)
        {
            tracing::warn!(?err, "cannot use the keymap of a virtual keyboard");
        }
    }

    /// Goes back to the seat's own keymap, with no modifiers left over from a virtual keyboard.
    pub fn use_real_keyboard(&mut self) {
        self.local_mods.clear_virtual_mods();
        let Some(real) = self.input.real_keymap.take() else { return };
        let keyboard = self.seat.get_keyboard().unwrap();
        if let Err(err) = keyboard.set_keymap_from_keymap_file(self, real.keymap) {
            tracing::error!(?err, "cannot restore the keyboard layout");
        }
        self.set_key_locks(Some(real.num_lock), Some(real.caps_lock));
    }
}
