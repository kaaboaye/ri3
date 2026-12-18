//! Key bindings: matching key events against the active binding mode, like i3 does.

use ri3_config::config::{Binding, BindingInput, Modifiers};
use smithay::input::keyboard::{Keysym, ModifiersState, xkb};

use crate::state::Ri3;

/// The i3 modifier mask of the current keyboard state. CapsLock and NumLock (Mod2) never count.
pub fn current_modifiers(mods: &ModifiersState) -> u32 {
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
pub fn binding_modifiers(m: Modifiers) -> u32 {
    m.bits() & !(Modifiers::MOD2.bits() | 0xf_0000)
}

pub fn keysym_of(name: &str) -> Keysym {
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
    /// The binding of the active mode that `event` triggers, if any. With `inhibited` the focused app has all keys but
    /// those of `--inhibited` bindings.
    pub fn match_binding(&self, event: &KeyEvent, mods: &ModifiersState, inhibited: bool) -> Option<Binding> {
        let mode = self.config.config.mode(&self.binding_mode)?;
        let current = current_modifiers(mods);
        mode.bindings
            .iter()
            .find(|b| {
                if b.release != event.release || binding_modifiers(b.modifiers) != current || (inhibited && !b.inhibited) {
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
    pub fn has_release_binding(&self, event: &KeyEvent, mods: &ModifiersState, inhibited: bool) -> bool {
        let release = KeyEvent { release: true, ..*event };
        self.match_binding(&release, mods, inhibited).is_some()
    }

    /// The mouse binding of the active mode for `button` (i3's numbering) with the current modifiers, on press
    /// or release.
    pub fn match_mouse_binding(&self, button: u32, mods: &ModifiersState, release: bool) -> Option<Binding> {
        let mode = self.config.config.mode(&self.binding_mode)?;
        mouse_binding(&mode.bindings, button, current_modifiers(mods), release).cloned()
    }

    /// Whether the active mode has a `--whole-window` binding for `button`: then i3 sees that button inside
    /// windows too (it grabs it on every window), whatever the modifiers.
    pub fn has_whole_window_binding(&self, button: u32) -> bool {
        self.config.config.mode(&self.binding_mode).is_some_and(|mode| {
            mode.bindings.iter().any(|b| b.whole_window && b.input == BindingInput::Button(button))
        })
    }

    /// Runs a binding's command for the user and announces it to IPC subscribers. Mouse bindings run on the
    /// clicked container, like i3's `[con_id=…] command`.
    pub fn run_binding(&mut self, binding: &Binding, con: Option<ri3_tree::ConId>) {
        self.broadcast_with(ri3_ipc::EventType::Binding, || {
            #[derive(serde::Serialize)]
            struct BindingDetails<'a> {
                command: &'a str,
                event_state_mask: Vec<&'static str>,
                input_code: u32,
                symbol: Option<&'a str>,
                input_type: &'static str,
            }
            #[derive(serde::Serialize)]
            struct BindingEvent<'a> {
                change: &'static str,
                binding: BindingDetails<'a>,
            }
            let (symbol, code) = match &binding.input {
                BindingInput::Keysym(s) => (Some(s.as_str()), 0),
                BindingInput::Keycode(c) => (None, *c),
                BindingInput::Button(b) => (None, *b),
            };
            BindingEvent {
                change: "run",
                binding: BindingDetails {
                    command: &binding.command,
                    event_state_mask: modifier_names(binding.modifiers),
                    input_code: code,
                    symbol,
                    input_type: if matches!(binding.input, BindingInput::Button(_)) { "mouse" } else { "keyboard" },
                },
            }
        });
        self.app_shortcuts.binding_runs(binding);
        let results = match con {
            Some(con) => self.run_user_command(&format!("[con_id={}] {}", con.0, binding.command)),
            None => self.run_user_command(&binding.command),
        };
        self.app_shortcuts.binding_ran();
        if let Some(error) = results.iter().find(|r| r.parse_error) {
            self.show_command_error(&binding.command, error);
        }
    }
}

/// i3's `get_binding` for mouse buttons: exactly these modifiers (NumLock and layout groups do not count),
/// press or `--release`.
fn mouse_binding(bindings: &[Binding], button: u32, modifiers: u32, release: bool) -> Option<&Binding> {
    bindings.iter().find(|b| {
        b.input == BindingInput::Button(button) && b.release == release && binding_modifiers(b.modifiers) == modifiers
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(button: u32, modifiers: Modifiers, release: bool, command: &str) -> Binding {
        Binding {
            input: BindingInput::Button(button),
            modifiers,
            release,
            border: false,
            whole_window: false,
            exclude_titlebar: false,
            inhibited: false,
            command: command.into(),
        }
    }

    #[test]
    fn mouse_bindings_match_exact_modifiers() {
        let bindings = vec![
            binding(2, Modifiers::NONE, false, "kill"),
            binding(3, Modifiers::MOD4, false, "floating toggle"),
            binding(3, Modifiers::MOD4 | Modifiers::MOD2, true, "nop release"),
            Binding { input: BindingInput::Keysym("button3".into()), ..binding(3, Modifiers::NONE, false, "key") },
        ];
        let mod4 = Modifiers::MOD4.bits();
        assert_eq!(mouse_binding(&bindings, 2, 0, false).map(|b| b.command.as_str()), Some("kill"));
        assert!(mouse_binding(&bindings, 2, Modifiers::SHIFT.bits(), false).is_none(), "extra modifiers do not match");
        assert_eq!(mouse_binding(&bindings, 3, mod4, false).map(|b| b.command.as_str()), Some("floating toggle"));
        assert!(mouse_binding(&bindings, 3, 0, false).is_none(), "keysym bindings are not mouse bindings");
        // NumLock (Mod2) in a binding is ignored, like for keys.
        assert_eq!(mouse_binding(&bindings, 3, mod4, true).map(|b| b.command.as_str()), Some("nop release"));
        assert!(mouse_binding(&bindings, 1, 0, false).is_none());
    }
}
