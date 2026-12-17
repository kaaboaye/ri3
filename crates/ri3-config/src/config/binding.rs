//! Key and mouse bindings (`bindsym`, `bindcode`) and binding modes, ported from `configure_binding`,
//! `binding_same_key` and `event_state_from_str` in i3.

use std::fmt;
use std::ops::BitOr;

use super::Problem;
use crate::command::{Command, CommandList};
use crate::util::{parse_long, strip_prefix_ignore_case};

/// The name of the mode top-level bindings belong to.
pub const DEFAULT_MODE: &str = "default";

/// A set of modifiers and XKB layout groups, with i3's (X11) bit layout: modifiers in the low 16 bits, groups
/// in the high 16 bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u32);

impl Modifiers {
    pub const NONE: Modifiers = Modifiers(0);
    pub const SHIFT: Modifiers = Modifiers(1 << 0);
    pub const CONTROL: Modifiers = Modifiers(1 << 2);
    /// Usually Alt.
    pub const MOD1: Modifiers = Modifiers(1 << 3);
    /// Usually Num Lock.
    pub const MOD2: Modifiers = Modifiers(1 << 4);
    pub const MOD3: Modifiers = Modifiers(1 << 5);
    /// Usually the Super ("Windows") key.
    pub const MOD4: Modifiers = Modifiers(1 << 6);
    pub const MOD5: Modifiers = Modifiers(1 << 7);
    /// Only active while the first XKB layout group is.
    pub const GROUP1: Modifiers = Modifiers(1 << 16);
    /// Second layout group; `Mode_switch` in configs means this.
    pub const GROUP2: Modifiers = Modifiers(1 << 17);
    pub const GROUP3: Modifiers = Modifiers(1 << 18);
    pub const GROUP4: Modifiers = Modifiers(1 << 19);

    const NAMES: [(&'static str, Modifiers); 11] = [
        ("Mod1", Modifiers::MOD1),
        ("Mod2", Modifiers::MOD2),
        ("Mod3", Modifiers::MOD3),
        ("Mod4", Modifiers::MOD4),
        ("Mod5", Modifiers::MOD5),
        ("Control", Modifiers::CONTROL),
        ("Shift", Modifiers::SHIFT),
        ("Group1", Modifiers::GROUP1),
        ("Group2", Modifiers::GROUP2),
        ("Group3", Modifiers::GROUP3),
        ("Group4", Modifiers::GROUP4),
    ];

    /// i3's `event_state_from_str`: the modifiers named anywhere in `names` (the parser joins them with commas,
    /// e.g. `Mod4,Shift`). `Ctrl` means `Control`, `Mode_switch` means `Group2`.
    pub fn from_names(names: &str) -> Modifiers {
        let mut result = Modifiers::NONE;
        for (name, modifier) in Modifiers::NAMES {
            if names.contains(name) {
                result = result | modifier;
            }
        }
        if names.contains("Ctrl") {
            result = result | Modifiers::CONTROL;
        }
        if names.contains("Mode_switch") {
            result = result | Modifiers::GROUP2;
        }
        result
    }

    /// The raw mask: X11 modifier bits, and `1 << (16 + n)` for layout group n+1.
    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, other: Modifiers) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Modifiers {
    type Output = Modifiers;

    fn bitor(self, other: Modifiers) -> Modifiers {
        Modifiers(self.0 | other.0)
    }
}

/// Like the config writes them, e.g. `Mod4+Shift`; empty when there are none.
impl fmt::Display for Modifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for (name, modifier) in Modifiers::NAMES {
            if self.contains(modifier) {
                if !first {
                    f.write_str("+")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Modifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Modifiers({self})")
    }
}

/// What a binding is triggered by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingInput {
    /// `bindsym <keysym>`: an XKB keysym name as written (e.g. `Return`, `q`), resolved against the keymap.
    Keysym(String),
    /// `bindcode <keycode>` (or `bind`): an XKB keycode (evdev code + 8).
    Keycode(u32),
    /// `bindsym buttonN`: mouse button N (1 left, 2 middle, 3 right, 4/5 wheel).
    Button(u32),
}

impl fmt::Display for BindingInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindingInput::Keysym(symbol) => f.write_str(symbol),
            BindingInput::Keycode(code) => write!(f, "{code}"),
            BindingInput::Button(button) => write!(f, "button{button}"),
        }
    }
}

/// A key or mouse binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub input: BindingInput,
    /// The modifiers that must be held, exactly (no more, no fewer). Group bits must all be active.
    pub modifiers: Modifiers,
    /// `--release`: run on release instead of press. The modifiers may be released first.
    pub release: bool,
    /// `--border`: mouse bindings also trigger on the window border.
    pub border: bool,
    /// `--whole-window`: mouse bindings trigger anywhere on the window, not just the title bar.
    pub whole_window: bool,
    /// `--exclude-titlebar`: mouse bindings do not trigger on the title bar.
    pub exclude_titlebar: bool,
    /// `--inhibited` (ri3 extension, sway's syntax): key bindings also work while the focused app has all keys.
    pub inhibited: bool,
    /// The command to run, parsed when it runs (like i3).
    pub command: String,
}

impl Binding {
    /// `configure_binding`: builds a binding from the arguments of `cfg_binding`/`cfg_mode_binding`.
    pub(super) fn from_config(args: [Option<&str>; 9], problems: &mut Vec<Problem>) -> Option<Binding> {
        let [bindtype, modifiers, key, release, border, whole_window, exclude_titlebar, command, inhibited] = args;
        let key = key.unwrap_or_default();
        let number = |digits: &str| parse_long(digits, 10).and_then(|n| u32::try_from(n).ok());
        let input = match (bindtype, strip_prefix_ignore_case(key, "button")) {
            (Some("bindsym"), None) => BindingInput::Keysym(key.to_string()),
            (Some("bindsym"), Some(digits)) => match number(digits) {
                Some(button) => BindingInput::Button(button),
                None => {
                    problems.push(Problem::Error(format!("invalid mouse button \"{key}\", ignoring this binding")));
                    return None;
                }
            },
            // `bindcode`, and its old name `bind`.
            _ => match number(key) {
                Some(code) => BindingInput::Keycode(code),
                None => {
                    problems.push(Problem::Error(format!(
                        "could not parse \"{key}\" as an input code, ignoring this binding"
                    )));
                    return None;
                }
            },
        };
        // The grammar takes `$mod` as it is, and i3 ignores it then: the binding would be for the bare key.
        if modifiers.is_some_and(|names| names.contains("$mod")) {
            problems.push(Problem::Error(format!("$mod is not set, ignoring the binding for {key}")));
            return None;
        }
        let modifiers = Modifiers::from_names(modifiers.unwrap_or_default());
        let groups = [Modifiers::GROUP1, Modifiers::GROUP2, Modifiers::GROUP3, Modifiers::GROUP4];
        if groups.iter().filter(|&&group| modifiers.contains(group)).count() > 1 {
            problems.push(Problem::Warning(
                "binding has more than one layout group, but only one group is active at a time: it can never \
                 trigger"
                    .into(),
            ));
        }
        Some(Binding {
            input,
            modifiers,
            release: release.is_some(),
            border: border.is_some(),
            whole_window: whole_window.is_some(),
            exclude_titlebar: exclude_titlebar.is_some(),
            inhibited: inhibited.is_some(),
            command: command.unwrap_or_default().to_string(),
        })
    }

    /// The app shortcuts this binding presses with the `global` command, as app id and shortcut id.
    pub fn app_shortcuts(&self) -> Vec<(String, String)> {
        // Parsing every binding of a config just to look is not worth it.
        if !self.command.to_ascii_lowercase().contains("global") {
            return Vec::new();
        }
        let ops = CommandList::parse(&self.command).groups.into_iter().flat_map(|group| group.ops);
        ops.filter_map(|op| match op {
            Command::Global { app_id, shortcut } => Some((app_id, shortcut)),
            _ => None,
        })
        .collect()
    }

    /// `binding_same_key`: whether both bindings trigger on the same input (keysyms compare case-insensitively).
    pub(super) fn same_key(&self, other: &Binding) -> bool {
        let same_input = match (&self.input, &other.input) {
            (BindingInput::Keysym(a), BindingInput::Keysym(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a == b,
        };
        same_input && self.modifiers == other.modifiers && self.release == other.release
    }
}

/// A binding mode: `mode "name" { bindsym … }`, entered with the `mode` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mode {
    pub name: String,
    /// `mode --pango_markup "name"`: the name is Pango markup.
    pub pango_markup: bool,
    /// In config order. When two bindings match an event, i3 prefers the one with more modifier/group bits.
    pub bindings: Vec<Binding>,
}

impl Mode {
    /// Adds a binding, reporting it if it duplicates an earlier one like i3's `check_for_duplicate_bindings`.
    /// i3 only checks the default mode (and calls duplicates errors); other modes get warnings. Both bindings
    /// are kept, as in i3.
    pub(super) fn add(&mut self, binding: Binding, problems: &mut Vec<Problem>) {
        if let Some(earlier) = self.bindings.iter().find(|earlier| earlier.same_key(&binding)) {
            let message = format!(
                "duplicate binding {}{}{}{} in mode \"{}\" (already bound to \"{}\")",
                binding.modifiers,
                if binding.modifiers.is_empty() { "" } else { "+" },
                binding.input,
                if binding.release { " --release" } else { "" },
                self.name,
                earlier.command,
            );
            problems.push(if self.name == DEFAULT_MODE { Problem::Error(message) } else { Problem::Warning(message) });
        }
        self.bindings.push(binding);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(args: [Option<&str>; 8]) -> (Option<Binding>, Vec<Problem>) {
        let mut problems = Vec::new();
        let [bindtype, modifiers, key, release, border, whole_window, exclude_titlebar, command] = args;
        let args = [bindtype, modifiers, key, release, border, whole_window, exclude_titlebar, command, None];
        (Binding::from_config(args, &mut problems), problems)
    }

    #[test]
    fn modifiers_from_names() {
        assert_eq!(Modifiers::from_names("Mod4,Shift"), Modifiers::MOD4 | Modifiers::SHIFT);
        assert_eq!(Modifiers::from_names("Ctrl"), Modifiers::CONTROL);
        assert_eq!(Modifiers::from_names("Mode_switch"), Modifiers::GROUP2);
        assert_eq!(Modifiers::from_names("$mod"), Modifiers::NONE);
        assert_eq!((Modifiers::MOD1 | Modifiers::CONTROL | Modifiers::GROUP3).to_string(), "Mod1+Control+Group3");
        assert_eq!((Modifiers::MOD4 | Modifiers::GROUP1).bits(), 0x10040);
    }

    #[test]
    fn keysym_keycode_and_button() {
        let (b, _) = bind([Some("bindsym"), Some("Mod4"), Some("Return"), None, None, None, None, Some("exec t")]);
        let b = b.unwrap();
        assert_eq!(b.input, BindingInput::Keysym("Return".into()));
        assert_eq!(b.modifiers, Modifiers::MOD4);
        assert_eq!(b.command, "exec t");

        let (b, _) = bind([Some("bindcode"), None, Some("36"), Some("--release"), None, None, None, Some("nop")]);
        let b = b.unwrap();
        assert_eq!(b.input, BindingInput::Keycode(36));
        assert!(b.release);

        let (b, _) =
            bind([Some("bindsym"), None, Some("Button3"), None, None, Some("--whole-window"), None, Some("x")]);
        let b = b.unwrap();
        assert_eq!(b.input, BindingInput::Button(3));
        assert!(b.whole_window && !b.border && !b.exclude_titlebar);
    }

    #[test]
    fn app_shortcuts_of_a_binding() {
        let shortcuts = |command| {
            let (b, _) = bind([Some("bindsym"), None, Some("Scroll_Lock"), None, None, None, None, Some(command)]);
            b.unwrap().app_shortcuts()
        };
        let talk = ("org.example.Dictation".to_string(), "talk".to_string());
        assert_eq!(shortcuts("global org.example.Dictation talk"), std::slice::from_ref(&talk));
        assert_eq!(shortcuts("global org.example.Dictation \"talk\"; nop"), [talk]);
        assert_eq!(shortcuts("exec echo global a b"), []);
        assert_eq!(shortcuts("fullscreen toggle global"), []);
    }

    #[test]
    fn invalid_inputs() {
        let (b, problems) = bind([Some("bindcode"), None, Some("abc"), None, None, None, None, Some("nop")]);
        assert!(b.is_none());
        assert!(matches!(&problems[..], [Problem::Error(_)]));
        let (b, problems) = bind([Some("bindsym"), None, Some("buttonx"), None, None, None, None, Some("nop")]);
        assert!(b.is_none());
        assert!(matches!(&problems[..], [Problem::Error(_)]));
        let (b, problems) = bind([Some("bindsym"), Some("Group1,Group2"), Some("a"), None, None, None, None, None]);
        assert!(b.is_some());
        assert!(matches!(&problems[..], [Problem::Warning(_)]));
    }

    #[test]
    fn duplicates() {
        let binding = |key: &str, release: bool| Binding {
            input: BindingInput::Keysym(key.into()),
            modifiers: Modifiers::MOD4,
            release,
            border: false,
            whole_window: false,
            exclude_titlebar: false,
            inhibited: false,
            command: "nop".into(),
        };
        let mut problems = Vec::new();
        let mut mode = Mode { name: DEFAULT_MODE.into(), pango_markup: false, bindings: Vec::new() };
        mode.add(binding("q", false), &mut problems);
        mode.add(binding("q", true), &mut problems);
        assert!(problems.is_empty());
        mode.add(binding("Q", false), &mut problems);
        assert!(matches!(&problems[..], [Problem::Error(m)] if m.contains("Mod4+Q")));
        assert_eq!(mode.bindings.len(), 3);

        let mut problems = Vec::new();
        let mut resize = Mode { name: "resize".into(), pango_markup: false, bindings: Vec::new() };
        resize.add(binding("q", false), &mut problems);
        resize.add(binding("q", false), &mut problems);
        assert!(matches!(&problems[..], [Problem::Warning(_)]));
    }
}
