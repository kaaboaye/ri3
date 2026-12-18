//! Shortcuts of apps that work while other windows have the focus: push-to-talk, dictation, media and screenshot tools.
//!
//! - [`portal`] answers xdg-desktop-portal (GlobalShortcuts).
//! - [`store`] keeps what the user agreed to, [`question`] asks.
//! - [`trigger`] is what one presses.
//!
//! A key comes to an app in one of two ways. Either the config says so, `bindsym Scroll_Lock global APP_ID SHORTCUT_ID`:
//! then nothing is asked. Or the app proposes keys and the user agrees; those work in every binding mode, unless the
//! active one binds the same key: the user's own bindings win. A shortcut only takes a key while its app runs.
//!
//! The app hears of the press and of the release, whatever happens in between: the focus may move, the binding mode
//! change, the config be reloaded. Locking the screen, leaving for another VT and restarting ri3 count as a release,
//! since nobody would see the real one. The focused window sees nothing of the key. ri3 also releases it in its own idea
//! of the keyboard at once: so a program that types while it is held (dictation) does not run into it.

pub mod portal;
pub mod question;
pub mod store;
pub mod trigger;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smithay::backend::input::{InputTime, KeyState};
use smithay::input::keyboard::{Keycode, KeyboardSource, ModifiersState};
use smithay::wayland::virtual_keyboard::VirtualKeyboardDevice;
use smithay::wayland::xdg_activation::XdgActivationTokenData;

use ri3_config::config::{Binding, BindingInput};

use self::portal::{BindRequest, Bound, ShortcutsRequest, Signal, Wanted};
use self::question::{Asked, KeyList, Row};
use self::store::{Allowed, Store};
use self::trigger::Trigger;
use crate::bindings::{KeyEvent, binding_modifiers, current_modifiers, keysym_of};
use crate::portal::{RestoredSession, ToPortal};
use crate::prompt::{Action, Question, View};
use crate::state::Ri3;

/// Tokens that let an app raise a window in answer to a shortcut are good for this long.
const ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(10);

/// What is held down: a key or a mouse button (i3's number).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A virtual keyboard numbers its keys as it likes, so it matters which one it is. The real ones are one.
    Key { code: u32, keyboard: Option<VirtualKeyboardDevice> },
    Button(u32),
}

/// A connection of an app to its shortcuts.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    handle: String,
    app_id: String,
    frontend: String,
    /// What the app bound in this session, with what it was last told about. Until it does, it has the shortcuts the user
    /// allowed it before.
    bound: Option<Vec<SavedBound>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedBound {
    id: String,
    description: String,
    trigger: String,
}

impl Session {
    fn has(&self, store: &Store, id: &str) -> bool {
        match &self.bound {
            Some(bound) => bound.iter().any(|s| s.id == id),
            None => store.get(&self.app_id, id).is_some(),
        }
    }
}

/// A shortcut an app thinks is pressed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Pressed {
    session: String,
    id: String,
}

pub struct AppShortcuts {
    path: PathBuf,
    store: Store,
    /// Newest last.
    sessions: Vec<Session>,
    held: Vec<(Input, Pressed)>,
    /// The last key press, for a binding it runs.
    last_key: Option<(Input, InputTime)>,
    /// The key or button whose binding runs now.
    running: Option<(Input, InputTime)>,
    /// What was pressed when the ri3 before this one ended.
    interrupted: Vec<Pressed>,
}

impl AppShortcuts {
    /// Whether any global shortcut key or button is currently held down.
    pub fn has_held(&self) -> bool {
        !self.held.is_empty()
    }
}

impl Default for AppShortcuts {
    fn default() -> AppShortcuts {
        let path = Store::path();
        AppShortcuts {
            store: Store::load(&path),
            path,
            sessions: Vec::new(),
            held: Vec::new(),
            last_key: None,
            running: None,
            interrupted: Vec::new(),
        }
    }
}

/// What the next ri3 continues with.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SavedShortcuts {
    sessions: Vec<Session>,
    pressed: Vec<Pressed>,
}

impl AppShortcuts {
    pub fn save(&self) -> SavedShortcuts {
        let pressed = self.held.iter().map(|(_, pressed)| pressed.clone()).collect();
        SavedShortcuts { sessions: self.sessions.clone(), pressed }
    }

    pub fn adopt(&mut self, saved: SavedShortcuts) {
        self.sessions = saved.sessions;
        self.interrupted = saved.pressed;
    }

    pub fn restored_sessions(&self) -> Vec<RestoredSession> {
        let restored = |s: &Session| RestoredSession { handle: s.handle.clone(), frontend: s.frontend.clone() };
        self.sessions.iter().map(restored).collect()
    }

    /// Forgets sessions whose app knows they are over.
    pub fn close_sessions(&mut self, which: impl Fn(&SessionInfo) -> bool) {
        self.sessions.retain(|s| !which(&SessionInfo { handle: &s.handle, frontend: &s.frontend }));
        let sessions = &self.sessions;
        self.held.retain(|(_, pressed)| sessions.iter().any(|s| s.handle == pressed.session));
    }

    /// The session that gets this shortcut: of several instances of the app the newest. One that bound the shortcut
    /// itself comes before one that has it from earlier.
    fn session_for(&self, app_id: &str, id: &str) -> Option<&Session> {
        let having = || self.sessions.iter().rev().filter(|s| s.app_id == app_id && s.has(&self.store, id));
        having().find(|s| s.bound.is_some()).or_else(|| having().next())
    }

    /// Remembers the key or button a binding runs for: shortcuts the binding presses stay pressed as long as it is.
    pub fn binding_runs(&mut self, binding: &Binding) {
        self.running = match binding.input {
            _ if binding.release => None,
            // The wheel has no release.
            BindingInput::Button(4..=7) => None,
            BindingInput::Button(button) => Some((Input::Button(button), InputTime::now())),
            BindingInput::Keysym(_) | BindingInput::Keycode(_) => self.last_key.clone(),
        };
    }

    pub fn binding_ran(&mut self) {
        self.running = None;
    }

    pub fn last_key(&self) -> Option<(Input, InputTime)> {
        self.last_key.clone()
    }

    pub fn is_held(&self) -> bool {
        !self.held.is_empty()
    }

    /// Whether a key (of whatever keyboard) holds a shortcut.
    pub fn holds_key(&self, key: u32) -> bool {
        self.held.iter().any(|(held, _)| matches!(held, Input::Key { code, .. } if *code == key))
    }

    /// The key or button whose binding runs now.
    pub fn running(&self) -> Option<(Input, InputTime)> {
        self.running.clone()
    }
}

/// What tells sessions apart from outside.
pub struct SessionInfo<'a> {
    pub handle: &'a str,
    pub frontend: &'a str,
}

fn milliseconds(time: InputTime) -> u64 {
    time.micros() / 1000
}

/// The keys of a `bindsym` line.
fn binding_trigger(binding: &Binding) -> Option<Trigger> {
    let BindingInput::Keysym(name) = &binding.input else { return None };
    let key = keysym_of(name);
    (key.raw() != 0).then(|| Trigger::new(binding_modifiers(binding.modifiers), key))
}

/// The keys or the button of a binding, for people.
fn binding_description(binding: &Binding) -> String {
    let input = match &binding.input {
        BindingInput::Button(button) => format!("mouse button {button}"),
        BindingInput::Keycode(code) => format!("key {code}"),
        BindingInput::Keysym(name) => return binding_trigger(binding).map_or_else(|| name.clone(), |t| t.description()),
    };
    if binding.modifiers.is_empty() { input } else { format!("{}+{input}", binding.modifiers) }
}

impl Ri3 {
    // ----- keys -----

    /// The app shortcut a key press triggers. The caller has looked at the user's bindings first. With `inhibited` the
    /// focused app has all keys (see [`crate::shortcuts`]), these too.
    pub fn match_shortcut(&self, event: &KeyEvent, mods: &ModifiersState, inhibited: bool) -> Option<(String, String)> {
        if inhibited || self.app_shortcuts.sessions.is_empty() || event.release {
            return None;
        }
        let modifiers = current_modifiers(mods);
        let apps = self.app_shortcuts.store.apps.iter();
        let mut all = apps.flat_map(|(app_id, app)| app.shortcuts.iter().map(move |s| (app_id, s)));
        let (app_id, shortcut) = all.find(|(app_id, s)| {
            s.trigger().is_some_and(|trigger| trigger.matches(event, modifiers))
                && self.app_shortcuts.session_for(app_id, &s.id).is_some()
                && self.config_keys(app_id, &s.id).is_empty()
        })?;
        Some((app_id.clone(), shortcut.id.clone()))
    }

    /// Before a key goes anywhere else. Returns whether it is a key that holds a shortcut, which nobody else sees.
    pub fn shortcut_key(&mut self, code: Keycode, state: KeyState, time: InputTime) -> bool {
        let keyboard = self.input.virtual_keyboard().cloned();
        // Programs that type put any time into their events.
        let time = if keyboard.is_some() { InputTime::now() } else { time };
        let input = Input::Key { code: code.raw(), keyboard };
        if state == KeyState::Released {
            return self.release_shortcut_input(&input, time);
        }
        // Pressed again without a release: a repeat, from the session a nested ri3 runs in.
        let repeat = self.app_shortcuts.held.iter().any(|(held, _)| *held == input);
        self.app_shortcuts.last_key = Some((input, time));
        repeat
    }

    /// `global APP_ID SHORTCUT_ID`, or the keys the user agreed to. From a key or button it stays pressed until
    /// [`Ri3::release_shortcut_input`], otherwise it is pressed and released.
    pub fn press_shortcut(&mut self, app_id: &str, id: &str, input: Option<(Input, InputTime)>) {
        let Some(session) = self.app_shortcuts.session_for(app_id, id).filter(|_| !self.lock.locked) else {
            tracing::debug!(app_id, id, "nobody to tell about this shortcut");
            return;
        };
        let pressed = Pressed { session: session.handle.clone(), id: id.to_string() };
        let was_pressed = self.app_shortcuts.held.iter().any(|(_, held)| *held == pressed);
        if !was_pressed {
            tracing::debug!(app_id, id, "shortcut pressed");
            let time = milliseconds(input.as_ref().map_or_else(InputTime::now, |(_, time)| *time));
            let Pressed { session, id } = pressed.clone();
            let activation_token = self.shortcut_activation_token();
            self.tell_portal(ToPortal::Shortcuts(Signal::Activated { session, id, time, activation_token }));
        }
        match input {
            Some((input, _)) => {
                if let Input::Key { code, .. } = input {
                    self.forget_pressed_key(code.into());
                }
                self.app_shortcuts.held.push((input, pressed));
                // Should ri3 crash now, the next one tells the app that the key is not pressed anymore.
                self.save_soon();
            }
            None if !was_pressed => self.tell_released(pressed, InputTime::now()),
            None => {}
        }
    }

    /// The seat's keyboard forgets that this key is down: its release will not reach anybody, and a virtual keyboard can
    /// use the same number meanwhile.
    pub fn forget_pressed_key(&mut self, code: Keycode) {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.input_intercept(KeyboardSource::MAIN, self, code, KeyState::Released, |_, _, _| ());
    }

    /// A key or button was released. Returns whether it held a shortcut.
    pub fn release_shortcut_input(&mut self, input: &Input, time: InputTime) -> bool {
        let released: Vec<_> = self.app_shortcuts.held.extract_if(.., |(held, _)| held == input).map(|(_, p)| p).collect();
        for pressed in &released {
            // Something else may still hold the same shortcut.
            if !self.app_shortcuts.held.iter().any(|(_, held)| held == pressed) {
                self.tell_released(pressed.clone(), time);
            }
        }
        !released.is_empty()
    }

    /// Ends all presses whose release may never come, or must not be waited for.
    pub fn release_shortcuts(&mut self) {
        for (input, _) in self.app_shortcuts.held.clone() {
            self.release_shortcut_input(&input, InputTime::now());
        }
    }

    /// The keys of a virtual keyboard that is gone or numbers them anew.
    pub fn release_virtual_shortcuts(&mut self, device: &VirtualKeyboardDevice) {
        for (input, _) in self.app_shortcuts.held.clone() {
            if matches!(&input, Input::Key { keyboard: Some(keyboard), .. } if keyboard == device) {
                self.release_shortcut_input(&input, InputTime::now());
            }
        }
    }

    fn tell_released(&mut self, Pressed { session, id }: Pressed, time: InputTime) {
        tracing::debug!(id, "shortcut released");
        self.tell_portal(ToPortal::Shortcuts(Signal::Deactivated { session, id, time: milliseconds(time) }));
        self.save_soon();
    }

    /// With it the app can ask for one of its windows to get the focus.
    fn shortcut_activation_token(&mut self) -> String {
        let activation = &mut self.protocols.activation;
        activation.retain_tokens(|_, data| {
            data.client_id.is_some() || data.surface.is_some() || data.timestamp.elapsed() < ACTIVATION_TOKEN_TTL
        });
        let (token, _) = activation.create_external_token(XdgActivationTokenData::default());
        token.to_string()
    }

    // ----- what keys a shortcut has -----

    /// The keys and buttons the config binds to a shortcut.
    fn config_keys(&self, app_id: &str, id: &str) -> Vec<String> {
        let bindings = self.config.config.modes.iter().flat_map(|mode| &mode.bindings);
        let presses = |b: &&Binding| b.app_shortcuts().iter().any(|(app, shortcut)| app == app_id && shortcut == id);
        bindings.filter(presses).map(binding_description).collect()
    }

    /// Whether a binding in the config triggers on these keys.
    fn is_bound_to(&self, binding: &Binding, trigger: &Trigger) -> bool {
        let code_of = |trigger: &Trigger| self.seat.get_keyboard()?.keycode_for_keysym(trigger.key());
        match &binding.input {
            BindingInput::Keysym(_) => binding_trigger(binding).as_ref() == Some(trigger),
            BindingInput::Keycode(code) => {
                binding_modifiers(binding.modifiers) == trigger.modifiers()
                    && code_of(trigger).is_some_and(|key| key.raw() == *code)
            }
            BindingInput::Button(_) => false,
        }
    }

    /// What the app shows its user about a shortcut.
    fn trigger_description(&self, app_id: &str, id: &str) -> String {
        let keys = self.config_keys(app_id, id);
        if !keys.is_empty() {
            return keys.join(", ");
        }
        self.app_shortcuts.store.get(app_id, id).and_then(Allowed::trigger).map(|t| t.description()).unwrap_or_default()
    }

    /// Who else uses these keys, if anybody: a binding in the config or another app.
    fn key_taken(&self, trigger: &Trigger, app_id: &str, id: &str) -> Option<String> {
        let bindings = self.config.config.mode(ri3_config::config::DEFAULT_MODE).into_iter().flat_map(|mode| &mode.bindings);
        let own = |b: &Binding| b.app_shortcuts().iter().any(|(app, shortcut)| app == app_id && shortcut == id);
        if let Some(binding) = bindings.into_iter().find(|b| self.is_bound_to(b, trigger) && !own(b)) {
            return Some(format!("your binding for \"{}\"", binding.command));
        }
        let (app, shortcut) = self.app_shortcuts.store.holder(trigger, app_id, id)?;
        Some(format!("{app} ({})", shortcut.description))
    }

    // ----- the portal -----

    pub fn shortcuts_request(&mut self, request: ShortcutsRequest) {
        match request {
            ShortcutsRequest::Create { session: handle, app_id, frontend } => {
                self.app_shortcuts.sessions.push(Session { handle, app_id, frontend, bound: None });
                self.save_soon();
            }
            ShortcutsRequest::Bind(request) => self.bind_shortcuts(request),
            ShortcutsRequest::List { session, reply } => {
                if let Some(session) = self.app_shortcuts.sessions.iter().find(|s| s.handle == session) {
                    let _ = reply.send(self.shortcuts_of(session));
                }
            }
            ShortcutsRequest::Configure { session } => {
                if let Some(session) = self.app_shortcuts.sessions.iter().find(|s| s.handle == session) {
                    self.configure_shortcuts(session.app_id.clone());
                }
            }
        }
    }

    /// What a session has now.
    fn shortcuts_of(&self, session: &Session) -> Vec<Bound> {
        let app_id = &session.app_id;
        let bound = |id: &str, description: &str| Bound {
            id: id.to_string(),
            description: description.to_string(),
            trigger: self.trigger_description(app_id, id),
        };
        match &session.bound {
            Some(shortcuts) => shortcuts.iter().map(|s| bound(&s.id, &s.description)).collect(),
            None => {
                let allowed = self.app_shortcuts.store.apps.get(app_id).into_iter().flat_map(|app| &app.shortcuts);
                allowed.map(|s| bound(&s.id, &s.description)).collect()
            }
        }
    }

    /// Whether the app may have this shortcut without a question: the user agreed before, or wrote it into the config.
    fn is_allowed(&self, app_id: &str, id: &str) -> bool {
        self.app_shortcuts.store.get(app_id, id).is_some() || !self.config_keys(app_id, id).is_empty()
    }

    fn bind_shortcuts(&mut self, request: BindRequest) {
        let Some(session) = self.app_shortcuts.sessions.iter().find(|s| s.handle == request.session) else { return };
        let app_id = session.app_id.clone();
        let new: Vec<Wanted> = request.shortcuts.iter().filter(|s| !self.is_allowed(&app_id, &s.id)).cloned().collect();
        let never = self.app_shortcuts.store.apps.get(&app_id).is_some_and(|app| app.never);
        tracing::info!(app = %app_id, shortcuts = request.shortcuts.len(), new = new.len(), never, "an app binds shortcuts");
        if new.is_empty() {
            return self.finish_bind(&app_id, request);
        }
        if never {
            return self.refuse_bind(&app_id, request);
        }
        self.ask(Question::Shortcuts(Asked { app_id, request: Some(request), shortcuts: new }));
    }

    /// Answers the app: it has everything it asked for.
    fn finish_bind(&mut self, app_id: &str, request: BindRequest) {
        // The app asks for all its shortcuts at once: what is not among them is gone, unless another instance has it.
        let sessions = self.app_shortcuts.sessions.iter().filter(|s| s.app_id == app_id && s.handle != request.session);
        let others: Vec<String> = sessions.flat_map(|s| s.bound.iter().flatten()).map(|s| s.id.clone()).collect();
        if let Some(app) = self.app_shortcuts.store.apps.get_mut(app_id) {
            let before = app.clone();
            app.shortcuts.retain(|s| others.contains(&s.id) || request.shortcuts.iter().any(|wanted| wanted.id == s.id));
            for wanted in &request.shortcuts {
                if let Some(known) = app.shortcuts.iter_mut().find(|s| s.id == wanted.id) {
                    known.description.clone_from(&wanted.description);
                }
            }
            if *app != before {
                self.app_shortcuts.store.save(&self.app_shortcuts.path);
            }
        }
        let bound = self.set_bound(app_id, &request);
        let _ = request.reply.send(bound);
    }

    /// The app does not get what is new. What it had before keeps working in this session.
    fn refuse_bind(&mut self, app_id: &str, mut request: BindRequest) {
        request.shortcuts.retain(|s| self.is_allowed(app_id, &s.id));
        self.set_bound(app_id, &request);
    }

    fn set_bound(&mut self, app_id: &str, request: &BindRequest) -> Vec<Bound> {
        let bound = request.shortcuts.iter().map(|s| Bound {
            id: s.id.clone(),
            description: s.description.clone(),
            trigger: self.trigger_description(app_id, &s.id),
        });
        let bound: Vec<Bound> = bound.collect();
        let saved = |b: &Bound| SavedBound { id: b.id.clone(), description: b.description.clone(), trigger: b.trigger.clone() };
        if let Some(session) = self.app_shortcuts.sessions.iter_mut().find(|s| s.handle == request.session) {
            session.bound = Some(bound.iter().map(saved).collect());
        }
        self.save_soon();
        bound
    }

    /// Tells apps whose keys are not what they were told, after a reload or a change by the user.
    pub fn announce_shortcuts(&mut self) {
        let mut changed = Vec::new();
        for session in &self.app_shortcuts.sessions {
            let now = self.shortcuts_of(session);
            let told = session.bound.iter().flatten().map(|s| &s.trigger);
            if session.bound.is_some() && !now.iter().map(|b| &b.trigger).eq(told) {
                changed.push((session.handle.clone(), now));
            }
        }
        for (handle, now) in changed {
            let session = self.app_shortcuts.sessions.iter_mut().find(|s| s.handle == handle);
            for (told, now) in session.into_iter().flat_map(|s| s.bound.iter_mut().flatten()).zip(&now) {
                told.trigger.clone_from(&now.trigger);
            }
            self.tell_portal(ToPortal::Shortcuts(Signal::Changed { session: handle, shortcuts: now }));
        }
        self.save_soon();
    }

    /// After a start that continues another ri3: its crash may have left apps with a key that seems to be held, and the
    /// config may have changed.
    pub fn announce_restored_shortcuts(&mut self) {
        for pressed in std::mem::take(&mut self.app_shortcuts.interrupted) {
            self.tell_released(pressed, InputTime::now());
        }
        self.announce_shortcuts();
    }

    /// Tells the apps that their sessions are over.
    pub fn end_shortcut_sessions(&mut self) {
        for session in std::mem::take(&mut self.app_shortcuts.sessions) {
            self.tell_portal(ToPortal::SessionClosed(session.handle));
        }
    }

    // ----- the question -----

    /// Shows the keys of an app, to change them.
    fn configure_shortcuts(&mut self, app_id: String) {
        let wanted = |s: &Allowed| Wanted { id: s.id.clone(), description: s.description.clone(), preferred: None };
        let app = self.app_shortcuts.store.apps.get(&app_id).into_iter();
        let shortcuts: Vec<Wanted> = app.flat_map(|app| app.shortcuts.iter().map(wanted)).collect();
        let is_open = |q: &Question| matches!(q, Question::Shortcuts(asked) if asked.app_id == app_id && asked.request.is_none());
        if !shortcuts.is_empty() && !self.prompts.open().is_some_and(|(question, _)| is_open(question)) {
            self.ask(Question::Shortcuts(Asked { app_id, request: None, shortcuts }));
        }
    }

    pub fn shortcuts_list(&self, asked: &Asked) -> KeyList {
        let mut rows: Vec<Row> = Vec::new();
        for wanted in &asked.shortcuts {
            let (mut trigger, mut note) = (None, String::new());
            if asked.request.is_none() {
                trigger = self.app_shortcuts.store.get(&asked.app_id, &wanted.id).and_then(Allowed::trigger);
                if !self.config_keys(&asked.app_id, &wanted.id).is_empty() {
                    note = format!("your config has {} for this", self.trigger_description(&asked.app_id, &wanted.id));
                }
            } else if let Some(Ok(preferred)) = wanted.preferred.as_deref().map(Trigger::parse) {
                let keys = preferred.description();
                let twice = rows.iter().find(|row| row.trigger == Some(preferred));
                let twice = twice.map(|row| format!("\"{}\"", row.description));
                match self.key_taken(&preferred, &asked.app_id, &wanted.id).or(twice) {
                    Some(owner) => note = format!("the app proposes {keys}, which belongs to {owner}"),
                    None if preferred.is_for_typing() => {
                        note = format!("the app proposes {keys}, which no other app would get anymore");
                    }
                    None => trigger = Some(preferred),
                }
            }
            rows.push(Row { id: wanted.id.clone(), description: wanted.description.clone(), trigger, note });
        }
        let output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        KeyList::new(&asked.app_id, rows, asked.request.is_some(), output, Instant::now())
    }

    /// The user pressed new keys for the selected shortcut.
    pub fn change_listed_keys(&mut self, trigger: Trigger) {
        let Some((Question::Shortcuts(asked), View::KeyList(list))) = self.prompts.open() else { return };
        let twice = list.holder(&trigger).map(|row| format!("\"{}\"", row.description));
        let taken = self.key_taken(&trigger, &asked.app_id, &list.selected().id).or(twice);
        let Some(list) = self.prompts.key_list() else { return };
        match taken {
            Some(owner) => list.refuse_keys(format!("{} belongs to {owner}", trigger.description())),
            None if trigger.is_for_typing() => {
                list.set_keys(Some(trigger), "no other app will get this key anymore".into());
            }
            None => drop(list.set_keys(Some(trigger), String::new())),
        }
        self.needs_redraw = true;
    }

    /// The user agreed to what the list shows.
    pub fn allow_shortcuts(&mut self, asked: Asked, list: KeyList) {
        let app = self.app_shortcuts.store.apps.entry(asked.app_id.clone()).or_default();
        app.never = false;
        for row in list.rows {
            app.set(Allowed { id: row.id, description: row.description, trigger: row.trigger.map(|t| t.to_string()) });
        }
        tracing::info!(app = %asked.app_id, "the user allowed an app its shortcuts");
        self.app_shortcuts.store.save(&self.app_shortcuts.path);
        match asked.request {
            Some(request) => self.finish_bind(&asked.app_id, request),
            None => self.release_shortcuts(),
        }
        self.announce_shortcuts();
    }

    /// The user refused an app its shortcuts.
    pub fn refuse_shortcuts(&mut self, asked: Asked, never: bool) {
        let Some(request) = asked.request else { return };
        tracing::info!(app = %asked.app_id, never, "the user refused an app its shortcuts");
        if never {
            self.app_shortcuts.store.apps.entry(asked.app_id.clone()).or_default().never = true;
            self.app_shortcuts.store.save(&self.app_shortcuts.path);
        }
        self.refuse_bind(&asked.app_id, request);
    }

    // ----- ri3-msg -----

    /// `ri3-msg -t shortcuts [JSON]`: what apps have, and changing it. Without an action the list, else
    /// `{"action":"bind","app_id":A,"shortcut":ID,"trigger":"CTRL+F9"}` (also before the app asks),
    /// `{"action":"unbind","app_id":A,"shortcut":ID}` (allowed, but without keys), `{"action":"forget","app_id":A}` (with
    /// `"shortcut"` only that one: the app has to ask again), `{"action":"configure","app_id":A}` (the list on the screen)
    /// and, for the question on the screen, `allow`, `cancel` and `never`.
    pub fn handle_shortcuts_ipc(&mut self, payload: &[u8]) -> Value {
        let request: Value = match payload.iter().all(u8::is_ascii_whitespace) {
            true => json!({}),
            false => match serde_json::from_slice(payload) {
                Ok(request) => request,
                Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
            },
        };
        match self.shortcuts_ipc(&request) {
            Ok(()) => json!({ "success": true }),
            Err(None) => self.shortcuts_status(),
            Err(Some(error)) => json!({ "success": false, "error": error }),
        }
    }

    /// `Err(None)` asks for the list.
    fn shortcuts_ipc(&mut self, request: &Value) -> Result<(), Option<String>> {
        let text = |name: &str| request[name].as_str().ok_or_else(|| Some(format!("\"{name}\" is missing")));
        let action = match request["action"].as_str().unwrap_or("status") {
            "status" => return Err(None),
            "bind" => {
                let (app_id, id) = (text("app_id")?.to_string(), text("shortcut")?.to_string());
                let trigger = Trigger::parse(text("trigger")?).map_err(Some)?;
                if let Some(owner) = self.key_taken(&trigger, &app_id, &id) {
                    return Err(Some(format!("{} belongs to {owner}", trigger.description())));
                }
                self.change_keys(app_id, id, Some(trigger));
                return Ok(());
            }
            "unbind" => {
                let (app_id, id) = (text("app_id")?.to_string(), text("shortcut")?.to_string());
                if self.app_shortcuts.store.get(&app_id, &id).is_none() {
                    return Err(Some("no such shortcut".into()));
                }
                self.change_keys(app_id, id, None);
                return Ok(());
            }
            "forget" => return self.forget_shortcuts(text("app_id")?, request["shortcut"].as_str()).map_err(Some),
            "configure" => {
                let app_id = text("app_id")?.to_string();
                if self.app_shortcuts.store.apps.get(&app_id).is_none_or(|app| app.shortcuts.is_empty()) {
                    return Err(Some("this app has no shortcuts".into()));
                }
                self.configure_shortcuts(app_id);
                return Ok(());
            }
            "allow" => Action::Allow,
            "cancel" => Action::Cancel,
            "never" => Action::Never,
            other => return Err(Some(format!("unknown action {other:?}"))),
        };
        if !matches!(self.prompts.open(), Some((Question::Shortcuts(_), _))) {
            return Err(Some("no question about shortcuts is open".into()));
        }
        self.prompt_action(action);
        Ok(())
    }

    fn change_keys(&mut self, app_id: String, id: String, trigger: Option<Trigger>) {
        self.release_shortcuts();
        let app = self.app_shortcuts.store.apps.entry(app_id).or_default();
        let description = app.get(&id).map_or_else(|| id.clone(), |known| known.description.clone());
        app.set(Allowed { id, description, trigger: trigger.map(|t| t.to_string()) });
        self.app_shortcuts.store.save(&self.app_shortcuts.path);
        self.announce_shortcuts();
    }

    /// Takes back what the user agreed to.
    fn forget_shortcuts(&mut self, app_id: &str, id: Option<&str>) -> Result<(), String> {
        self.release_shortcuts();
        let store = &mut self.app_shortcuts.store;
        let known = store.apps.get_mut(app_id).ok_or("no such app")?;
        match id {
            Some(id) if known.get(id).is_none() => return Err("no such shortcut".into()),
            Some(id) => known.shortcuts.retain(|s| s.id != id),
            None => drop(store.apps.remove(app_id)),
        }
        self.app_shortcuts.store.save(&self.app_shortcuts.path);
        // Running sessions lose them too.
        let lost = |state: &Ri3, s: &SavedBound| !state.is_allowed(app_id, &s.id);
        let mut sessions = std::mem::take(&mut self.app_shortcuts.sessions);
        let mut changed = Vec::new();
        for session in sessions.iter_mut().filter(|s| s.app_id == app_id) {
            let Some(bound) = &mut session.bound else { continue };
            let before = bound.len();
            bound.retain(|s| !lost(self, s));
            if bound.len() != before {
                changed.push(session.handle.clone());
            }
        }
        self.app_shortcuts.sessions = sessions;
        for handle in changed {
            let session = self.app_shortcuts.sessions.iter().find(|s| s.handle == handle).expect("just seen");
            let shortcuts = self.shortcuts_of(session);
            self.tell_portal(ToPortal::Shortcuts(Signal::Changed { session: handle, shortcuts }));
        }
        self.save_soon();
        Ok(())
    }

    fn shortcuts_status(&self) -> Value {
        let mut apps: Vec<(&str, Vec<(&str, &str)>)> = Vec::new();
        for (app_id, app) in &self.app_shortcuts.store.apps {
            apps.push((app_id, app.shortcuts.iter().map(|s| (s.id.as_str(), s.description.as_str())).collect()));
        }
        // Shortcuts from the config are not in the store.
        let sessions = self.app_shortcuts.sessions.iter();
        for (session, s) in sessions.flat_map(|session| session.bound.iter().flatten().map(move |s| (session, s))) {
            let app = match apps.iter_mut().position(|(app_id, _)| *app_id == session.app_id) {
                Some(i) => &mut apps[i],
                None => apps.push_mut((&session.app_id, Vec::new())),
            };
            if !app.1.iter().any(|(id, _)| *id == s.id) {
                app.1.push((&s.id, &s.description));
            }
        }
        let shortcut = |app_id: &str, id: &str, description: &str| {
            let trigger = self.app_shortcuts.store.get(app_id, id).and_then(Allowed::trigger);
            json!({
                "id": id,
                "description": description,
                "keys": self.trigger_description(app_id, id),
                "trigger": trigger.map(|t| t.to_string()),
                "from_config": !self.config_keys(app_id, id).is_empty(),
                "taken_by": trigger.and_then(|t| self.key_taken(&t, app_id, id)),
                "pressed": self.app_shortcuts.session_for(app_id, id).is_some_and(|s| {
                    self.app_shortcuts.held.iter().any(|(_, held)| held.session == s.handle && held.id == id)
                }),
            })
        };
        let apps: Vec<Value> = apps
            .iter()
            .map(|(app_id, shortcuts)| {
                json!({
                    "app_id": app_id,
                    "running": self.app_shortcuts.sessions.iter().any(|s| s.app_id == *app_id),
                    "never_ask": self.app_shortcuts.store.apps.get(*app_id).is_some_and(|app| app.never),
                    "shortcuts": shortcuts.iter().map(|(id, text)| shortcut(app_id, id, text)).collect::<Vec<_>>(),
                })
            })
            .collect();
        let question = match self.prompts.open() {
            Some((Question::Shortcuts(asked), View::KeyList(list))) => json!({
                "app_id": asked.app_id,
                "shortcuts": list.rows.iter().map(|row| json!({
                    "id": row.id,
                    "description": row.description,
                    "trigger": row.trigger.map(|t| t.to_string()),
                    "note": row.note,
                })).collect::<Vec<_>>(),
            }),
            _ => Value::Null,
        };
        json!({ "success": true, "portal": self.portal.is_some(), "apps": apps, "question": question })
    }
}
