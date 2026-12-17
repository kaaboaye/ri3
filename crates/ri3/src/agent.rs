//! Computer Use for AI agents.
//!
//! In the user's ri3 this manages agent sessions: each session is a separate ri3 process (`--agent NAME`)
//! shown as a window on its own workspace. Inside a session ri3, it performs the Computer Use actions on the
//! session's own seat. Action names and parameters follow Anthropic's computer-use toolset; coordinates are
//! pixels of the session's screenshots, which are scaled down to fit [`SCREENSHOT_MAX`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command};

use base64::Engine;
use ri3_config::config::{AssignTarget, Assignment};
use ri3_config::criteria::Criteria;
use ri3_tree::Owner;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{Keysym, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::utils::{Logical, Point};

use crate::backend::Screenshot;
use crate::ipc::runtime_dir;
use crate::state::Ri3;

/// Screenshots are scaled down to fit this size, as computer-use models expect.
pub const SCREENSHOT_MAX: (u32, u32) = (1280, 800);

/// Set for a session's ri3 when its D-Bus session bus is its own.
pub const PRIVATE_BUS_ENV: &str = "RI3_PRIVATE_BUS";

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// A running agent session, seen from the user's ri3.
pub struct Session {
    pub workspace: String,
    pub socket: PathBuf,
    /// Its process group.
    pid: u32,
    /// Not for sessions the previous ri3 started.
    child: Option<Child>,
}

/// A session as the next ri3 finds it after a restart.
#[derive(Serialize, Deserialize)]
pub struct SavedSession {
    name: String,
    workspace: String,
    socket: PathBuf,
    pid: u32,
}

impl Session {
    /// Ends the session and everything started in it (its ri3, Xwayland, D-Bus daemon and apps share one
    /// process group): SIGTERM now, SIGKILL for whatever is left a moment later.
    fn is_running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => std::path::Path::new(&format!("/proc/{}", self.pid)).exists(),
        }
    }

    fn stop(mut self) {
        use smithay::reexports::rustix::process::{Pid, Signal, kill_process_group};
        let pid = Pid::from_raw(self.pid as i32);
        if let Some(pid) = pid {
            let _ = kill_process_group(pid, Signal::TERM);
        }
        let _ = std::fs::remove_file(&self.socket);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Some(pid) = pid {
                let _ = kill_process_group(pid, Signal::KILL);
            }
            let _ = self.child.as_mut().map(Child::wait);
        });
    }
}

#[derive(Default)]
pub struct Sessions {
    sessions: HashMap<String, Session>,
}

impl Sessions {
    pub fn save(&self) -> Vec<SavedSession> {
        let save = |(name, s): (&String, &Session)| SavedSession {
            name: name.clone(),
            workspace: s.workspace.clone(),
            socket: s.socket.clone(),
            pid: s.pid,
        };
        self.sessions.iter().map(save).collect()
    }

    /// Takes over the sessions of the previous ri3.
    pub fn adopt(&mut self, saved: Vec<SavedSession>) {
        for SavedSession { name, workspace, socket, pid } in saved {
            self.sessions.insert(name, Session { workspace, socket, pid, child: None });
        }
    }

    /// Stops every session (when ri3 exits).
    pub fn stop_all(&mut self) {
        for (_, session) in self.sessions.drain() {
            session.stop();
        }
    }
}

fn error(message: impl Into<String>) -> Value {
    json!({ "success": false, "error": message.into() })
}

/// The socket of the agent session called `name`.
pub fn session_socket(name: &str) -> PathBuf {
    runtime_dir().join(format!("agent-{name}.sock"))
}

/// Where a session keeps what should outlive it, like browser profiles:
/// `$XDG_STATE_HOME/ri3/sessions/NAME`.
pub fn session_state_dir(name: &str) -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = || std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state"));
    state.or_else(home).unwrap_or_else(std::env::temp_dir).join("ri3/sessions").join(name)
}

fn valid_session_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn point(v: &Value) -> Option<(f64, f64)> {
    let a = v.as_array()?;
    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

/// Modifier names accepted in key combos and click modifiers, with their keysyms.
fn modifier_keysym(name: &str) -> Option<Keysym> {
    Some(match name.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Keysym::Control_L,
        "shift" => Keysym::Shift_L,
        "alt" => Keysym::Alt_L,
        "super" | "meta" | "cmd" | "win" | "logo" => Keysym::Super_L,
        "altgr" => Keysym::ISO_Level3_Shift,
        _ => return None,
    })
}

/// A key name as agents write it (xdotool/xkb names, plus common aliases).
fn key_keysym(name: &str) -> Option<Keysym> {
    let alias = match name.to_ascii_lowercase().as_str() {
        "enter" => "Return",
        "esc" => "Escape",
        "pageup" | "page_up" => "Prior",
        "pagedown" | "page_down" => "Next",
        "del" => "Delete",
        "ins" => "Insert",
        "space" => "space",
        "backspace" => "BackSpace",
        "tab" => "Tab",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "home" => "Home",
        "end" => "End",
        _ => name,
    };
    let sym = xkb::keysym_from_name(alias, xkb::KEYSYM_NO_FLAGS);
    if sym.raw() != 0 {
        return Some(sym);
    }
    let sym = xkb::keysym_from_name(alias, xkb::KEYSYM_CASE_INSENSITIVE);
    if sym.raw() != 0 {
        return Some(sym);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(xkb::utf32_to_keysym(c as u32)),
        _ => None,
    }
}

/// Where each keysym sits in a keymap: keycode and whether Shift is needed.
struct KeyTable {
    keys: HashMap<u32, (u32, bool)>,
}

impl KeyTable {
    fn from_keymap(keymap_text: &str) -> Option<KeyTable> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_string(&ctx, keymap_text.to_string(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::COMPILE_NO_FLAGS)?;
        let mut keys = HashMap::new();
        for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            for level in 0..2u32 {
                for sym in keymap.key_get_syms_by_level(code.into(), 0, level) {
                    keys.entry(sym.raw()).or_insert((code, level == 1));
                }
            }
        }
        Some(KeyTable { keys })
    }

    fn find(&self, sym: Keysym) -> Option<(u32, bool)> {
        self.keys.get(&sym.raw()).copied()
    }
}

/// A keymap that puts `syms` on keycodes 9, 10, … so any Unicode text can be typed (like `wtype`).
fn typing_keymap(syms: &[Keysym]) -> String {
    let mut keycodes = String::new();
    let mut symbols = String::new();
    for (i, sym) in syms.iter().enumerate() {
        let code = 9 + i;
        keycodes.push_str(&format!("<K{i}> = {code};\n"));
        symbols.push_str(&format!("key <K{i}> {{[ 0x{:08x} ]}};\n", sym.raw()));
    }
    format!(
        "xkb_keymap {{\nxkb_keycodes \"ri3\" {{ minimum = 8; maximum = 255;\n{keycodes}}};\n\
         xkb_types \"ri3\" {{ include \"complete\" }};\nxkb_compatibility \"ri3\" {{ include \"complete\" }};\n\
         xkb_symbols \"ri3\" {{\n{symbols}}};\n}};\n"
    )
}

impl Ri3 {
    /// Handles an `Ri3Agent` IPC request.
    pub fn handle_agent_request(&mut self, payload: &[u8]) -> Value {
        let request: Value = match serde_json::from_slice(payload) {
            Ok(v) => v,
            Err(err) => return error(format!("invalid JSON: {err}")),
        };
        let action = request["action"].as_str().unwrap_or("");
        match action {
            "session_start" | "session_stop" | "session_list" if self.agent_name.is_none() => {
                self.handle_session_request(action, &request)
            }
            "session_start" | "session_stop" | "session_list" => {
                error("this is an agent session; manage sessions through the user's ri3")
            }
            _ if self.agent_name.is_none() && action != "screenshot" => {
                error("not an agent session: start one with `ri3-agent session start NAME`")
            }
            _ => self.computer_use(action, &request),
        }
    }

    fn handle_session_request(&mut self, action: &str, request: &Value) -> Value {
        match action {
            "session_list" => {
                self.reap_sessions();
                let list: Vec<Value> = self
                    .sessions
                    .sessions
                    .iter()
                    .map(|(name, s)| json!({ "name": name, "workspace": s.workspace, "socket": s.socket }))
                    .collect();
                json!({ "success": true, "sessions": list })
            }
            "session_start" => {
                let Some(name) = request["name"].as_str().filter(|n| valid_session_name(n)) else {
                    return error("session names are 1-64 characters of A-Z a-z 0-9 - _ .");
                };
                self.reap_sessions();
                if let Some(s) = self.sessions.sessions.get(name) {
                    return json!({ "success": true, "name": name, "workspace": s.workspace, "socket": s.socket, "existing": true });
                }
                match self.start_session(name) {
                    Ok(s) => json!({ "success": true, "name": name, "workspace": s.0, "socket": s.1 }),
                    Err(err) => error(err),
                }
            }
            "session_stop" => {
                let name = request["name"].as_str().unwrap_or("");
                match self.sessions.sessions.remove(name) {
                    Some(s) => {
                        s.stop();
                        json!({ "success": true })
                    }
                    None => error(format!("no session called {name:?}")),
                }
            }
            _ => unreachable!(),
        }
    }

    /// Forgets sessions whose process exited.
    fn reap_sessions(&mut self) {
        self.sessions.sessions.retain(|_, s| s.is_running());
    }

    /// Spawns `ri3 --agent NAME` inside our session; its window goes to a new workspace "N: NAME".
    fn start_session(&mut self, name: &str) -> Result<(String, PathBuf), String> {
        let used: Vec<String> = self.sessions.sessions.values().map(|s| s.workspace.clone()).collect();
        let num = (11..)
            .find(|&n| {
                self.tree.workspace_by_number(n).is_none() && !used.iter().any(|w| ri3_tree::con::workspace_number(w) == n)
            })
            .unwrap();
        let workspace = format!("{num}: {name}");
        let socket = session_socket(name);
        let _ = std::fs::remove_file(&socket);

        let mut criteria = Criteria::default();
        criteria.add("class", Some("^ri3-agent$"));
        criteria.add("title", Some(&format!("^ri3 agent: {}$", regex_escape(name))));
        self.tree.settings.assign.push(Assignment { criteria, target: AssignTarget::Workspace(workspace.clone()) });

        let exe = std::env::current_exe().map_err(|e| format!("cannot find the ri3 binary: {e}"))?;
        // A private D-Bus session keeps portals (file chooser) and notifications inside the session. Without it
        // they would show up in the user's, so there is no fallback.
        if !which("dbus-run-session") {
            return Err("agent sessions need dbus-run-session (package dbus)".into());
        }
        let mut cmd = Command::new("dbus-run-session");
        cmd.arg("--").arg(&exe).env(PRIVATE_BUS_ENV, "1");
        // Its own process group, so stopping the session reaches everything started in it.
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        cmd.arg("--agent")
            .arg(name)
            .arg("--ipc-socket")
            .arg(&socket)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env_remove("DISPLAY")
            .env_remove(ri3_ipc::SOCKET_ENV)
            .env_remove(ri3_ipc::RI3_SOCKET_ENV)
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        let child = cmd.spawn().map_err(|e| format!("failed to start the session: {e}"))?;
        let session = Session { workspace: workspace.clone(), socket: socket.clone(), pid: child.id(), child: Some(child) };
        self.sessions.sessions.insert(name.to_string(), session);
        self.save_soon();
        Ok((workspace, socket))
    }

    // ----- inside an agent session -----

    fn output_size(&self) -> (i32, i32) {
        self.space
            .outputs()
            .next()
            .and_then(|o| o.current_mode())
            .map(|m| (m.size.w, m.size.h))
            .unwrap_or(crate::backend::nested::DEFAULT_SIZE)
    }

    /// Screenshot pixels per output pixel.
    fn screenshot_scale(&self) -> f64 {
        let (w, h) = self.output_size();
        (SCREENSHOT_MAX.0 as f64 / w as f64).min(SCREENSHOT_MAX.1 as f64 / h as f64).min(1.0)
    }

    fn to_output(&self, (x, y): (f64, f64)) -> Point<f64, Logical> {
        let s = self.screenshot_scale();
        (x / s, y / s).into()
    }

    fn capture(&mut self) -> Result<Screenshot, String> {
        let output = self.space.outputs().next().cloned().ok_or("no output")?;
        let (mut scene, backend) = self.scene();
        backend.screenshot(&mut scene, &output)
    }

    fn computer_use(&mut self, action: &str, r: &Value) -> Value {
        let mutating = !matches!(action, "screenshot" | "zoom" | "cursor_position" | "windows" | "wait");
        if mutating && self.user_in_control {
            return error("user_in_control: the user is working in this session right now; wait and try again");
        }
        let result = match action {
            "screenshot" => self.capture().map(|shot| {
                let scaled = scale_image(&shot, self.screenshot_scale());
                image_reply(&scaled)
            }),
            "zoom" => {
                let region = r["region"].as_array().and_then(|a| {
                    let v: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
                    (v.len() == 4).then(|| (v[0], v[1], v[2], v[3]))
                });
                match region {
                    None => Err("zoom needs region: [x0, y0, x1, y1]".into()),
                    Some((x0, y0, x1, y1)) => self.capture().map(|shot| {
                        let s = self.screenshot_scale();
                        image_reply(&crop(&shot, x0 / s, y0 / s, x1 / s, y1 / s))
                    }),
                }
            }
            "mouse_move" => self.require_point(r, "coordinate").map(|p| {
                self.pointer_to(p);
                json!({ "success": true })
            }),
            "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
                if let Some(p) = point(&r["coordinate"]) {
                    self.pointer_to(self.to_output(p));
                }
                let button = match action {
                    "right_click" => BTN_RIGHT,
                    "middle_click" => BTN_MIDDLE,
                    _ => BTN_LEFT,
                };
                let count = match action {
                    "double_click" => 2,
                    "triple_click" => 3,
                    _ => 1,
                };
                let mods: Vec<Keysym> =
                    r["text"].as_str().unwrap_or("").split('+').filter(|s| !s.is_empty()).filter_map(modifier_keysym).collect();
                self.with_modifiers(&mods, |state| {
                    for _ in 0..count {
                        state.button(button, true);
                        state.button(button, false);
                    }
                })
                .map(|_| json!({ "success": true }))
            }
            "left_mouse_down" | "left_mouse_up" => {
                if let Some(p) = point(&r["coordinate"]) {
                    self.pointer_to(self.to_output(p));
                }
                // Modifiers are held around the press or release only, e.g. for a `floating_modifier` drag.
                let mods: Vec<Keysym> =
                    r["text"].as_str().unwrap_or("").split('+').filter(|s| !s.is_empty()).filter_map(modifier_keysym).collect();
                let down = action == "left_mouse_down";
                self.with_modifiers(&mods, |state| state.button(BTN_LEFT, down)).map(|_| json!({ "success": true }))
            }
            "left_click_drag" => match (point(&r["start_coordinate"]), point(&r["coordinate"])) {
                (Some(a), Some(b)) => {
                    self.pointer_to(self.to_output(a));
                    self.button(BTN_LEFT, true);
                    let (a, b) = (self.to_output(a), self.to_output(b));
                    for i in 1..=10 {
                        let t = i as f64 / 10.0;
                        self.pointer_to((a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t).into());
                    }
                    self.button(BTN_LEFT, false);
                    Ok(json!({ "success": true }))
                }
                _ => Err("left_click_drag needs start_coordinate and coordinate".into()),
            },
            "cursor_position" => {
                let p = self.seat.get_pointer().unwrap().current_location();
                let s = self.screenshot_scale();
                Ok(json!({ "success": true, "coordinate": [(p.x * s).round() as i64, (p.y * s).round() as i64] }))
            }
            "scroll" => {
                if let Some(p) = point(&r["coordinate"]) {
                    self.pointer_to(self.to_output(p));
                }
                let amount = r["scroll_amount"].as_f64().unwrap_or(3.0);
                let (h, v) = match r["scroll_direction"].as_str().unwrap_or("down") {
                    "up" => (0.0, -amount),
                    "down" => (0.0, amount),
                    "left" => (-amount, 0.0),
                    "right" => (amount, 0.0),
                    other => return error(format!("unknown scroll_direction {other:?}")),
                };
                self.scroll(h, v);
                Ok(json!({ "success": true }))
            }
            "type" => match r["text"].as_str() {
                Some(text) => self.type_text(text).map(|_| json!({ "success": true })),
                None => Err("type needs text".into()),
            },
            "key" | "key_down" | "key_up" => match r["text"].as_str() {
                Some(combo) => {
                    let repeat = r["repeat"].as_u64().unwrap_or(1).clamp(1, 100);
                    let mut result = Ok(());
                    for _ in 0..repeat {
                        result = self.key_combo(combo, action != "key_up", action != "key_down");
                        if result.is_err() {
                            break;
                        }
                    }
                    result.map(|_| json!({ "success": true }))
                }
                None => Err(format!("{action} needs text, e.g. \"ctrl+l\"")),
            },
            "launch" => match r["command"].as_str() {
                Some(command) => {
                    self.spawn(command);
                    Ok(json!({ "success": true }))
                }
                None => Err("launch needs command".into()),
            },
            "windows" => Ok(self.windows_reply()),
            "wait" => Ok(json!({ "success": true })),
            other => Err(format!("unknown action {other:?}")),
        };
        self.apply_layout();
        result.unwrap_or_else(error)
    }

    fn require_point(&self, r: &Value, key: &str) -> Result<Point<f64, Logical>, String> {
        point(&r[key]).map(|p| self.to_output(p)).ok_or_else(|| format!("missing {key}: [x, y]"))
    }

    // Agent input goes through the same paths as the user's devices: bindings, drags, the session lock.

    fn pointer_to(&mut self, location: Point<f64, Logical>) {
        self.pointer_motion_to(location, InputTime::now());
    }

    fn button(&mut self, button: u32, pressed: bool) {
        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
        self.pointer_button(button, state, InputTime::now());
    }

    fn scroll(&mut self, horizontal: f64, vertical: f64) {
        use smithay::backend::input::{Axis, AxisSource};
        let mut frame = AxisFrame::new(InputTime::now()).source(AxisSource::Wheel);
        for (axis, clicks) in [(Axis::Horizontal, horizontal), (Axis::Vertical, vertical)] {
            if clicks != 0.0 {
                frame = frame.value(axis, clicks * 15.0).v120(axis, (clicks * 120.0) as i32);
            }
        }
        self.pointer_axis(frame);
    }

    fn key(&mut self, keycode: u32, pressed: bool) {
        let state = if pressed { KeyState::Pressed } else { KeyState::Released };
        self.handle_key(keycode.into(), state, InputTime::now());
    }

    fn keymap_string(&mut self) -> String {
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.with_xkb_state(self, |ctx| ctx.xkb().lock().unwrap().keymap_as_string())
    }

    fn key_table(&mut self) -> Result<KeyTable, String> {
        let keymap = self.keymap_string();
        KeyTable::from_keymap(&keymap).ok_or_else(|| "could not read the keymap".into())
    }

    /// Holds `mods` down around `f`.
    fn with_modifiers(&mut self, mods: &[Keysym], f: impl FnOnce(&mut Self)) -> Result<(), String> {
        let table = self.key_table()?;
        let codes: Vec<u32> = mods
            .iter()
            .map(|m| table.find(*m).map(|(c, _)| c).ok_or_else(|| format!("no key for modifier {m:?}")))
            .collect::<Result<_, _>>()?;
        for &c in &codes {
            self.key(c, true);
        }
        f(self);
        for &c in codes.iter().rev() {
            self.key(c, false);
        }
        Ok(())
    }

    /// Presses (and/or releases) a combo like `ctrl+shift+t` or `Return`.
    fn key_combo(&mut self, combo: &str, press: bool, release: bool) -> Result<(), String> {
        let parts: Vec<&str> = combo.split('+').filter(|p| !p.is_empty()).collect();
        let Some((key, mods)) = parts.split_last() else { return Err("empty key combo".into()) };
        let mods: Vec<Keysym> =
            mods.iter().map(|m| modifier_keysym(m).ok_or_else(|| format!("unknown modifier {m:?}"))).collect::<Result<_, _>>()?;
        let sym = modifier_keysym(key).or_else(|| key_keysym(key)).ok_or_else(|| format!("unknown key {key:?}"))?;
        let table = self.key_table()?;
        let (code, needs_shift) = table.find(sym).ok_or_else(|| format!("no key produces {key:?} in this layout"))?;
        let mut mods = mods;
        if needs_shift && !mods.contains(&Keysym::Shift_L) {
            mods.push(Keysym::Shift_L);
        }
        let mod_codes: Vec<u32> = mods.iter().filter_map(|m| table.find(*m).map(|(c, _)| c)).collect();
        if press {
            for &c in &mod_codes {
                self.key(c, true);
            }
            self.key(code, true);
        }
        if release {
            self.key(code, false);
            for &c in mod_codes.iter().rev() {
                self.key(c, false);
            }
        }
        Ok(())
    }

    /// Types `text`. Characters missing from the layout are typed through a temporary keymap.
    fn type_text(&mut self, text: &str) -> Result<(), String> {
        let table = self.key_table()?;
        let syms: Vec<Keysym> = text
            .chars()
            .map(|c| match c {
                '\n' => Keysym::Return,
                '\t' => Keysym::Tab,
                c => xkb::utf32_to_keysym(c as u32),
            })
            .collect();
        if syms.iter().all(|s| table.find(*s).is_some()) {
            let shift = table.find(Keysym::Shift_L).map(|(c, _)| c);
            for sym in syms {
                let (code, needs_shift) = table.find(sym).unwrap();
                if needs_shift && let Some(s) = shift {
                    self.key(s, true);
                }
                self.key(code, true);
                self.key(code, false);
                if needs_shift && let Some(s) = shift {
                    self.key(s, false);
                }
            }
            return Ok(());
        }

        // Some characters are not in the layout: map every distinct one to its own key for a moment.
        let keyboard = self.seat.get_keyboard().unwrap();
        let original = self.keymap_string();
        let mut distinct: Vec<Keysym> = Vec::new();
        for s in &syms {
            if !distinct.contains(s) {
                distinct.push(*s);
            }
        }
        for chunk in distinct.chunks(200) {
            keyboard.set_keymap_from_string(self, typing_keymap(chunk)).map_err(|e| format!("{e:?}"))?;
            for s in syms.iter().filter(|s| chunk.contains(s)) {
                let code = 9 + chunk.iter().position(|c| c == s).unwrap() as u32;
                self.key(code, true);
                self.key(code, false);
            }
        }
        keyboard.set_keymap_from_string(self, original).map_err(|e| format!("{e:?}"))?;
        Ok(())
    }

    fn windows_reply(&self) -> Value {
        let s = self.screenshot_scale();
        let focused = self.tree.focused(&Owner::User);
        let windows: Vec<Value> = self
            .tree
            .all_windows()
            .into_iter()
            .map(|con| {
                let c = self.tree.get(con);
                let w = c.window.as_ref().unwrap();
                let r = ri3_tree::Rect::new(
                    c.rect.x + c.window_rect.x,
                    c.rect.y + c.window_rect.y,
                    c.window_rect.width,
                    c.window_rect.height,
                );
                json!({
                    "id": con.0,
                    "app_id": w.class,
                    "title": w.title,
                    "focused": focused == Some(con),
                    "visible": self.tree.is_window_visible(con),
                    "floating": self.tree.is_floating(con),
                    "rect": [(r.x as f64 * s).round(), (r.y as f64 * s).round(), (r.width as f64 * s).round(), (r.height as f64 * s).round()],
                })
            })
            .collect();
        json!({ "success": true, "windows": windows })
    }
}

fn regex_escape(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_string() } else { format!("\\{c}") }).collect()
}

fn which(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|p| p.join(program).is_file()))
}

fn image_reply(shot: &Screenshot) -> Value {
    json!({
        "success": true,
        "width": shot.width,
        "height": shot.height,
        "png": base64::engine::general_purpose::STANDARD.encode(shot.to_png()),
    })
}

/// Box-filter downscale (good enough for UI screenshots).
fn scale_image(shot: &Screenshot, scale: f64) -> Screenshot {
    if scale >= 1.0 {
        return Screenshot { width: shot.width, height: shot.height, rgba: shot.rgba.clone() };
    }
    let (w, h) = ((shot.width as f64 * scale).round().max(1.0) as u32, (shot.height as f64 * scale).round().max(1.0) as u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let (y0, y1) = ((y as f64 / scale) as u32, (((y + 1) as f64 / scale) as u32).min(shot.height).max((y as f64 / scale) as u32 + 1));
        for x in 0..w {
            let (x0, x1) = ((x as f64 / scale) as u32, (((x + 1) as f64 / scale) as u32).min(shot.width).max((x as f64 / scale) as u32 + 1));
            let mut sum = [0u32; 4];
            let mut n = 0;
            for sy in y0..y1.min(shot.height) {
                for sx in x0..x1.min(shot.width) {
                    let i = ((sy * shot.width + sx) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += shot.rgba[i + c] as u32;
                    }
                    n += 1;
                }
            }
            for s in sum {
                rgba.push((s / n.max(1)) as u8);
            }
        }
    }
    Screenshot { width: w, height: h, rgba }
}

fn crop(shot: &Screenshot, x0: f64, y0: f64, x1: f64, y1: f64) -> Screenshot {
    let clamp = |v: f64, max: u32| (v.round().max(0.0) as u32).min(max);
    let (x0, x1) = (clamp(x0.min(x1), shot.width), clamp(x0.max(x1), shot.width));
    let (y0, y1) = (clamp(y0.min(y1), shot.height), clamp(y0.max(y1), shot.height));
    let (w, h) = ((x1 - x0).max(1), (y1 - y0).max(1));
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in y0..y0 + h {
        let start = ((y.min(shot.height - 1) * shot.width + x0) * 4) as usize;
        rgba.extend_from_slice(&shot.rgba[start..start + (w * 4) as usize]);
    }
    Screenshot { width: w, height: h, rgba }
}
