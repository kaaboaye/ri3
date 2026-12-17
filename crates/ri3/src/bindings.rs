//! Key bindings: matching key events against the active binding mode, like i3 does.

use ri3_config::config::{Binding, BindingInput, Modifiers};
use smithay::input::keyboard::{Keysym, ModifiersState, xkb};

use crate::state::Ri3;

/// The i3 modifier mask of the current keyboard state. CapsLock and NumLock (Mod2) never count.
fn current_modifiers(mods: &ModifiersState) -> u32 {
    let mut m = 0;
    if mods.shift {
        m |= Modifiers::SHIFT.bits();
    }
    if mods.ctrl {
        m |= Modifiers::CONTROL.bits();
    }
    if mods.alt {
        m |= Modifiers::MOD1.bits();
    }
    if mods.logo {
        m |= Modifiers::MOD4.bits();
    }
    if mods.iso_level3_shift {
        m |= Modifiers::MOD5.bits();
    }
    m
}

/// A binding's modifiers without the ones i3 ignores when matching (NumLock, layout groups).
fn binding_modifiers(m: Modifiers) -> u32 {
    m.bits() & !(Modifiers::MOD2.bits() | 0xf_0000)
}

fn keysym_of(name: &str) -> Keysym {
    let sym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if sym.raw() == 0 { xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE) } else { sym }
}

/// A key event as the binding matcher sees it.
pub struct KeyEvent<'a> {
    /// X11-style keycode (evdev + 8), as `bindcode` uses.
    pub keycode: u32,
    /// Keysyms of the key without modifiers applied.
    pub raw_syms: &'a [Keysym],
    /// The keysym with the current modifiers applied (e.g. `greater` for Shift+period).
    pub modified_sym: Keysym,
    pub release: bool,
}

impl Ri3 {
    /// The binding of the active mode that `event` triggers, if any.
    pub fn match_binding(&self, event: &KeyEvent, mods: &ModifiersState) -> Option<Binding> {
        let mode = self.config.config.mode(&self.binding_mode)?;
        let current = current_modifiers(mods);
        mode.bindings
            .iter()
            .find(|b| {
                if b.release != event.release || binding_modifiers(b.modifiers) != current {
                    return false;
                }
                match &b.input {
                    BindingInput::Keycode(code) => *code == event.keycode,
                    BindingInput::Keysym(name) => {
                        let sym = keysym_of(name);
                        sym.raw() != 0 && (event.raw_syms.contains(&sym) || event.modified_sym == sym)
                    }
                    BindingInput::Button(_) => false,
                }
            })
            .cloned()
    }

    /// Whether a press should be swallowed because the same key has a `--release` binding.
    pub fn has_release_binding(&self, event: &KeyEvent, mods: &ModifiersState) -> bool {
        let release = KeyEvent { release: true, ..*event };
        self.match_binding(&release, mods).is_some()
    }

    /// Runs a binding's command for the user and announces it to IPC subscribers.
    pub fn run_binding(&mut self, binding: &Binding) {
        let (symbol, code) = match &binding.input {
            BindingInput::Keysym(s) => (Some(s.clone()), 0),
            BindingInput::Keycode(c) => (None, *c),
            BindingInput::Button(b) => (None, *b),
        };
        let payload = serde_json::json!({
            "change": "run",
            "binding": {
                "command": binding.command,
                "event_state_mask": modifier_names(binding.modifiers),
                "input_code": code,
                "symbol": symbol,
                "input_type": if matches!(binding.input, BindingInput::Button(_)) { "mouse" } else { "keyboard" },
            }
        });
        self.broadcast(ri3_ipc::EventType::Binding, &payload);
        self.run_user_command(&binding.command);
    }
}

fn modifier_names(m: Modifiers) -> Vec<&'static str> {
    [
        (Modifiers::SHIFT, "shift"),
        (Modifiers::CONTROL, "ctrl"),
        (Modifiers::MOD1, "Mod1"),
        (Modifiers::MOD2, "Mod2"),
        (Modifiers::MOD3, "Mod3"),
        (Modifiers::MOD4, "Mod4"),
        (Modifiers::MOD5, "Mod5"),
    ]
    .into_iter()
    .filter(|(bit, _)| m.contains(*bit) && !bit.is_empty())
    .map(|(_, name)| name)
    .collect()
}
