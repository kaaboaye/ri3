//! Typing text.
//!
//! Text is typed with keys: pages see real key presses, for shortcuts, suggestions as you type and checks of what is
//! typed. Chromium cuts characters beyond U+FFFF (most emoji) to 16 bits that come as keys, though, so text with such
//! characters goes as a whole into a text field that speaks text-input (see [`crate::text_input`]), as from an input
//! method. In a session the agent counts as one, so apps enable their fields. Line ends and tabs are keys all the same.
//!
//! Characters of the session's keyboard layout are typed with their own keys. For others the layout is replaced for a
//! moment by one that has them on keys of this text's characters the layout does not need. Only keys that type
//! something on every keyboard are used for that: browsers also go by the physical key, so a letter on the place of
//! Escape would be Escape to them.
//!
//! What is to be typed goes out at the end of the event loop iteration, when ri3 has read everything the apps said
//! until then. Text crossing a message of the app would be dropped by some (see [`crate::text_input`]), so text for a
//! field also waits until the app answered what it got before and has not said anything for a moment. `ri3-agent` waits
//! until everything is typed before it goes on. Typing also waits while the app has not taken enough of what it got
//! (see [`super::ack`]): an app that does not keep up would lose its connection.
//!
//! Text with characters beyond U+FFFF right after a click: the app has not enabled the field yet, Chromium only once
//! its renderer (another process) has put the text cursor there. Such text waits until the app took the click and
//! enabled a field, as keys would cut those characters. If none is enabled within [`FIELD`], it is not typed at all
//! (`no_text_field`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::input::keyboard::{Keysym, xkb};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::state::Ri3;
use crate::text_input::Text;

/// Text for a field goes out in parts of at most so many bytes, as Wayland's messages are small.
const COMMIT: usize = 1000;
/// How long text for a field waits for the app to answer what it got before, how long the app has to be quiet then, and
/// how often it looks.
const ANSWER: Duration = Duration::from_millis(150);
const QUIET: Duration = Duration::from_millis(40);
const LOOK: Duration = Duration::from_millis(5);
/// How long text that needs a text field waits for the app to enable one.
const FIELD: Duration = Duration::from_secs(1);

/// Whether text has characters that do not arrive intact as keys everywhere.
pub(super) fn needs_text_input(text: &str) -> bool {
    text.chars().any(|c| c as u32 > 0xffff)
}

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
    min_keycode: u32,
    max_keycode: u32,
}

impl KeyTable {
    pub fn from_keymap(keymap_text: &str) -> Option<KeyTable> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_string(&ctx, keymap_text.to_string(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)?;
        let min_keycode = keymap.min_keycode().raw();
        let max_keycode = keymap.max_keycode().raw();
        let mut table = KeyTable { keys: HashMap::new(), levels: HashMap::new(), min_keycode, max_keycode };
        for code in min_keycode..=max_keycode {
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

    pub fn contains_keycode(&self, xkb_code: u32) -> bool {
        (self.min_keycode..=self.max_keycode).contains(&xkb_code)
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

/// Text and keys waiting to be typed.
#[derive(Default)]
pub struct Typing {
    queue: VecDeque<Piece>,
    /// What the app with the text field had committed when it got something last, and when that was.
    sent: Option<(Option<u32>, Instant)>,
    /// What it had committed when that last changed.
    seen: Option<(Option<u32>, Instant)>,
    /// A timer looks again.
    waiting: bool,
    /// Since when text waits for the app to enable a text field.
    field_wait: Option<Instant>,
    /// Why what was left was not typed, until the agent hears it.
    failure: Option<String>,
}

impl Typing {
    /// How much is still to be typed.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// Forgets what is still to be typed.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.field_wait = None;
    }

    /// Why the rest of the text was not typed, once.
    pub fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }
}

enum Piece {
    Text(String),
    /// Return or Tab.
    Key(Keysym),
}

/// The text in pieces: what is between line ends and tabs, and those.
fn pieces(text: &str) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut run = String::new();
    for c in text.replace("\r\n", "\n").chars() {
        let key = match c {
            '\n' | '\r' => Keysym::Return,
            '\t' => Keysym::Tab,
            c => {
                run.push(c);
                continue;
            }
        };
        if !run.is_empty() {
            pieces.push(Piece::Text(std::mem::take(&mut run)));
        }
        pieces.push(Piece::Key(key));
    }
    if !run.is_empty() {
        pieces.push(Piece::Text(run));
    }
    pieces
}

/// Splits text into parts of at most `max` bytes, between characters.
fn parts(text: &str, max: usize) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = rest.len().min(max);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (part, after) = rest.split_at(end);
        parts.push(part);
        rest = after;
    }
    parts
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
    pub fn key_table(&mut self) -> Result<Rc<KeyTable>, String> {
        let id = self.seat.get_keyboard().unwrap().keymap_file().id();
        if let Some((cached_id, table)) = &self.agent.key_table
            && *cached_id == id
        {
            return Ok(Rc::clone(table));
        }
        let keymap = self.keymap_string();
        let table = Rc::new(KeyTable::from_keymap(&keymap).ok_or_else(|| "could not read the keymap".to_string())?);
        self.agent.key_table = Some((id, Rc::clone(&table)));
        Ok(table)
    }

    fn keymap_string(&mut self) -> String {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.with_xkb_state(self, |ctx| ctx.xkb().lock().unwrap().keymap_as_string())
    }

    /// Types `text` into the focused window, at the end of the event loop iteration. Fails before typing anything if
    /// the text has characters that cannot be typed.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        keysyms(text)?;
        self.agent.typing.failure = None;
        self.agent.typing.queue.extend(pieces(text));
        Ok(())
    }

    /// Types what is waiting: into a text field with text-input where the focus is in one, else with keys. `hurry`: also
    /// what would have to wait for the app.
    pub fn type_queued(&mut self, hurry: bool) {
        while let Some(piece) = self.agent.typing.queue.pop_front() {
            // The app takes what it got before first; an answer goes on.
            if self.agent.acks.backlogged() && !hurry {
                self.agent.typing.queue.push_front(piece);
                return;
            }
            let commits = self.text_fields.active_commits();
            let typing = &mut self.agent.typing;
            if typing.seen.is_none_or(|(seen, _)| seen != commits) {
                typing.seen = Some((commits, Instant::now()));
            }
            let result = match piece {
                Piece::Text(text) if commits.is_none() && needs_text_input(&text) && !hurry => match self.await_field() {
                    Some(true) => {
                        self.agent.typing.queue.push_front(Piece::Text(text));
                        return self.look_again();
                    }
                    Some(false) => {
                        let left = self.agent.typing.queue.len() + 1;
                        self.agent.typing.clear();
                        self.agent.typing.failure = Some(format!(
                            "no text field has the text cursor: the window did not enable one within {} s, and \
                             characters beyond U+FFFF (most emoji) would arrive wrong as keys. Nothing was typed from \
                             {:?} on ({left} parts). Click into a text field first",
                            FIELD.as_secs(),
                            text.chars().take(20).collect::<String>()
                        ));
                        return;
                    }
                    None => keysyms(&text).and_then(|syms| self.type_with_keys(&syms)),
                },
                Piece::Text(mut text) if commits.is_some() && needs_text_input(&text) => {
                    let answered = typing.sent.is_none_or(|(before, at)| before != commits || at.elapsed() >= ANSWER);
                    let quiet = typing.seen.is_none_or(|(_, at)| at.elapsed() >= QUIET);
                    // After a click, the text goes to the field the click put the text cursor in.
                    let taken = !self.agent.acks.outstanding();
                    if !(answered && quiet && taken) && !hurry {
                        self.agent.typing.queue.push_front(Piece::Text(text));
                        return self.look_again();
                    }
                    let part = parts(&text, COMMIT)[0].len();
                    let rest = text.split_off(part);
                    if !rest.is_empty() {
                        self.agent.typing.queue.push_front(Piece::Text(rest));
                    }
                    self.text_fields.write(Text { commit: Some(text), ..Text::default() });
                    Ok(())
                }
                Piece::Text(text) => keysyms(&text).and_then(|syms| self.type_with_keys(&syms)),
                Piece::Key(key) => self.type_with_keys(&[key]),
            };
            let now = Instant::now();
            self.agent.typing.sent = Some((commits, now));
            self.agent.typing.seen = Some((commits, now));
            self.agent.typing.field_wait = None;
            self.agent.record_action();
            if let Err(err) = result {
                tracing::warn!(err, "cannot type");
            }
        }
    }

    /// Whether text that needs a text field waits for one: `Some(true)` while the app may still enable one,
    /// `Some(false)` when it did not in time, `None` if the app has none (keys work there: GTK without text-input,
    /// X11 apps).
    fn await_field(&mut self) -> Option<bool> {
        let x11 = self.text_fields.surface_client_is_xwayland();
        if !self.text_fields.focused_app_has_fields() || x11 {
            self.agent.typing.field_wait = None;
            return None;
        }
        // First the app takes the click that may have put the text cursor into a field.
        if self.agent.acks.outstanding() {
            return Some(true);
        }
        let since = *self.agent.typing.field_wait.get_or_insert_with(Instant::now);
        Some(since.elapsed() < FIELD)
    }

    fn look_again(&mut self) {
        if std::mem::replace(&mut self.agent.typing.waiting, true) {
            return;
        }
        let _ = self.loop_handle.insert_source(Timer::from_duration(LOOK), |_, _, state| {
            state.agent.typing.waiting = false;
            state.type_queued(false);
            TimeoutAction::Drop
        });
    }

    fn type_with_keys(&mut self, syms: &[Keysym]) -> Result<(), String> {
        let layout = self.key_table()?;
        let keyboard = self.seat.get_keyboard().unwrap();
        let mut original: Option<String> = None;
        let mut replaced = false;
        let mut result = Ok(());
        for passage in passages(syms, &layout) {
            let keymap = passage.keymap(&layout);
            if keymap.is_some() || replaced {
                let saved = original.get_or_insert_with(|| self.keymap_string());
                replaced = keymap.is_some();
                result = keyboard.set_keymap_from_string(self, keymap.unwrap_or_else(|| saved.clone()));
                self.agent_input(super::ack::Device::Keyboard, super::ack::KEYMAP);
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
        if (replaced || result.is_err())
            && let Some(saved) = original
        {
            result = result.and(keyboard.set_keymap_from_string(self, saved));
            self.agent_input(super::ack::Device::Keyboard, super::ack::KEYMAP);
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
    fn line_ends_and_tabs_are_keys_between_the_text() {
        let kinds: Vec<String> = pieces("ab\r\n\tc🦊\n")
            .into_iter()
            .map(|piece| match piece {
                Piece::Text(text) => text,
                Piece::Key(key) => format!("<{}>", key.name().unwrap_or_default()),
            })
            .collect();
        assert_eq!(kinds, ["ab", "<XK_Return>", "<XK_Tab>", "c🦊", "<XK_Return>"]);
    }

    #[test]
    fn long_text_goes_in_parts_between_characters() {
        let text = "żółw🦊".repeat(300);
        let parts = parts(&text, COMMIT);
        assert!(parts.iter().all(|part| part.len() <= COMMIT));
        assert_eq!(parts.concat(), text);
    }

    #[test]
    fn control_characters_are_no_text() {
        assert!(keysyms("a\u{1b}").is_err());
        assert_eq!(keysyms("a\r\n\t").unwrap(), [Keysym::a, Keysym::Return, Keysym::Tab]);
    }
}
