//! The keys that trigger an app's shortcut: modifiers and one key, written like the freedesktop shortcuts specification
//! does (`CTRL+ALT+n`, `LOGO+Print`, `Scroll_Lock`).

use std::fmt;

use ri3_config::config::Modifiers;
use smithay::input::keyboard::Keysym;
use smithay::input::keyboard::xkb::keysym_get_name;

use crate::bindings::{KeyEvent, keysym_of};

/// A modifier: how it is written, how people know it, and the other names that are understood (i3's and those of apps
/// that do not follow the specification).
type Modifier = (Modifiers, &'static str, &'static str, &'static [&'static str]);

const MODIFIERS: [Modifier; 5] = [
    (Modifiers::CONTROL, "CTRL", "Ctrl", &["control", "primary"]),
    (Modifiers::MOD1, "ALT", "Alt", &["mod1"]),
    (Modifiers::SHIFT, "SHIFT", "Shift", &[]),
    (Modifiers::MOD4, "LOGO", "Super", &["super", "meta", "win", "mod4"]),
    (Modifiers::MOD5, "ALTGR", "AltGr", &["mod5"]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trigger {
    modifiers: u32,
    key: Keysym,
}

/// Letters are compared as small ones: `CTRL+A` is the A key with Ctrl.
fn small(key: Keysym) -> Keysym {
    let lower = key.key_char().map(|c| c.to_lowercase());
    match lower.map(|mut lower| (lower.next(), lower.next())) {
        Some((Some(c), None)) if Some(c) != key.key_char() => Keysym::from_char(c),
        _ => key,
    }
}

/// The modifier a key is, if it is one.
pub fn modifier_of(key: Keysym) -> u32 {
    let modifier = match key {
        Keysym::Control_L | Keysym::Control_R => Modifiers::CONTROL,
        Keysym::Shift_L | Keysym::Shift_R => Modifiers::SHIFT,
        Keysym::Alt_L | Keysym::Alt_R | Keysym::Meta_L | Keysym::Meta_R => Modifiers::MOD1,
        Keysym::Super_L | Keysym::Super_R | Keysym::Hyper_L | Keysym::Hyper_R => Modifiers::MOD4,
        Keysym::ISO_Level3_Shift => Modifiers::MOD5,
        _ => Modifiers::NONE,
    };
    modifier.bits()
}

impl Trigger {
    /// `modifiers` are the ones held, as i3's mask. A key that is a modifier itself does not count as held.
    pub fn new(modifiers: u32, key: Keysym) -> Trigger {
        Trigger { modifiers: modifiers & !modifier_of(key), key: small(key) }
    }

    pub fn key(&self) -> Keysym {
        self.key
    }

    pub fn modifiers(&self) -> u32 {
        self.modifiers
    }

    pub fn parse(text: &str) -> Result<Trigger, String> {
        let text = text.trim();
        // The plus key, for those who do not write `plus`.
        let (modifiers, key) = match text.strip_suffix('+') {
            Some("") => ("", "plus"),
            Some(rest) if rest.ends_with('+') => (&rest[..rest.len() - 1], "plus"),
            _ => text.rsplit_once('+').unwrap_or(("", text)),
        };
        let mut mask = 0;
        for name in modifiers.split('+').map(str::trim).filter(|name| !name.is_empty()) {
            let name = name.to_lowercase();
            // NumLock never counts, as in bindings.
            if matches!(name.as_str(), "num" | "mod2") {
                continue;
            }
            let known = MODIFIERS.iter().find(|(_, own, _, others)| own.to_lowercase() == name || others.contains(&name.as_str()));
            mask |= known.ok_or_else(|| format!("unknown modifier {name:?}"))?.0.bits();
        }
        let key = key.trim();
        let sym = keysym_of(key);
        if sym.raw() == 0 {
            return Err(if key.is_empty() { "no key given".into() } else { format!("unknown key {key:?}") });
        }
        Ok(Trigger::new(mask, sym))
    }

    /// Whether this key press, with these modifiers held, is the trigger.
    pub fn matches(&self, event: &KeyEvent, modifiers: u32) -> bool {
        modifiers & !modifier_of(self.key) == self.modifiers
            && (event.raw_syms.contains(&self.key) || small(event.modified_sym) == self.key)
    }

    /// Whether one writes or moves around with it. As a shortcut, no app would get this key anymore.
    pub fn is_for_typing(&self) -> bool {
        let shift = Modifiers::SHIFT.bits() | Modifiers::MOD5.bits();
        let moves = matches!(
            self.key,
            Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down | Keysym::Home | Keysym::End | Keysym::Prior | Keysym::Next
        );
        // Return, Tab, BackSpace, Escape and Delete are characters too.
        self.modifiers & !shift == 0 && (self.key.key_char().is_some() || moves || modifier_of(self.key) != 0)
    }

    /// For people: `Ctrl+Alt+N`, `Scroll Lock`.
    pub fn description(&self) -> String {
        let name = match self.key.key_char() {
            Some(c) if !c.is_control() && !c.is_whitespace() => c.to_uppercase().to_string(),
            _ => {
                let name = keysym_get_name(self.key);
                match name.as_str() {
                    "space" => "Space".into(),
                    "Return" => "Enter".into(),
                    "Prior" => "Page Up".into(),
                    "Next" => "Page Down".into(),
                    "ISO_Level3_Shift" => "AltGr".into(),
                    _ if name.ends_with("_L") => format!("{} (left)", &name[..name.len() - 2]),
                    _ if name.ends_with("_R") => format!("{} (right)", &name[..name.len() - 2]),
                    // `XF86AudioPlay`: Audio Play.
                    _ if name.starts_with("XF86") => {
                        let word = |c: char| if c.is_uppercase() { format!(" {c}") } else { c.to_string() };
                        name[4..].chars().map(word).collect::<String>().trim_start().to_string()
                    }
                    _ => name.replace('_', " "),
                }
            }
        };
        self.with_modifiers(name, |(_, _, shown, _)| shown)
    }

    fn with_modifiers(&self, key: String, name: impl Fn(&Modifier) -> &'static str) -> String {
        let held = MODIFIERS.iter().filter(|(bit, ..)| self.modifiers & bit.bits() != 0).map(name);
        held.map(str::to_string).chain([key]).collect::<Vec<_>>().join("+")
    }
}

/// As [`Trigger::parse`] reads it.
impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.with_modifiers(keysym_get_name(self.key), |(_, own, ..)| own))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(text: &str) -> Trigger {
        Trigger::parse(text).unwrap()
    }

    #[test]
    fn reads_and_writes_the_specification() {
        for text in ["Scroll_Lock", "CTRL+ALT+n", "CTRL+SHIFT+1", "LOGO+Print", "XF86AudioPlay", "ALT+space", "CTRL+plus", "Control_R"] {
            assert_eq!(trigger(text).to_string(), text);
        }
        assert_eq!(trigger("Mod4+Shift+X").to_string(), "SHIFT+LOGO+x");
        assert_eq!(trigger("ctrl + scroll_lock").to_string(), "CTRL+Scroll_Lock");
        assert_eq!(trigger("CTRL++"), trigger("CTRL+plus"));
        assert_eq!(trigger("+"), trigger("plus"));
        assert!(Trigger::parse("").is_err());
        assert!(Trigger::parse("CTRL+").is_err());
        assert!(Trigger::parse("HYPERDRIVE+a").is_err());
        assert!(Trigger::parse("CTRL+nokey").is_err());
    }

    #[test]
    fn descriptions_are_for_people() {
        assert_eq!(trigger("Scroll_Lock").description(), "Scroll Lock");
        assert_eq!(trigger("CTRL+ALT+n").description(), "Ctrl+Alt+N");
        assert_eq!(trigger("LOGO+space").description(), "Super+Space");
        assert_eq!(trigger("SHIFT+Prior").description(), "Shift+Page Up");
        assert_eq!(trigger("XF86AudioPlay").description(), "Audio Play");
        assert_eq!(trigger("Control_R").description(), "Control (right)");
        assert_eq!(trigger("ISO_Level3_Shift").description(), "AltGr");
        assert_eq!(trigger("CTRL+Return").description(), "Ctrl+Enter");
    }

    #[test]
    fn matches_the_exact_modifiers() {
        let press = |raw, modified| KeyEvent { keycode: 0, raw_syms: raw, modified_sym: modified, release: false };
        let (ctrl, shift) = (Modifiers::CONTROL.bits(), Modifiers::SHIFT.bits());
        assert!(trigger("Scroll_Lock").matches(&press(&[Keysym::Scroll_Lock], Keysym::Scroll_Lock), 0));
        assert!(!trigger("Scroll_Lock").matches(&press(&[Keysym::Scroll_Lock], Keysym::Scroll_Lock), ctrl));
        assert!(!trigger("Scroll_Lock").matches(&press(&[Keysym::Pause], Keysym::Pause), 0));
        assert!(trigger("CTRL+SHIFT+A").matches(&press(&[Keysym::a], Keysym::A), ctrl | shift));
        assert!(!trigger("CTRL+SHIFT+A").matches(&press(&[Keysym::a], Keysym::a), ctrl));
        assert!(trigger("SHIFT+question").matches(&press(&[Keysym::slash], Keysym::question), shift));
        // Pressing Ctrl alone, where the keyboard already counts it as held.
        assert!(trigger("Control_R").matches(&press(&[Keysym::Control_R], Keysym::Control_R), ctrl));
    }

    #[test]
    fn keys_for_typing() {
        for text in ["a", "SHIFT+a", "Return", "space", "Left", "Escape", "Control_R"] {
            assert!(trigger(text).is_for_typing(), "{text}");
        }
        for text in ["Scroll_Lock", "Pause", "F9", "CTRL+a", "LOGO+Left", "XF86AudioPlay", "Print"] {
            assert!(!trigger(text).is_for_typing(), "{text}");
        }
    }
}
