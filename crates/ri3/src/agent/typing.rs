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
//!
//! An X11 app looks up what a key types only when it handles it, in the keymap the X server has then: a temporary
//! keymap stays until the app answered that it handled the keys (see [`crate::x11_keymap`]), and what follows waits.
//! Into an X11 window that cannot answer (no `_NET_WM_PING`), text that needs one is not typed (`x11_unsupported`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ri3_tree::{ConId, Owner};
use smithay::input::keyboard::{Keysym, xkb};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::xwayland::X11Surface;

use super::Failure;
use crate::focus::KeyboardFocusTarget;
use crate::state::Ri3;
use crate::text_input::{Text, TextFieldFocus};
use crate::x11_keymap::Barrier;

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

/// Snapshot of compositor-level keyboard focus (container, Wayland surface / X11 window, and text-input field).
#[derive(Clone, PartialEq)]
struct FocusSnapshot {
    window: Option<ConId>,
    target: Option<KeyboardFocusTarget>,
    text_field: TextFieldFocus,
}

/// What focus invariant a queued typing operation must preserve.
enum TypingGuard {
    /// Secret entry or explicit `focus_serial`: must keep exact `(window, surface, text_field)`.
    Exact(FocusSnapshot),
    /// Strictly pinned window (`target_window_id` or explicit `window`): must keep focus on `window`, or a same-process
    /// dialog if allowed.
    Window { window: ConId, allow_dialogs_pid: Option<u32> },
    /// Default unpinned batch typing: aborts with `WindowGone` only if the window receiving the text disappears.
    Alive(ConId),
}

/// A temporary keymap an X11 app still has to look its keys up in (see [`crate::x11_keymap`]).
struct Hold {
    barrier: Barrier,
    /// The keymap to put back then.
    restore: String,
}

/// Why a guarded typing queue was aborted mid-flight.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    FocusChanged,
    WindowGone,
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
    /// Why what was left was not typed (its code and message), until the agent hears it.
    failure: Option<(&'static str, String)>,
    /// A temporary keymap that waits for an X11 app; what is queued waits for it.
    hold: Option<Hold>,
    /// Last observed compositor focus tuple and its monotonic serial.
    last_focus: Option<FocusSnapshot>,
    focus_serial: u64,
    /// When set, queued typing is bound to this focus invariant and aborted immediately if it breaks.
    guard: Option<TypingGuard>,
    /// Set when a guarded typing queue was aborted due to focus/window change; cleared on the next `type` call.
    aborted: Option<AbortReason>,
    /// The guarded text is a secret: failures do not quote it.
    secret: bool,
}

impl Typing {
    /// How much is still to be typed, a keymap an X11 app has to answer for included.
    pub fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.hold.is_some())
    }

    /// Forgets what is still to be typed.
    pub fn clear(&mut self) {
        wipe(&mut self.queue);
        self.field_wait = None;
        self.guard = None;
    }

    /// Why the rest of the text was not typed (its code and message), once.
    pub fn take_failure(&mut self) -> Option<(&'static str, String)> {
        self.failure.take()
    }

    /// Whether the last guarded typing operation was aborted because focus changed mid-flight.
    pub fn was_aborted(&self) -> bool {
        self.aborted.is_some()
    }

    /// Why the last guarded typing operation was aborted, if it was.
    pub fn abort_reason(&self) -> Option<AbortReason> {
        self.aborted
    }

    fn abort_guarded(&mut self, reason: AbortReason) {
        wipe(&mut self.queue);
        self.guard = None;
        self.aborted = Some(reason);
    }
}

/// Empties a queue, wiping its text first: it may be part of a secret.
fn wipe(queue: &mut VecDeque<Piece>) {
    for piece in queue.iter_mut() {
        if let Piece::Text(text) = piece {
            // Safety: zeroing the bytes of an owned String right before it is dropped.
            unsafe { text.as_bytes_mut().fill(0) };
        }
    }
    queue.clear();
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
        self.agent.typing.secret = false;
        self.agent.typing.queue.extend(pieces(text));
        Ok(())
    }

    /// Observes live keyboard focus (window, surface/popup/X11 target, and text-input field generation), increments
    /// `focus_serial` on any change, and immediately aborts any guarded typing queue whose bound focus no longer matches.
    pub(super) fn sync_focus_serial(&mut self) -> u64 {
        let live = FocusSnapshot {
            window: self.tree.focused(&Owner::User),
            target: self.seat.get_keyboard().and_then(|k| k.current_focus()),
            text_field: self.text_fields.focus_state(),
        };
        if self.agent.typing.last_focus.as_ref() != Some(&live) {
            self.agent.typing.last_focus = Some(live.clone());
            self.agent.typing.focus_serial = self.agent.typing.focus_serial.wrapping_add(1).max(1);
        }
        let abort = match self.agent.typing.guard.as_ref() {
            Some(TypingGuard::Exact(snap)) if snap != &live => Some(AbortReason::FocusChanged),
            Some(TypingGuard::Window { window, allow_dialogs_pid }) => {
                let ok = live.window == Some(*window)
                    || live.window.is_some_and(|focused| {
                        allow_dialogs_pid.is_some() && self.is_dialog_of(focused, *window, *allow_dialogs_pid)
                    });
                if ok {
                    None
                } else if self.tree.all_windows().contains(window) {
                    Some(AbortReason::FocusChanged)
                } else {
                    Some(AbortReason::WindowGone)
                }
            }
            Some(TypingGuard::Alive(window)) if !self.tree.all_windows().contains(window) => {
                Some(AbortReason::WindowGone)
            }
            _ => None,
        };
        if let Some(reason) = abort {
            self.agent.typing.abort_guarded(reason);
        }
        self.agent.typing.focus_serial
    }

    /// Atomically verifies `expected_window`/`prev_window` and `expected_focus_serial` (when provided), binds the
    /// typing queue to the focus target, and queues `text` to be typed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn type_text_guarded(
        &mut self,
        text: &str,
        expected_window: Option<u64>,
        prev_window: Option<u64>,
        prev_pid: Option<u32>,
        prev_dialog: bool,
        expected_focus_serial: Option<u64>,
        allow_dialogs_pid: Option<u32>,
        is_secret: bool,
        exact_window: bool,
        guard_alive_focused: bool,
    ) -> Result<(), Failure> {
        let live_serial = self.sync_focus_serial();
        let exact = is_secret || expected_focus_serial.is_some() || exact_window;
        if let Some(window) = expected_window {
            if exact {
                if self.tree.focused(&Owner::User).map(|con| con.0) != Some(window) {
                    return Err(Failure::new("focus_changed", "another window has the focus now; nothing was typed"));
                }
            } else {
                self.check_target_window(window, allow_dialogs_pid)?;
            }
        } else if let Some(prev) = prev_window {
            self.check_window_alive(prev, prev_pid, prev_dialog)?;
        }
        if let Some(serial) = expected_focus_serial
            && serial != live_serial
        {
            return Err(Failure::new("focus_changed", "keyboard focus or text field changed before typing; nothing was typed"));
        }
        if exact && self.agent.typing.last_focus.as_ref().and_then(|f| f.target.as_ref()).is_none() {
            return Err(Failure::new("focus_changed", "no surface has keyboard focus; nothing was typed"));
        }
        if let Err(err) = keysyms(text) {
            // The message quotes the character.
            return Err(if is_secret { Failure::new("invalid_params", "cannot type one of the characters") } else { Failure::from(err) });
        }
        // Nothing of it is typed where the keymap the text needs would be gone before the window looked its keys up.
        if self.keyboard_x11().is_some() && self.needs_keymap(text) && self.x11_keymap_barrier().is_err() {
            return Err(Failure::new("x11_unsupported", format!("{X11_UNCONFIRMED}; nothing was typed")));
        }
        self.agent.typing.aborted = None;
        self.agent.typing.failure = None;
        self.agent.typing.secret = is_secret;
        self.agent.typing.guard = if exact {
            self.agent.typing.last_focus.clone().map(TypingGuard::Exact)
        } else if let Some(w) = expected_window {
            Some(TypingGuard::Window { window: ConId(w), allow_dialogs_pid })
        } else if guard_alive_focused || prev_window.is_some() {
            self.tree.focused(&Owner::User).map(TypingGuard::Alive)
        } else {
            None
        };
        self.agent.typing.queue.extend(pieces(text));
        Ok(())
    }

    /// Types one character of a secret (`ri3-agent` checks the field between them), only into `window` and only while the
    /// focus is still as it was at `focus_serial`. Accepting it marks the window as one a secret was typed into, before
    /// anything of it is shown (see [`super::SecretGuard`]); `page` is kept with that for `ri3-agent`.
    pub(super) fn type_secret(&mut self, text: &str, r: &serde_json::Value) -> Result<serde_json::Value, Failure> {
        let (Some(window), Some(focus_serial)) = (r["window"].as_u64(), r["focus_serial"].as_u64()) else {
            return Err("a secret needs window and focus_serial".into());
        };
        // Return or Tab would send a form or run a line in a terminal with only part of it.
        if text.chars().count() != 1 || text.chars().any(char::is_control) {
            return Err("a secret goes one character at a time, without control characters".into());
        }
        // Xwayland keeps an X11 window's own title (`_NET_WM_NAME`), where ri3 cannot hide it from X11 tools.
        if self.tree.all_windows().into_iter().any(|con| con.0 == window && self.tree.get(con).window.as_ref().is_some_and(|w| w.x11_id.is_some())) {
            return Err(Failure::new("x11_unsupported", "no secrets into X11 windows"));
        }
        self.type_text_guarded(text, Some(window), None, None, false, Some(focus_serial), None, true, true, false)?;
        let page = r["page"].clone();
        let known = self.agent.secret_guards.iter().find(|guard| guard.window == window && guard.page == page);
        let serial = match known {
            Some(guard) => guard.serial,
            None => {
                self.agent.secret_serial += 1;
                let serial = self.agent.secret_serial;
                let pid = self.window_pid(ri3_tree::ConId(window));
                self.agent.secret_guards.push(super::SecretGuard::new(serial, window, pid, page));
                serial
            }
        };
        Ok(serde_json::json!({ "success": true, "secret_guard": serial }))
    }

    /// Types what is waiting: into a text field with text-input where the focus is in one, else with keys. `hurry`: also
    /// what would have to wait for the app.
    pub fn type_queued(&mut self, hurry: bool) {
        loop {
            // A temporary keymap waits until an X11 app looked its keys up, and what comes after waits with it, also
            // in a hurry: else it would be wrong.
            if !self.typing_hold_released() {
                return;
            }
            if self.agent.typing.queue.is_empty() {
                break;
            }
            self.sync_focus_serial();
            let Some(piece) = self.agent.typing.queue.pop_front() else { break };
            // A new window gets its keys with its first picture (see [`crate::focus`]); a keymap of this text's own would
            // be gone by then.
            if self.windows.withheld.is_some() && !hurry {
                self.agent.typing.queue.push_front(piece);
                return self.look_again();
            }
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
                        // A secret is not quoted.
                        let from = match self.agent.typing.secret {
                            true => "there".to_string(),
                            false => format!("{:?}", text.chars().take(20).collect::<String>()),
                        };
                        let mut text = text;
                        // Safety: zeroing the bytes of an owned String right before it is dropped.
                        unsafe { text.as_bytes_mut().fill(0) };
                        self.agent.typing.clear();
                        self.agent.typing.failure = Some(("no_text_field", format!(
                            "no text field has the text cursor: the window did not enable one within {} s, and \
                             characters beyond U+FFFF (most emoji) would arrive wrong as keys. Nothing was typed from \
                             {from} on ({left} parts). Click into a text field first",
                            FIELD.as_secs(),
                        )));
                        return;
                    }
                    None => self.type_text_with_keys(text),
                },
                Piece::Text(mut text) if commits.is_some() && needs_text_input(&text) => {
                    let answered = typing.sent.is_none_or(|(before, at)| before != commits || at.elapsed() >= ANSWER);
                    let quiet = typing.seen.is_none_or(|(_, at)| at.elapsed() >= QUIET);
                    // After a click, the text goes to the field the click put the text cursor in.
                    let taken = !self.agent.acks.pending();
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
                    // Input as keys are: what the app draws for it is not drawn at the pace of the typing before it.
                    self.agent.burst.record_input(Instant::now());
                    Ok(())
                }
                Piece::Text(text) => self.type_text_with_keys(text),
                Piece::Key(key) => self.type_with_keys(&[key]).map(|_| ()),
            };
            let now = Instant::now();
            self.agent.typing.sent = Some((commits, now));
            self.agent.typing.seen = Some((commits, now));
            self.agent.typing.field_wait = None;
            self.agent.record_action();
            if let Err(err) = result {
                if self.agent.typing.guard.is_some() {
                    tracing::warn!("cannot type guarded text");
                } else {
                    tracing::warn!(err, "cannot type");
                }
            }
        }
        self.agent.typing.guard = None;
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
        if self.agent.acks.pending() {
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

    /// Types a text with keys. What has to wait for an X11 app (see [`Ri3::type_with_keys`]) goes back to the queue.
    fn type_text_with_keys(&mut self, mut text: String) -> Result<(), String> {
        let syms = keysyms(&text)?;
        let typed = self.type_with_keys(&syms)?;
        if typed < syms.len() {
            // A text piece has no line ends or tabs: a character is a key.
            let rest: String = text.chars().skip(typed).collect();
            self.agent.typing.queue.push_front(Piece::Text(rest));
        }
        // Safety: zeroing the bytes of an owned String right before it is dropped.
        unsafe { text.as_bytes_mut().fill(0) };
        Ok(())
    }

    /// Types `syms` with keys, and says how many. Characters the layout lacks are typed with a temporary keymap, put
    /// back after them. Into an X11 window it stays until the window has looked its keys up (see [`crate::x11_keymap`]):
    /// its keys are the last of this call, and what follows waits in the queue.
    fn type_with_keys(&mut self, syms: &[Keysym]) -> Result<usize, String> {
        let layout = self.key_table()?;
        let keyboard = self.seat.get_keyboard().unwrap();
        let mut original: Option<String> = None;
        let mut replaced = false;
        let mut result = Ok(());
        let mut typed = 0;
        for passage in passages(syms, &layout) {
            let keymap = passage.keymap(&layout);
            let barrier = match keymap.is_some() {
                true => match self.x11_keymap_barrier() {
                    Ok(barrier) => barrier,
                    Err(()) => {
                        self.refuse_x11_keymap();
                        result = Err("the X11 window cannot confirm keys typed with another keymap".to_string());
                        break;
                    }
                },
                false => None,
            };
            if keymap.is_some() || replaced {
                let saved = original.get_or_insert_with(|| self.keymap_string());
                replaced = keymap.is_some();
                result = keyboard
                    .set_keymap_from_string(self, keymap.unwrap_or_else(|| saved.clone()))
                    .map_err(|err| format!("cannot use a keymap for this text: {err:?}"));
                self.agent_input(super::ack::Device::Keyboard, super::ack::KEYMAP);
                if result.is_err() {
                    break;
                }
            }
            for &(code, shift) in &passage.strokes {
                if shift {
                    self.key(SHIFT, true);
                }
                self.key(code, true);
                self.key(code, false);
                if shift {
                    self.key(SHIFT, false);
                }
            }
            typed += passage.strokes.len();
            if let Some(mut barrier) = barrier {
                // The keymap stays: the window asks the X server for it when it handles the keys.
                self.flush_for_x11();
                barrier.keys_out();
                let restore = original.take().expect("a temporary keymap replaced it");
                self.agent.typing.hold = Some(Hold { barrier, restore });
                self.watch_typing_hold();
                return Ok(typed);
            }
        }
        if (replaced || result.is_err())
            && let Some(saved) = original
        {
            let restored = keyboard.set_keymap_from_string(self, saved);
            self.agent_input(super::ack::Device::Keyboard, super::ack::KEYMAP);
            result = result.and(restored.map_err(|err| format!("cannot put the keymap back: {err:?}")));
        }
        result.map(|()| typed)
    }

    /// Whether the text needs a temporary keymap: it has characters the layout does not have on keys for typing.
    fn needs_keymap(&mut self, text: &str) -> bool {
        let (Ok(layout), Ok(syms)) = (self.key_table(), keysyms(text)) else { return false };
        passages(&syms, &layout).iter().any(|passage| passage.keymap(&layout).is_some())
    }

    /// The window cannot say when it looked keys up (no `_NET_WM_PING`): nothing more is typed.
    fn refuse_x11_keymap(&mut self) {
        let left = self.agent.typing.queue.len() + 1;
        self.agent.typing.clear();
        self.agent.typing.failure = Some(("x11_unsupported", format!("{X11_UNCONFIRMED}; {left} parts of the text were not typed")));
    }

    /// Puts back the keymap an X11 app had to look its keys up in once it has, or went away, or did not answer within
    /// [`crate::x11_keymap::PATIENCE`]. Whether nothing waits for it any more.
    fn typing_hold_released(&mut self) -> bool {
        let Some(hold) = &self.agent.typing.hold else { return true };
        let (through, alive) = (hold.barrier.through(), hold.barrier.alive());
        let late = hold.barrier.started.elapsed() >= crate::x11_keymap::PATIENCE;
        if !through && alive && !late {
            return false;
        }
        if !through && alive {
            let left = self.agent.typing.queue.len();
            self.agent.typing.clear();
            self.agent.typing.failure = Some(("not_responding", format!(
                "the X11 window did not say within {} s that it took the keys typed into it, so it may show other \
                 characters than were typed; {left} parts of the text were not typed",
                crate::x11_keymap::PATIENCE.as_secs()
            )));
        }
        self.release_typing_keymap();
        true
    }

    /// An X11 window answered `_NET_WM_PING`: typing goes on once the keymap that waited for it may go.
    pub fn typing_x11_answer(&mut self, surface: &X11Surface, stamp: u32) {
        if self.agent.typing.hold.as_mut().is_some_and(|hold| hold.barrier.answered(surface, stamp)) {
            self.type_queued(false);
        }
    }

    /// An X11 window went away: typing goes on if a keymap waited for it.
    pub fn typing_x11_gone(&mut self, surface: &X11Surface) {
        if self.agent.typing.hold.as_ref().is_some_and(|hold| hold.barrier.is_for(surface)) {
            self.type_queued(false);
        }
    }

    /// Puts back at once the keymap that a temporary one for an X11 app replaced: before other keys, which need it.
    pub fn release_typing_keymap(&mut self) {
        let Some(hold) = self.agent.typing.hold.take() else { return };
        let keyboard = self.seat.get_keyboard().unwrap();
        if let Err(err) = keyboard.set_keymap_from_string(self, hold.restore) {
            tracing::error!(?err, "cannot put the keymap back");
        }
        self.agent_input(super::ack::Device::Keyboard, super::ack::KEYMAP);
    }

    /// Looks again when an X11 app took too long to answer: answers come as events, silence does not.
    fn watch_typing_hold(&mut self) {
        let timer = Timer::from_duration(crate::x11_keymap::PATIENCE + Duration::from_millis(1));
        let _ = self.loop_handle.insert_source(timer, |_, _, state| {
            state.type_queued(false);
            TimeoutAction::Drop
        });
    }
}

/// Why text is not typed into an X11 window that cannot answer `_NET_WM_PING`.
const X11_UNCONFIRMED: &str = "this X11 window cannot say when it took keys (it does not answer _NET_WM_PING), and \
    characters the keyboard layout does not have reach X11 apps only through a keymap that has to stay until they did, \
    so they would arrive as other characters. Type only characters of the layout there, use set_text (where the app has \
    an accessibility tree), or run the app on Wayland";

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
