//! Typing text with keys.
//!
//! Characters of the session's keyboard layout are typed with their own keys. For others the layout is replaced for a
//! moment by one that has them on keys of this text's characters the layout does not need. Only keys that type
//! something on every keyboard are used for that: browsers also go by the physical key, so a letter on the place of
//! Escape would be Escape to them.

use std::collections::{HashMap, HashSet};

use smithay::input::keyboard::{Keysym, xkb};

use crate::state::Ri3;

const TAB: u32 = 23;
const RETURN: u32 = 36;
const SHIFT: u32 = 50;
const SPACE: u32 = 65;

/// The keys of letters, digits and punctuation, as xkb keycodes (8 more than the kernel's).
fn typing_keys() -> impl Iterator<Item = u32> {
    (10..=21).chain(24..=35).chain(38..=49).chain(51..=61)
}

/// Where each keysym sits in a keymap: keycode and whether Shift is needed.
pub struct KeyTable {
    keys: HashMap<u32, (u32, bool)>,
    /// What a key types alone and with Shift.
    levels: HashMap<u32, [u32; 2]>,
}

impl KeyTable {
    pub fn from_keymap(keymap_text: &str) -> Option<KeyTable> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_string(&ctx, keymap_text.to_string(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)?;
        let mut table = KeyTable { keys: HashMap::new(), levels: HashMap::new() };
        for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            for level in 0..2u32 {
                let syms = keymap.key_get_syms_by_level(code.into(), 0, level);
                for sym in syms {
                    table.keys.entry(sym.raw()).or_insert((code, level == 1));
                }
                if let [sym] = syms {
                    table.levels.entry(code).or_default()[level as usize] = sym.raw();
                }
            }
        }
        Some(table)
    }

    pub fn find(&self, sym: Keysym) -> Option<(u32, bool)> {
        self.keys.get(&sym.raw()).copied()
    }

    /// The key a character of the text is typed with, if the layout has it on a key that is there to type.
    fn typing_key(&self, sym: Keysym) -> Option<(u32, bool)> {
        self.find(sym).filter(|(code, _)| matches!(*code, TAB | RETURN | SPACE) || typing_keys().any(|key| key == *code))
    }
}

/// A key press, with or without Shift.
type Stroke = (u32, bool);

/// Part of a text that is typed with one keymap.
#[derive(Default)]
struct Passage {
    /// Characters the layout misses, or whose key one of those has, and their keys.
    guests: HashMap<Keysym, u32>,
    /// Keys that type what they do in the layout.
    own: HashSet<u32>,
    strokes: Vec<Stroke>,
}

impl Passage {
    /// The key for a character, if there is one left. `wanted` are the keys the whole text needs for the layout's own
    /// characters.
    fn place(&mut self, sym: Keysym, layout: &KeyTable, wanted: &HashSet<u32>) -> Option<Stroke> {
        if let Some(&code) = self.guests.get(&sym) {
            return Some((code, false));
        }
        if let Some((code, shift)) = layout.typing_key(sym)
            && !self.guests.values().any(|&taken| taken == code)
        {
            self.own.insert(code);
            return Some((code, shift));
        }
        let is_free = |code: &u32| !self.own.contains(code) && !self.guests.values().any(|taken| taken == code);
        let code = typing_keys().filter(is_free).min_by_key(|code| wanted.contains(code))?;
        self.guests.insert(sym, code);
        Some((code, false))
    }

    /// The keymap to type it with, unless the layout itself will do.
    fn keymap(&self, layout: &KeyTable) -> Option<String> {
        if self.guests.is_empty() {
            return None;
        }
        let guests: HashMap<u32, Keysym> = self.guests.iter().map(|(sym, code)| (*code, *sym)).collect();
        let (mut keycodes, mut symbols) = (String::new(), String::new());
        for code in typing_keys().chain([TAB, RETURN, SHIFT, SPACE]) {
            let syms = match (guests.get(&code), layout.levels.get(&code)) {
                (Some(guest), _) => format!("0x{:08x}", guest.raw()),
                (None, Some([alone, 0])) => format!("0x{alone:08x}"),
                (None, Some([alone, shifted])) => format!("0x{alone:08x}, 0x{shifted:08x}"),
                (None, None) => continue,
            };
            keycodes.push_str(&format!("<K{code}> = {code};\n"));
            symbols.push_str(&format!("key <K{code}> {{[ {syms} ]}};\n"));
        }
        Some(format!(
            "xkb_keymap {{\nxkb_keycodes \"ri3\" {{ minimum = 8; maximum = 255;\n{keycodes}}};\n\
             xkb_types \"ri3\" {{ include \"complete\" }};\nxkb_compatibility \"ri3\" {{ include \"complete\" }};\n\
             xkb_symbols \"ri3\" {{\n{symbols}modifier_map Shift {{ <K{SHIFT}> }};\n}};\n}};\n"
        ))
    }
}

/// How to type `syms`: as few passages as their keys allow, in order.
fn passages(syms: &[Keysym], layout: &KeyTable) -> Vec<Passage> {
    let wanted: HashSet<u32> = syms.iter().filter_map(|sym| layout.typing_key(*sym)).map(|(code, _)| code).collect();
    let mut passages = vec![Passage::default()];
    for &sym in syms {
        let passage = passages.last_mut().expect("never empty");
        if let Some(stroke) = passage.place(sym, layout, &wanted) {
            passage.strokes.push(stroke);
            continue;
        }
        let mut next = Passage::default();
        let stroke = next.place(sym, layout, &wanted).expect("a new passage has keys left");
        next.strokes.push(stroke);
        passages.push(next);
    }
    passages
}

/// The text as keysyms. Line ends and tabs are the Return and Tab keys; other control characters are no text.
fn keysyms(text: &str) -> Result<Vec<Keysym>, String> {
    let text = text.replace("\r\n", "\n");
    let keysym = |c: char| match c {
        '\n' | '\r' => Ok(Keysym::Return),
        '\t' => Ok(Keysym::Tab),
        c if c.is_control() => Err(format!("cannot type the control character U+{:04X}; use the key action for keys", c as u32)),
        c => Some(xkb::utf32_to_keysym(c as u32)).filter(|s| s.raw() != 0).ok_or(format!("cannot type U+{:04X}", c as u32)),
    };
    text.chars().map(keysym).collect()
}

impl Ri3 {
    pub fn key_table(&mut self) -> Result<KeyTable, String> {
        let keymap = self.keymap_string();
        KeyTable::from_keymap(&keymap).ok_or_else(|| "could not read the keymap".into())
    }

    fn keymap_string(&mut self) -> String {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.with_xkb_state(self, |ctx| ctx.xkb().lock().unwrap().keymap_as_string())
    }

    /// Types `text` into the focused window.
    //
    // Text fields that use text-input (see `crate::text_input`) could take whole strings without any keys, emoji in
    // Chromium included. Apps only hear of it while there is an input method, so the agent would have to count as one.
    // This is the place to try that first, for everything between line ends and tabs.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        self.type_with_keys(&keysyms(text)?)
    }

    fn type_with_keys(&mut self, syms: &[Keysym]) -> Result<(), String> {
        let layout = self.key_table()?;
        let keyboard = self.seat.get_keyboard().unwrap();
        let original = self.keymap_string();
        let mut replaced = false;
        let mut result = Ok(());
        for passage in passages(syms, &layout) {
            let keymap = passage.keymap(&layout);
            if keymap.is_some() || replaced {
                replaced = keymap.is_some();
                result = keyboard.set_keymap_from_string(self, keymap.unwrap_or_else(|| original.clone()));
                if result.is_err() {
                    break;
                }
            }
            for (code, shift) in passage.strokes {
                if shift {
                    self.key(SHIFT, true);
                }
                self.key(code, true);
                self.key(code, false);
                if shift {
                    self.key(SHIFT, false);
                }
            }
        }
        if replaced || result.is_err() {
            result = result.and(keyboard.set_keymap_from_string(self, original));
        }
        result.map_err(|err| format!("cannot use a keymap for this text: {err:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(name: &str) -> KeyTable {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(&ctx, "", "", name, "", None, xkb::COMPILE_NO_FLAGS).unwrap();
        KeyTable::from_keymap(&keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).unwrap()
    }

    /// What the passages type, according to xkb, and how many keymaps that takes.
    fn typed(text: &str, layout_name: &str) -> (String, usize) {
        let layout = layout(layout_name);
        let passages = passages(&keysyms(text).unwrap(), &layout);
        let mut result = String::new();
        for passage in &passages {
            let keys = passage.keymap(&layout).map(|keymap| KeyTable::from_keymap(&keymap).expect("a valid keymap"));
            for (code, shift) in &passage.strokes {
                assert!(typing_keys().chain([TAB, RETURN, SPACE]).any(|key| key == *code), "key {code}");
                let sym = keys.as_ref().unwrap_or(&layout).levels[code][usize::from(*shift)];
                result.push(char::from_u32(xkb::keysym_to_utf32(sym.into())).unwrap());
            }
        }
        (result.replace('\r', "\n"), passages.len())
    }

    #[test]
    fn types_any_text_with_typing_keys() {
        let text = "Łódź żółw, zażółć gęślą jaźń!\n\tАя 🦊 {ok}";
        assert_eq!(typed(text, "us"), (text.into(), 1));
        assert_eq!(typed(text, "de"), (text.into(), 1));
        // Characters of the layout alone need no keymap.
        let table = layout("us");
        assert!(passages(&keysyms("Hello, World").unwrap(), &table)[0].keymap(&table).is_none());
    }

    #[test]
    fn goes_on_with_other_keys_when_there_are_too_many_characters() {
        let many: String = (' '..='~').chain('\u{a1}'..='\u{ac}').chain('\u{100}'..='\u{17f}').chain('\u{4e00}'..='\u{4e80}').collect();
        let (result, keymaps) = typed(&many.repeat(2), "us");
        assert_eq!(result, many.repeat(2));
        assert!(keymaps <= 14, "{keymaps} keymaps");
    }

    #[test]
    fn characters_of_the_layout_keep_their_keys() {
        let table = layout("us");
        let passages = passages(&keysyms("ałA").unwrap(), &table);
        assert_eq!(passages[0].strokes[0], (38, false));
        assert_eq!(passages[0].strokes[2], (38, true));
    }

    #[test]
    fn control_characters_are_no_text() {
        assert!(keysyms("a\u{1b}").is_err());
        assert_eq!(keysyms("a\r\n\t").unwrap(), [Keysym::a, Keysym::Return, Keysym::Tab]);
    }
}
