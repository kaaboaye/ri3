//! Computer Use for AI agents.
//!
//! In the user's ri3 this manages agent sessions ([`sessions`]): each session is a separate ri3 (`--agent NAME`)
//! shown as a window, and a process that looks after it ([`supervisor`]). Inside a session ri3, it performs the
//! Computer Use actions on the session's own seat. Action names and parameters follow Anthropic's computer-use toolset;
//! coordinates are pixels of the session's screenshots.

pub mod control;
mod launch;
mod services;
pub mod sessions;
mod settings;
mod shared;
pub mod supervisor;
mod typing;
mod wait;

use std::path::PathBuf;
use std::time::Instant;

use base64::Engine;
use serde_json::{Value, json};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{Keysym, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::rustix::process::{Pid, Signal, getppid, kill_process};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point};

use crate::backend::{Backend, Screenshot};
use ri3_config::command::KillMode;
use ri3_ipc::runtime_dir;
use ri3_tree::Owner;

use crate::state::Ri3;

/// The size of a session's desktop, whatever the size of its window. Web pages are made for at least this width, and
/// screenshots show it pixel by pixel in a size that models read well.
pub const DESKTOP: (i32, i32) = (1280, 800);
/// Screenshots of other desktops are scaled down to fit this size.
const SCREENSHOT_MAX: (i32, i32) = DESKTOP;

/// The app id of sessions' windows.
pub const APP_ID: &str = "ri3-agent";

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// What a ri3 that is an agent session knows about that.
pub struct AgentState {
    /// The session's first process, which ends it (see [`supervisor`]).
    pub supervisor: Option<i32>,
    pub control: control::UserControl,
    pub launches: launch::Launches,
    typing: typing::Typing,
    /// When the picture changed last, as far as ri3 knows: something was drawn or moved.
    changed: Instant,
    /// Incremented every time a rendered frame actually changed the picture.
    frame_seq: u64,
    /// When the last mutating agent action ran, and `frame_seq` at that moment.
    last_action: Option<(Instant, u64)>,
    /// Asynchronous agent waits (settle, window/change conditions).
    waits: wait::Waits,
}

impl AgentState {
    pub fn new(supervisor: Option<i32>) -> AgentState {
        AgentState { supervisor, ..AgentState::default() }
    }

    pub fn record_action(&mut self) {
        self.last_action = Some((Instant::now(), self.frame_seq));
    }
}

impl Default for AgentState {
    fn default() -> AgentState {
        AgentState {
            supervisor: None,
            control: Default::default(),
            launches: Default::default(),
            typing: Default::default(),
            changed: Instant::now(),
            frame_seq: 0,
            last_action: None,
            waits: Default::default(),
        }
    }
}

/// Why an action did nothing: a code for programs and a message for people. The codes are in docs/for-agents.md.
#[derive(Debug)]
pub struct Failure {
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Failure {
        Failure { code, message: message.into() }
    }

    fn reply(self) -> Value {
        json!({ "success": false, "error": self.message, "code": self.code })
    }
}

/// Most messages say what is wrong with the request.
impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure::new("invalid_params", message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Failure {
        Failure::new("invalid_params", message)
    }
}

/// The title of a session's window. The name comes first, so it is seen in a narrow tab.
pub fn window_title(name: &str, user_in_control: bool) -> String {
    format!("{name} ({})", if user_in_control { "you are in control" } else { "agent" })
}

/// The session a window with this title belongs to. Versions before wrote `ri3 agent: NAME`.
fn session_of_title(title: &str) -> Option<&str> {
    title.strip_prefix("ri3 agent: ").or_else(|| title.strip_suffix(')')?.split_once(" (").map(|(name, _)| name))
}

fn error(code: &'static str, message: impl Into<String>) -> Value {
    Failure::new(code, message).reply()
}

/// The socket of the agent session called `name`.
pub fn session_socket(name: &str) -> PathBuf {
    runtime_dir().join(format!("agent-{name}.sock"))
}

/// The runtime directory (`$XDG_RUNTIME_DIR`) inside the session called `name`.
fn session_dir(name: &str) -> PathBuf {
    runtime_dir().join(format!("session-{name}"))
}

/// The session's Wayland socket. No display of the user's has that name, so a terminal or launcher that finds its running
/// instance by it does not mistake the user's for one of the session.
pub fn display_name(supervisor: i32) -> String {
    format!("wayland-{supervisor}")
}

/// What ri3 keeps between logins: `$XDG_STATE_HOME/ri3`.
pub fn state_dir() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = || std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state"));
    state.or_else(home).unwrap_or_else(std::env::temp_dir).join("ri3")
}

/// Where a session keeps what should outlive it, like browser profiles:
/// `$XDG_STATE_HOME/ri3/sessions/NAME`.
pub fn session_state_dir(name: &str) -> PathBuf {
    state_dir().join("sessions").join(name)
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

impl Ri3 {
    /// Handles an `Ri3Agent` IPC request. Returns `None` if the reply is deferred asynchronously.
    pub fn handle_agent_request(&mut self, client_id: u64, message_type: u32, payload: &[u8]) -> Option<Value> {
        let request: Value = match serde_json::from_slice(payload) {
            Ok(v) => v,
            Err(err) => return Some(error("invalid_params", format!("invalid JSON: {err}"))),
        };
        let action = request["action"].as_str().unwrap_or("");
        match action {
            // A session's ri3 has no sessions of its own. One that only plays the agent in tests has.
            "session_start" | "session_stop" | "session_list" if matches!(self.backend, Backend::Nested(_)) => {
                Some(error("not_here", "this is an agent session; manage sessions through the user's ri3"))
            }
            "session_start" | "session_stop" | "session_list" => Some(self.handle_session_request(action, &request)),
            _ if self.agent_name.is_none() && action != "screenshot" => {
                Some(error("not_here", "not an agent session: start one with `ri3-agent session start NAME`"))
            }
            _ => self.computer_use(client_id, message_type, action, &request),
        }
    }

    // ----- inside an agent session -----

    fn desktop_size(&self) -> (i32, i32) {
        let geometry = self.space.outputs().next().and_then(|output| self.space.output_geometry(output));
        geometry.map_or(DESKTOP, |g| (g.size.w, g.size.h))
    }

    /// Screenshot pixels per logical pixel of the desktop.
    fn screenshot_scale(&self) -> f64 {
        let (w, h) = self.desktop_size();
        (f64::from(SCREENSHOT_MAX.0) / f64::from(w)).min(f64::from(SCREENSHOT_MAX.1) / f64::from(h)).min(1.0)
    }

    /// Screenshot pixels per pixel of the desktop as it is drawn, which is sharper in a large window.
    fn scale_to_screenshot(&self, shot: &Screenshot) -> f64 {
        self.screenshot_scale() * f64::from(self.desktop_size().0) / f64::from(shot.width)
    }

    fn to_output(&self, (x, y): (f64, f64)) -> Point<f64, Logical> {
        let s = self.screenshot_scale();
        (x / s, y / s).into()
    }

    /// The size of screenshots.
    fn screenshot_size(&self) -> (f64, f64) {
        let (w, h) = self.desktop_size();
        let s = self.screenshot_scale();
        ((f64::from(w) * s).round(), (f64::from(h) * s).round())
    }

    /// The place `key` of a request names, if it names one. A place beside the screen is a mistake, not the edge.
    fn place(&self, r: &Value, key: &str) -> Result<Option<Point<f64, Logical>>, Failure> {
        let Some((x, y)) = point(&r[key]) else { return Ok(None) };
        let (w, h) = self.input_area();
        if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
            let message = format!("{key} [{x}, {y}] is outside the screen, which is {w}x{h} pixels in screenshots");
            return Err(Failure::new("out_of_screen", message));
        }
        Ok(Some(self.to_output((x, y))))
    }

    /// Where input can go, in screenshot pixels: a session's one screen, all monitors of a ri3 that only plays the agent.
    fn input_area(&self) -> (f64, f64) {
        let geometries = self.space.outputs().filter_map(|output| self.space.output_geometry(output));
        let Some(area) = geometries.reduce(|a, b| a.merge(b)) else { return self.screenshot_size() };
        let s = self.screenshot_scale();
        ((f64::from(area.loc.x + area.size.w) * s).round(), (f64::from(area.loc.y + area.size.h) * s).round())
    }

    /// What `status` tells: who is in control, whether the picture is still, which window has the focus.
    fn status(&self) -> Value {
        let control = &self.agent.control;
        let in_control = control.is_active();
        let (w, h) = self.screenshot_size();
        let focused = self.tree.focused(&Owner::User).and_then(|con| {
            let window = self.tree.get(con).window.as_ref()?;
            Some(json!({ "id": con.0, "app_id": window.class, "title": window.title }))
        });
        let mut reply = json!({
            "success": true,
            "user_in_control": in_control,
            "screen": [w as u32, h as u32],
            "still_ms": self.agent.changed.elapsed().as_millis() as u64,
            "focused": focused,
            "windows": self.tree.all_windows().len(),
            "typing": self.agent.typing.pending(),
        });
        if in_control {
            let idle = control.idle(Instant::now());
            reply["user_idle_s"] = json!(idle.as_secs());
            reply["control_back_in_s"] = json!(control::idle_limit().saturating_sub(idle).as_secs());
        }
        reply
    }

    /// Runs after every turn of the event loop in a session.
    pub fn agent_after_dispatch(&mut self) {
        if self.needs_redraw || !self.damaged_outputs.is_empty() {
            self.agent.changed = Instant::now();
        }
        self.type_queued(false);
        if !self.agent.waits.is_empty() {
            self.poll_agent_waits();
        }
    }

    /// Called right after `render()` finishes on a session output.
    pub fn agent_frame_rendered(&mut self, changed: bool) {
        if changed {
            self.agent.frame_seq += 1;
            self.agent.changed = Instant::now();
        }
        if !self.agent.waits.is_empty() {
            self.poll_agent_waits();
        }
    }

    fn capture(&mut self) -> Result<Screenshot, Failure> {
        let output = self.space.outputs().next().cloned().ok_or(Failure::new("failed", "no output"))?;
        let (mut scene, backend) = self.scene();
        backend.screenshot(&mut scene, &output).map_err(|err| Failure::new("failed", err))
    }

    pub(super) fn agent_screenshot(&mut self) -> Result<Value, Failure> {
        let t = timings_enabled().then(Instant::now);
        self.capture().map(|shot| {
            let scaled = scale_image(&shot, self.scale_to_screenshot(&shot));
            let capture_us = t.map(|s| s.elapsed().as_micros() as u64);
            image_reply(&scaled, capture_us)
        })
    }

    pub(super) fn agent_zoom(&mut self, [x0, y0, x1, y1]: [f64; 4]) -> Result<Value, Failure> {
        let t = timings_enabled().then(Instant::now);
        self.capture().map(|shot| {
            let s = self.scale_to_screenshot(&shot);
            let cropped = crop(&shot, x0 / s, y0 / s, x1 / s, y1 / s);
            let capture_us = t.map(|s| s.elapsed().as_micros() as u64);
            image_reply(&cropped, capture_us)
        })
    }

    fn parse_region(&self, v: &Value, name: &str) -> Result<[f64; 4], Failure> {
        let region = v.as_array().and_then(|a| {
            let vals: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
            (vals.len() == 4).then(|| [vals[0], vals[1], vals[2], vals[3]])
        });
        match region {
            None => Err(format!("{name} needs region: [x0, y0, x1, y1]").into()),
            Some([x0, y0, x1, y1])
                if x0.min(x1) < 0.0
                    || y0.min(y1) < 0.0
                    || x0.max(x1) > self.screenshot_size().0
                    || y0.max(y1) > self.screenshot_size().1 =>
            {
                let (w, h) = self.screenshot_size();
                Err(Failure::new("out_of_screen", format!("the region is not on the screen, which is {w}x{h} pixels")))
            }
            Some(r) => Ok(r),
        }
    }

    fn computer_use(&mut self, client_id: u64, message_type: u32, action: &str, r: &Value) -> Option<Value> {
        // Letting go of a key is allowed as well, or it would stay down for the user.
        let mutating = !matches!(
            action,
            "screenshot"
                | "zoom"
                | "cursor_position"
                | "windows"
                | "status"
                | "wait"
                | "key_up"
                | "launch_status"
                | "close_windows"
        );
        // What was typed before comes first, also for a client that does not wait until it is.
        self.type_queued(mutating && action != "type");
        if mutating && self.agent.control.is_active() {
            let idle = self.agent.control.idle(Instant::now()).as_secs();
            return Some(error("user_in_control", format!(
                "user_in_control: the user clicked or typed in this session, last {idle} s ago, and is working in it. Wait \
                 and try again: you get control back when they leave its window, or after {} s without input. Take a new \
                 screenshot then.",
                control::idle_limit().as_secs()
            )));
        }
        if action == "screenshot" && r["settle"] == true {
            return self.start_settled_shot(client_id, message_type, wait::ShotKind::Screenshot);
        }
        if action == "zoom" && r["settle"] == true {
            return match self.parse_region(&r["region"], "zoom") {
                Ok(region) => self.start_settled_shot(client_id, message_type, wait::ShotKind::Zoom(region)),
                Err(failure) => Some(failure.reply()),
            };
        }
        let result: Result<Value, Failure> = match action {
            "screenshot" => self.agent_screenshot(),
            "zoom" => self.parse_region(&r["region"], "zoom").and_then(|region| self.agent_zoom(region)),
            "mouse_move" => match self.place(r, "coordinate") {
                Ok(Some(p)) => {
                    self.pointer_to(p);
                    Ok(json!({ "success": true }))
                }
                Ok(None) => Err("missing coordinate: [x, y]".into()),
                Err(failure) => Err(failure),
            },
            "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
                match self.place(r, "coordinate") {
                    Ok(p) => p.into_iter().for_each(|p| self.pointer_to(p)),
                    Err(failure) => return Some(failure.reply()),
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
                .map_err(Failure::from)
            }
            "left_mouse_down" | "left_mouse_up" => {
                match self.place(r, "coordinate") {
                    Ok(p) => p.into_iter().for_each(|p| self.pointer_to(p)),
                    Err(failure) => return Some(failure.reply()),
                }
                // Modifiers are held around the press or release only, e.g. for a `floating_modifier` drag.
                let mods: Vec<Keysym> =
                    r["text"].as_str().unwrap_or("").split('+').filter(|s| !s.is_empty()).filter_map(modifier_keysym).collect();
                let down = action == "left_mouse_down";
                self.with_modifiers(&mods, |state| state.button(BTN_LEFT, down)).map(|_| json!({ "success": true })).map_err(Failure::from)
            }
            "left_click_drag" => match (self.place(r, "start_coordinate"), self.place(r, "coordinate")) {
                (Err(failure), _) | (_, Err(failure)) => Err(failure),
                (Ok(Some(a)), Ok(Some(b))) => {
                    self.pointer_to(a);
                    self.button(BTN_LEFT, true);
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
                match self.place(r, "coordinate") {
                    Ok(p) => p.into_iter().for_each(|p| self.pointer_to(p)),
                    Err(failure) => return Some(failure.reply()),
                }
                let amount = r["scroll_amount"].as_f64().unwrap_or(3.0);
                let (h, v) = match r["scroll_direction"].as_str().unwrap_or("down") {
                    "up" => (0.0, -amount),
                    "down" => (0.0, amount),
                    "left" => (-amount, 0.0),
                    "right" => (amount, 0.0),
                    other => return Some(error("invalid_params", format!("unknown scroll_direction {other:?}"))),
                };
                self.scroll(h, v);
                Ok(json!({ "success": true }))
            }
            "type" => match (r["text"].as_str(), r["window"].as_u64()) {
                // Text meant for another window, such as a password, is not typed.
                (Some(_), Some(window)) if self.tree.focused(&Owner::User).map(|con| con.0) != Some(window) => {
                    Err(Failure::new("focus_changed", "another window has the focus now; nothing was typed"))
                }
                (Some(text), _) => self.type_text(text).map(|_| json!({ "success": true })).map_err(Failure::from),
                (None, _) => Err("type needs text".into()),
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
                    result.map(|_| json!({ "success": true })).map_err(Failure::from)
                }
                None => Err(format!("{action} needs text, e.g. \"ctrl+l\"").into()),
            },
            "launch" => match r["command"].as_str() {
                Some(command) => self.launch(command),
                None => Err("launch needs command".into()),
            },
            "launch_status" => Ok(self.launch_status(r["launch"].as_u64())),
            "i3_command" => match r["command"].as_str() {
                Some(command) => Ok(self.i3_command(command)),
                None => Err("i3_command needs command".into()),
            },
            "windows" => {
                let windows = self.windows_list();
                Ok(json!({ "success": true, "user_in_control": self.agent.control.is_active(), "windows": windows }))
            }
            "status" => Ok(self.status()),
            "close_windows" => Ok(self.close_windows()),
            "wait" => Ok(json!({ "success": true })),
            other => Err(Failure::new("unknown_action", format!("unknown action {other:?}"))),
        };
        self.apply_layout();
        let reply = result.unwrap_or_else(Failure::reply);
        if (mutating || action == "key_up") && reply["success"] == true {
            self.agent.record_action();
        }
        Some(reply)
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

    /// Runs i3 commands in this session's ri3, like `i3-msg` inside it.
    fn i3_command(&mut self, command: &str) -> Value {
        let results = self.run_user_command(command);
        let failed = results.iter().find(|result| !result.success);
        let mut reply = json!({ "success": failed.is_none(), "results": results });
        if let Some(failed) = failed {
            reply["error"] = json!(failed.error);
        }
        reply
    }

    /// Ends this session: the process it was started by closes the windows and ends the apps, and this ri3 last.
    pub fn end_session(&mut self) {
        match self.agent.supervisor.and_then(Pid::from_raw).filter(|pid| getppid() == Some(*pid)) {
            Some(supervisor) => drop(kill_process(supervisor, Signal::TERM)),
            None => self.loop_signal.stop(),
        }
    }

    /// Asks all windows to close, as the session ends, and takes the session's own off the user's screen. The reply has
    /// the processes they belong to.
    fn close_windows(&mut self) -> Value {
        if let Backend::Nested(nested) = &mut self.backend {
            nested.hide();
        }
        let mut pids = Vec::new();
        let windows: Vec<_> = self.windows.all().cloned().collect();
        for window in windows {
            if let Some(x11) = window.x11_surface() {
                pids.extend(x11.pid());
            } else if let Some(client) = window.toplevel().and_then(|t| t.wl_surface().client()) {
                pids.extend(client.get_credentials(&self.display_handle).map(|c| c.pid as u32));
            }
            if let Some(id) = crate::windows::Windows::id_of(&window) {
                self.kill_window(id, KillMode::Window);
            }
        }
        json!({ "success": true, "pids": pids })
    }

    fn windows_list(&self) -> Vec<Value> {
        let s = self.screenshot_scale();
        let focused = self.tree.focused(&Owner::User);
        self.tree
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
            .collect()
    }
}

fn timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RI3_AGENT_TIMINGS").is_some_and(|v| !v.is_empty()))
}

fn image_reply(shot: &Screenshot, capture_us: Option<u64>) -> Value {
    let t_enc = capture_us.map(|_| Instant::now());
    let png = shot.to_png();
    let encode_us = t_enc.map(|s| s.elapsed().as_micros() as u64);
    let t_b64 = capture_us.map(|_| Instant::now());
    let encoded = base64::engine::general_purpose::STANDARD.encode(png);
    let base64_us = t_b64.map(|s| s.elapsed().as_micros() as u64);
    let mut reply = json!({
        "success": true,
        "width": shot.width,
        "height": shot.height,
        "png": encoded,
    });
    if let (Some(capture_us), Some(encode_us), Some(base64_us)) = (capture_us, encode_us, base64_us) {
        reply["_timings"] = json!({
            "capture_us": capture_us,
            "encode_us": encode_us,
            "base64_us": base64_us,
        });
    }
    reply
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_titles_lead_back_to_the_session() {
        for user in [false, true] {
            assert_eq!(session_of_title(&window_title("upload.1", user)), Some("upload.1"));
        }
        assert_eq!(session_of_title("ri3 agent: old"), Some("old"));
        assert_eq!(session_of_title("something else"), None);
    }
}
