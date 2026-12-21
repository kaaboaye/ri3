//! Computer Use for AI agents.
//!
//! In the user's ri3 this manages agent sessions ([`sessions`]): each session is a separate ri3 (`--agent NAME`)
//! shown as a window, and a process that looks after it ([`supervisor`]). Inside a session ri3, it performs the
//! Computer Use actions on the session's own seat. Action names and parameters follow Anthropic's computer-use toolset;
//! coordinates are pixels of the session's screenshots.

mod ack;
pub mod control;
mod launch;
pub mod services;
pub mod sessions;
mod settings;
mod shared;
pub mod supervisor;
mod typing;
mod wait;
pub use typing::KeyTable;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use smithay::backend::input::{ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{KeymapFileId, Keysym, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::rustix::process::{Pid, Signal, getppid, kill_process};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Physical, Point, Rectangle};

use crate::backend::{Backend, RgbImage, Screenshot};
use ri3_config::command::KillMode;
use ri3_ipc::runtime_dir;
use ri3_tree::{ConId, Owner, WindowId};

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

/// What the tree, and so everything that tells of windows, has as the title of one whose title is hidden.
pub const HIDDEN_TITLE: &str = "(hidden: a secret was typed into this app)";

/// A window a secret was typed into (`type` with `secret`). While there is one, every picture of the session covers the
/// windows of its process (see [`Ri3::covered_windows`]), and their titles are hidden: the page may show what was typed,
/// also later and in another window of its app (a tab dragged out, a page back from the cache). A page's guard lasts
/// while its app runs; one outside a browser goes with its window. The agent can lift it on purpose, and `ri3-agent`
/// lifts it once it has seen the page replaced (`secret_guard_lift`), into a retired guard, which ends when it sees the
/// page gone for good.
#[derive(Clone, Debug)]
pub struct SecretGuard {
    pub serial: u64,
    pub window: u64,
    /// The process of the window, when the guard was made.
    pub pid: Option<u32>,
    /// When that process started (see [`process_started`]): a later process can get the same id.
    pub started: Option<u64>,
    /// What `ri3-agent` needs to tell later whether the page is gone (AT-SPI ids), as it gave it. Kept for it, as every
    /// call of its CLI is a process of its own.
    pub page: Value,
}

impl SecretGuard {
    pub fn new(serial: u64, window: u64, pid: Option<u32>, page: Value) -> SecretGuard {
        SecretGuard { serial, window, pid, started: pid.and_then(process_started), page }
    }

    /// Whether the process of the window still runs: one with its id that started when it did.
    fn process_runs(&self) -> bool {
        let Some(pid) = self.pid else { return false };
        match self.started {
            Some(started) => process_started(pid) == Some(started),
            // Not known: it had ended, or `/proc` could not be read then.
            None => std::path::Path::new(&format!("/proc/{pid}")).exists(),
        }
    }
}

/// When a process started, in clock ticks after boot: with its id, this tells it apart from a later process that got the
/// same id.
fn process_started(pid: u32) -> Option<u64> {
    start_time(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The start time in the line of `/proc/PID/stat` (its 22nd field). The program name before it, in parentheses, may have
/// any characters, also spaces and parentheses.
fn start_time(stat: &str) -> Option<u64> {
    let (_, after_name) = stat.rsplit_once(')')?;
    // The fields after the name start with the third.
    after_name.split_whitespace().nth(22 - 3)?.parse().ok()
}

/// Tracks input backlog and observed frame/text-input cadence so settling and `wait_for_idle`
/// adapt when a renderer is still drawing or had a backlog, without slowing down immediate actions.
#[derive(Default)]
pub(super) struct BurstTracker {
    /// Whether any recipient exceeded the ack backlog limit (`ack::LIMIT`) during this burst.
    pub had_backlog: bool,
    /// Total frame or text-input updates observed during this burst.
    pub updates_in_burst: u32,
    /// Number of frame or text-input updates observed after the last input event.
    pub updates_after_input: u32,
    /// Timestamp of the last input event in this burst.
    last_input: Option<Instant>,
    /// Timestamp of the previous frame or text-input update in this burst.
    last_update: Option<Instant>,
    /// Longest gap observed between consecutive updates in this burst (`updates_in_burst >= 2`) with no input between
    /// them: the pace at which the app draws what it got, not the agent's pace between its steps.
    pub inter_update_gap: Duration,
    /// Until when a multi-process browser's renderer may still be working through the keys it got (see
    /// `wait::RENDERER_PER_KEY`). Not a matter of this burst only: it stays across pauses until it passed, a settled
    /// picture or `wait_for_idle` saw it pass, or `ri3-agent` confirmed that the renderer took them.
    renderer_until: Option<Instant>,
    /// When `ri3-agent` confirmed that: what a picture waits for after input counts from then.
    pub renderer_confirmed_at: Option<Instant>,
    /// Whether a picture or `wait_for_idle` already waited as long as it may for the renderer to take these keys
    /// (`wait::RENDERER_WAIT`) and it was not sure then: the next one does not wait for that again, it says
    /// `renderer_unconfirmed` at once (round 6: `wait_for_idle` after 5000 keys waited 2 s, the picture after it 2 s
    /// more). More keys are waited for anew.
    pub renderer_waited_out: bool,
}

impl BurstTracker {
    /// Quiet period without input after which a new input starts a fresh burst (so separate user actions never
    /// inherit each other's inter-action gap or update count).
    const RESET_IDLE: Duration = Duration::from_millis(200);
    /// Upper bound on an inter-update gap counted as active multi-frame draining (below typical 500 ms caret blink).
    const MAX_DRAIN_GAP: Duration = Duration::from_millis(450);

    pub fn record_input(&mut self, now: Instant) {
        let stale_input = self.last_input.is_some_and(|t| now.saturating_duration_since(t) >= Self::RESET_IDLE);
        if stale_input {
            self.reset();
        }
        self.last_input = Some(now);
        self.updates_after_input = 0;
        // The time from the last update to the next spans the agent's pause before this input, no gap of the app's
        // drawing (60 ms between two steps gave the wait for a frame before ri3-agent reads a field a quiet of 120 ms).
        self.last_update = None;
    }

    pub fn record_backlog(&mut self) {
        self.had_backlog = true;
    }

    pub fn record_update(&mut self, now: Instant) {
        if self.last_input.is_none() {
            self.last_update = Some(now);
            return;
        }
        if self.updates_in_burst > 0
            && let Some(prev) = self.last_update
        {
            let gap = now.saturating_duration_since(prev);
            if gap < Self::MAX_DRAIN_GAP {
                self.inter_update_gap = self.inter_update_gap.max(gap);
            }
        }
        self.last_update = Some(now);
        self.updates_in_burst = self.updates_in_burst.saturating_add(1);
        self.updates_after_input = self.updates_after_input.saturating_add(1);
    }

    /// A key pressed into a multi-process browser: its renderer takes it after those before it.
    pub fn record_browser_key(&mut self, now: Instant) {
        let from = self.renderer_until.map_or(now, |until| until.max(now));
        self.renderer_until = Some(from + wait::RENDERER_PER_KEY);
        self.renderer_waited_out = false;
    }

    /// How long a picture or `wait_for_idle` that began at `started` waits at most for the renderer: not again where
    /// one waited for these keys as long as it may (see [`BurstTracker::renderer_waited_out`]).
    pub fn renderer_wait_until(&self, started: Instant) -> Instant {
        if self.renderer_waited_out { started } else { started + wait::RENDERER_WAIT }
    }

    /// Until when a browser's renderer may still be busy with keys, if that has not passed by `now`.
    pub fn renderer_until(&self, now: Instant) -> Option<Instant> {
        self.renderer_until.filter(|until| now < *until)
    }

    /// Starts anew, also with the renderer: it took everything before (`confirmed_at`), or surely did by now.
    pub fn renderer_done(&mut self, confirmed_at: Option<Instant>) {
        self.reset();
        self.renderer_until = None;
        self.renderer_confirmed_at = confirmed_at;
        self.renderer_waited_out = false;
    }

    /// Starts a new burst. What a browser's renderer may still have to work through stays.
    pub fn reset(&mut self) {
        self.renderer_confirmed_at = None;
        self.had_backlog = false;
        self.updates_in_burst = 0;
        self.updates_after_input = 0;
        self.last_input = None;
        self.last_update = None;
        self.inter_update_gap = Duration::ZERO;
    }
}

/// What a ri3 that is an agent session knows about that.
pub struct AgentState {
    /// The session's first process, which ends it (see [`supervisor`]).
    pub supervisor: Option<i32>,
    pub control: control::UserControl,
    pub launches: launch::Launches,
    typing: typing::Typing,
    /// When the picture changed last, as far as ri3 knows: something was drawn or moved.
    changed: Instant,
    /// Counts the times it changed so (see [`Ri3::note_drawn`]): a look at pages kept with its count holds while it is
    /// the same (see [`KeptLook`]).
    drawn: u64,
    /// What `ri3-agent`'s last look at the pages of guards saw (`secret_looked`).
    kept_look: Option<KeptLook>,
    /// Incremented every time a rendered frame actually changed the picture.
    frame_seq: u64,
    /// When the last mutating agent action ran.
    last_action: Option<Instant>,
    /// Input burst volume and update cadence for adaptive settling.
    burst: BurstTracker,
    /// Asynchronous agent waits (settle, window/change conditions).
    waits: wait::Waits,
    /// Cached keymap lookup table, invalidated whenever the seat's keymap changes.
    key_table: Option<(KeymapFileId, Rc<typing::KeyTable>)>,
    /// What the apps confirmed of the agent's input (see [`ack`]).
    acks: ack::Acks,
    /// Windows secrets were typed into, see [`SecretGuard`].
    secret_guards: Vec<SecretGuard>,
    secret_serial: u64,
    /// Guards lifted because their pages were gone, for `ri3-agent` to see whether a page came back (a browser keeps a
    /// page it left for a while, and going back shows it again with what was typed).
    retired_guards: Vec<SecretGuard>,
    /// Until when a look in the background has the guards (see `secret_verify_claim`).
    verifying_until: Option<Instant>,
    /// The own titles of windows whose title is hidden (see [`Ri3::title_for_tree`]).
    hidden_titles: HashMap<WindowId, Option<String>>,
    /// The names of the windows that closed last, for a `window_gone` that names a window after it went (see
    /// [`Ri3::gone_failure`]).
    closed: VecDeque<(ConId, String)>,
}

/// What a look of `ri3-agent` at the pages of guards saw, as the `release` of a picture (see [`Ri3::protected`]), kept for
/// the pictures after it: while nothing is drawn, the guards and the keyboard focus stay as they were, a picture shows
/// what that look let one show, so it needs no look of its own (an AT-SPI look took 11–15 ms of a picture that takes 1).
struct KeptLook {
    release: Value,
    drawn: u64,
    /// The serials of the guards, kept and retired, as they were.
    guards: (Vec<u64>, Vec<u64>),
}

/// How many names of closed windows [`AgentState::closed`] keeps.
const CLOSED_NAMES: usize = 16;

impl AgentState {
    pub fn new(supervisor: Option<i32>) -> AgentState {
        AgentState { supervisor, ..AgentState::default() }
    }

    pub fn record_action(&mut self) {
        self.last_action = Some(Instant::now());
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
            drawn: 0,
            kept_look: None,
            frame_seq: 0,
            last_action: None,
            burst: Default::default(),
            waits: Default::default(),
            key_table: None,
            acks: Default::default(),
            secret_guards: Vec::new(),
            secret_serial: 0,
            retired_guards: Vec::new(),
            verifying_until: None,
            hidden_titles: HashMap::new(),
            closed: VecDeque::new(),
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
    fn scale_to_screenshot_width(&self, drawn_width: u32) -> f64 {
        self.screenshot_scale() * f64::from(self.desktop_size().0) / f64::from(drawn_width)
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

    /// The windows secrets were typed into that are still there.
    fn secret_guards(&mut self) -> &[SecretGuard] {
        let windows = self.tree.all_windows();
        let has_window = |guard: &SecretGuard| windows.iter().any(|con| con.0 == guard.window);
        // A page can go on in another window of its app, or come back in one; something outside a browser cannot.
        self.agent.secret_guards.retain(|guard| has_window(guard) || (!guard.page.is_null() && guard.process_runs()));
        self.agent.retired_guards.retain(|guard| has_window(guard) || guard.process_runs());
        &self.agent.secret_guards
    }

    /// The processes and windows pictures cover and titles are hidden of: those of guards, kept and retired, but for
    /// guards a `release` names (`serials`: `ri3-agent` saw their pages gone; `retired`: lifted pages it just saw still
    /// away), while the keyboard focus is as it was when it looked.
    fn protected(&mut self, release: &Value) -> (Vec<u32>, Vec<u64>) {
        self.secret_guards();
        let focus_same = !release.is_null() && release["focus_serial"].as_u64() == Some(self.sync_focus_serial());
        let named = |key: &str| -> Vec<u64> {
            match focus_same {
                true => release[key].as_array().into_iter().flatten().filter_map(Value::as_u64).collect(),
                false => Vec::new(),
            }
        };
        let (released, looked_at) = (named("serials"), named("retired"));
        let kept = self.agent.secret_guards.iter().filter(|g| !released.contains(&g.serial));
        let retired = self.agent.retired_guards.iter().filter(|g| !looked_at.contains(&g.serial));
        let (mut pids, mut windows) = (Vec::new(), Vec::new());
        for guard in kept.chain(retired) {
            match guard.pid {
                Some(pid) => pids.push(pid),
                None => windows.push(guard.window),
            }
        }
        (pids, windows)
    }

    fn is_protected(&self, con: ConId, (pids, windows): &(Vec<u32>, Vec<u64>)) -> bool {
        windows.contains(&con.0) || self.window_pid(con).is_some_and(|pid| pids.contains(&pid))
    }

    /// A window that opens while its process has one a secret was typed into: the page may have opened it to show the
    /// secret, so it is one too, until it closes or the agent unlocks pictures.
    pub fn guard_new_window(&mut self, con: ConId) {
        if self.agent.secret_guards.is_empty() {
            return;
        }
        // Not for a process that only got the id of one that ended.
        self.secret_guards();
        if self.window_pid(con).is_some_and(|pid| self.guarded_pids().contains(&pid)) {
            self.agent.secret_serial += 1;
            let serial = self.agent.secret_serial;
            let guard = SecretGuard::new(serial, con.0, self.window_pid(con), Value::Null);
            self.agent.secret_guards.push(guard);
        }
    }

    /// The windows a picture covers, of those it shows, with where they are in the logical coordinates of the output that
    /// starts at `origin` (their tile, and what they show outside it: popups, menus of X11 apps):
    /// - every window of a process with a guard, and every window with one (a process id may be missing), but for guards
    ///   a request's `release` names (`serials`): `ri3-agent` saw their pages gone;
    /// - every window with a lifted guard (one ri3 keeps as retired), as a browser can bring the page back from its
    ///   cache, but for those `release` names (`retired`): `ri3-agent` just saw the page still away.
    ///
    /// A `release` counts only while the keyboard focus is as it was when `ri3-agent` looked; pictures others take
    /// (screencopy) have none. Windows count as shown when the layout on screen or the newest one shows them.
    pub fn covered_windows(&mut self, release: &Value, origin: Point<i32, Logical>) -> Vec<(u64, Rectangle<i32, Logical>)> {
        if self.agent_name.is_none() {
            return Vec::new();
        }
        let protected = self.protected(release);
        if protected.0.is_empty() && protected.1.is_empty() {
            return Vec::new();
        }
        let current = self.layouts.current();
        let mut covered = Vec::new();
        for con in self.tree.all_windows() {
            if !self.is_protected(con, &protected) {
                continue;
            }
            let id = self.tree.get(con).window.as_ref().and_then(|w| w.id);
            let placed = id.and_then(|id| current.placement(id)).filter(|p| p.visible).map(|p| p.rect);
            let in_tree = self.tree.is_window_visible(con).then(|| self.tree.get(con).rect);
            let mut areas = placed.into_iter().chain(in_tree).map(|r| Rectangle::new((r.x, r.y).into(), (r.width, r.height).into()));
            let Some(mut area) = areas.next() else { continue };
            area = areas.fold(area, |a, b| a.merge(b));
            if let Some(window) = id.and_then(|id| self.windows.get(id))
                && let Some(at) = self.space.element_location(window)
            {
                let mut shown = window.bbox_with_popups();
                shown.loc += at;
                area = area.merge(shown);
            }
            area.loc -= origin;
            covered.push((con.0, area));
        }
        for window in &self.windows.unmanaged {
            let Some(surface) = window.x11_surface() else { continue };
            if surface.pid().is_some_and(|pid| protected.0.contains(&pid)) {
                let mut area = Rectangle::new(surface.last_configure().loc, surface.bbox().size);
                area.loc -= origin;
                covered.push((0, area));
            }
        }
        covered
    }

    /// Whether a picture of the window alone is withheld: it has a guard, kept or retired, or its process has one.
    pub fn window_withheld(&mut self, con: ConId) -> bool {
        if self.agent_name.is_none() {
            return false;
        }
        let protected = self.protected(&Value::Null);
        self.is_protected(con, &protected)
    }

    /// The processes of windows secrets were typed into whose pages may still show them.
    fn guarded_pids(&self) -> Vec<u32> {
        self.agent.secret_guards.iter().filter_map(|guard| guard.pid).collect()
    }

    /// The title a window has in the tree. While its process has a window a secret was typed into, a placeholder: a page
    /// can put what was typed into its title, and the tree is where IPC (`get_tree`, events), foreign-toplevel lists,
    /// titlebars and the screen-cast picker take titles from. The own title is kept for `ri3-agent` (`own_titles`).
    pub fn title_for_tree(&mut self, id: WindowId, title: Option<String>) -> Option<String> {
        if self.agent.secret_guards.is_empty() && self.agent.retired_guards.is_empty() && self.agent.hidden_titles.is_empty() {
            return title;
        }
        let con = self.tree.find_window(id);
        let pid = con.and_then(|con| self.window_pid(con)).or_else(|| self.pid_of_window(id));
        let (pids, windows) = self.protected(&Value::Null);
        if pid.is_some_and(|pid| pids.contains(&pid)) || con.is_some_and(|con| windows.contains(&con.0)) {
            self.agent.hidden_titles.insert(id, title);
            Some(HIDDEN_TITLE.into())
        } else {
            self.agent.hidden_titles.remove(&id);
            title
        }
    }

    /// Hides and shows titles as windows secrets were typed into come and go (see [`Ri3::title_for_tree`]).
    pub fn sync_hidden_titles(&mut self) {
        if self.agent.secret_guards.is_empty() && self.agent.retired_guards.is_empty() && self.agent.hidden_titles.is_empty() {
            return;
        }
        let protected = self.protected(&Value::Null);
        for con in self.tree.all_windows() {
            let Some(id) = self.tree.get(con).window.as_ref().and_then(|w| w.id) else { continue };
            let hide = self.is_protected(con, &protected);
            match (hide, self.agent.hidden_titles.contains_key(&id)) {
                (true, false) => {
                    let own = self.tree.get(con).window.as_ref().and_then(|w| w.title.clone());
                    self.agent.hidden_titles.insert(id, own);
                    self.tree.update_window(con, |w| w.title = Some(HIDDEN_TITLE.into()));
                }
                (false, true) => {
                    let own = self.agent.hidden_titles.remove(&id).flatten();
                    self.tree.update_window(con, |w| w.title = own);
                }
                _ => {}
            }
        }
        let windows = &self.windows;
        self.agent.hidden_titles.retain(|id, _| windows.get(*id).is_some());
    }

    /// A window's title as the agent may see it: none while it is hidden, its own one when `ri3-agent` asks for that.
    fn shown_title(&self, con: ConId, own: bool) -> (Option<String>, bool) {
        let Some(window) = self.tree.get(con).window.as_ref() else { return (None, false) };
        match window.id.and_then(|id| self.agent.hidden_titles.get(&id)) {
            Some(title) if own => (title.clone(), true),
            Some(_) => (None, true),
            None => (window.title.clone(), false),
        }
    }

    /// A window's title as the agent may see it while `protected` (see [`Ri3::protected`]) is so, and whether it is shown:
    /// its own one, also where the tree has a placeholder, unless it is protected. What the waits match: a title that may
    /// still show a secret is never matched, also not by a pattern that would tell what is in it.
    fn title_seen(&self, con: ConId, protected: &(Vec<u32>, Vec<u64>)) -> (Option<String>, bool) {
        if self.is_protected(con, protected) {
            return (None, false);
        }
        (self.shown_title(con, true).0, true)
    }

    /// What `status` tells: who is in control, whether the picture is still, which window has the focus. `own_titles`:
    /// with hidden titles, for `ri3-agent`'s checks (no security boundary, see the guards' requests); `release`: with
    /// those of windows it releases (see [`Ri3::protected`]).
    fn status(&mut self, own_titles: bool, release: &Value) -> Value {
        let focus_serial = self.sync_focus_serial();
        let guard = |g: &SecretGuard| json!({ "serial": g.serial, "window": g.window, "pid": g.pid, "page": g.page });
        let secret_guards: Vec<Value> = self.secret_guards().iter().map(guard).collect();
        let retired: Vec<Value> = self.agent.retired_guards.iter().map(guard).collect();
        let protected = self.protected(release);
        let control = &self.agent.control;
        let in_control = control.is_active();
        let (w, h) = self.screenshot_size();
        let s = self.screenshot_scale();
        let focused = self.tree.focused(&Owner::User).and_then(|con| {
            let c = self.tree.get(con);
            let window = c.window.as_ref()?;
            let (ox, oy) = self.window_surface_origin(con, s);
            let (title, hidden) = self.shown_title(con, own_titles || !self.is_protected(con, &protected));
            Some(json!({
                "id": con.0,
                "app_id": window.class,
                "title": title,
                "secret_protected": hidden && !own_titles && self.is_protected(con, &protected),
                "pid": self.window_pid(con),
                "x11": window.x11_id.is_some(),
                "surface_origin": [ox, oy],
            }))
        });
        let input_busy = self.agent.typing.pending() > 0
            || self.layouts.holds_frames()
            || self.needs_redraw
            || !self.damaged_outputs.is_empty()
            || self.frame_clock.is_scheduled()
            || self.agent.acks.pending();
        let mut reply = json!({
            "success": true,
            "user_in_control": in_control,
            "screen": [w as u32, h as u32],
            "scale": s,
            "still_ms": self.agent.changed.elapsed().as_millis() as u64,
            "input_busy": input_busy,
            "burst_had_backlog": self.agent.burst.had_backlog,
            "focused": focused,
            "focus_serial": focus_serial,
            "windows": self.tree.all_windows().len(),
            "typing": self.agent.typing.pending(),
            "typing_aborted": self.agent.typing.was_aborted(),
            "secret_guards": secret_guards,
            "retired_guards": retired,
            // How often the picture changed, for a look to be kept with (see [`KeptLook`]).
            "drawn": self.agent.drawn,
        });
        if let Some(supervisor) = self.agent.supervisor {
            reply["supervisor_pid"] = json!(supervisor);
            if let Some(bus) = isolated_session_bus() {
                reply["dbus_address"] = json!(bus);
            }
        }
        if in_control {
            let idle = control.idle(Instant::now());
            reply["user_idle_s"] = json!(idle.as_secs());
            reply["control_back_in_s"] = json!(control::idle_limit().saturating_sub(idle).as_secs());
        }
        reply
    }

    /// The picture changed: something was drawn or moved, or is about to be.
    fn note_drawn(&mut self, now: Instant) {
        self.agent.changed = now;
        self.agent.drawn += 1;
    }

    /// The look `ri3-agent` kept (see [`KeptLook`]), while it holds: nothing was drawn since, nor waits to be, and the
    /// guards and the keyboard focus are as they were.
    fn kept_look(&mut self) -> Option<Value> {
        let focus_serial = self.sync_focus_serial();
        let guards = self.guard_serials();
        let look = self.agent.kept_look.as_ref()?;
        let holds = look.drawn == self.agent.drawn
            && !self.needs_redraw
            && self.damaged_outputs.is_empty()
            && look.release["focus_serial"].as_u64() == Some(focus_serial)
            && look.guards == guards;
        if !holds {
            self.agent.kept_look = None;
        }
        self.agent.kept_look.as_ref().map(|look| look.release.clone())
    }

    /// The serials of the guards, kept and retired.
    fn guard_serials(&mut self) -> (Vec<u64>, Vec<u64>) {
        let kept = self.secret_guards().iter().map(|g| g.serial).collect();
        (kept, self.agent.retired_guards.iter().map(|g| g.serial).collect())
    }

    /// Runs after every turn of the event loop in a session.
    pub fn agent_after_dispatch(&mut self) {
        if self.needs_redraw || !self.damaged_outputs.is_empty() {
            self.note_drawn(Instant::now());
        }
        self.sync_focus_serial();
        self.type_queued(false);
        self.agent_ask();
        if !self.agent.waits.is_empty() {
            self.poll_agent_waits();
        }
        self.sync_hidden_titles();
    }

    /// Called right after `render()` finishes on a session output.
    pub fn agent_frame_rendered(&mut self, changed: bool, damage: &[Rectangle<i32, Physical>]) {
        if changed {
            let now = Instant::now();
            self.agent.frame_seq += 1;
            self.note_drawn(now);
            self.agent.burst.record_update(now);
            if !self.agent.waits.is_empty() {
                self.mark_change_waits_for_damage(damage);
            }
        }
        if !self.agent.waits.is_empty() {
            self.poll_agent_waits();
        }
    }

    /// Called when the focused app commits a `zwp_text_input_v3` update (e.g. Chromium's renderer reporting
    /// surrounding text or cursor movement while draining a queued input burst).
    pub fn agent_text_activity(&mut self) {
        if self.agent_name.is_none() {
            return;
        }
        let now = Instant::now();
        // A browser's renderer tells so that it took input, and draws after; other apps draw what they took.
        if self.focused_is_browser() {
            self.note_drawn(now);
        }
        self.agent.burst.record_update(now);
        self.mark_idle_waits_active(now);
        if !self.agent.waits.is_empty() {
            self.poll_agent_waits();
        }
    }

    pub(super) fn primary_output_physical_size(&self) -> (i32, i32) {
        self.space
            .outputs()
            .next()
            .and_then(|o| o.current_mode())
            .map_or(DESKTOP, |m| (m.size.w, m.size.h))
    }

    pub(super) fn region_physical_rect(&self, region: [f64; 4]) -> (Rectangle<i32, Physical>, (i32, i32)) {
        let size = self.primary_output_physical_size();
        let scale = self.scale_to_screenshot_width(size.0.max(1) as u32);
        (region_to_physical_rect(region, size, scale), size)
    }

    /// Reads the current output pixels into an [`RgbImage`], directly from the backend's CPU framebuffer when
    /// available (avoiding an offscreen re-render) and falling back to offscreen rendering otherwise. `covered`: areas
    /// (logical pixels of the output) painted over in the picture, see [`cover_pixels`].
    fn capture_rgb(
        &mut self,
        region: Option<[f64; 4]>,
        scale_factor: f64,
        covered: &[Rectangle<i32, Logical>],
    ) -> Result<RgbImage, Failure> {
        let output = self.space.outputs().next().cloned().ok_or(Failure::new("failed", "no output"))?;
        let desktop_width = f64::from(self.desktop_size().0);
        // Never bypass layout frame holds or scheduled frame pacing by forcing a direct `render()`.
        if self.backend.has_cpu_framebuffer(&output)
            && !self.layouts.holds_frames()
            && !self.frame_clock.is_scheduled()
        {
            if self.needs_redraw || !self.damaged_outputs.is_empty() || self.backend.cpu_framebuffer(&output).is_none() {
                self.render();
            }
            if let Some(img) = self.backend.cpu_framebuffer(&output)
                && let Some(bgra) = pixman_is_bgra(img.format())
            {
                let (w, h, stride) = (img.width(), img.height(), img.stride());
                // Safety: `img` owns `stride * h` bytes and nothing mutates it while borrowed.
                let pixels = unsafe { std::slice::from_raw_parts(img.data().cast::<u8>(), stride * h) };
                let s = self.scale_to_screenshot_width(w as u32);
                return Ok(match region {
                    Some([x0, y0, x1, y1]) => {
                        let (mut image, at) = crop_to_rgb(pixels, w, h, stride, bgra, x0 / s, y0 / s, x1 / s, y1 / s);
                        cover_rgb(&mut image, covered, w as f64 / desktop_width, at, 1.0);
                        image
                    }
                    None => {
                        let mut image = scale_to_rgb(pixels, w, h, stride, bgra, s * scale_factor);
                        cover_rgb(&mut image, covered, w as f64 / desktop_width, (0, 0), s * scale_factor);
                        image
                    }
                });
            }
        }
        let (mut scene, backend) = self.scene();
        let shot = backend.screenshot(&mut scene, &output).map_err(|err| Failure::new("failed", err))?;
        let s = self.scale_to_screenshot_width(shot.width);
        let (w, h) = (shot.width as usize, shot.height as usize);
        Ok(match region {
            Some([x0, y0, x1, y1]) => {
                let (mut image, at) = crop_to_rgb(&shot.rgba, w, h, w * 4, false, x0 / s, y0 / s, x1 / s, y1 / s);
                cover_rgb(&mut image, covered, w as f64 / desktop_width, at, 1.0);
                image
            }
            None => {
                let mut image = scale_to_rgb(&shot.rgba, w, h, w * 4, false, s * scale_factor);
                cover_rgb(&mut image, covered, w as f64 / desktop_width, (0, 0), s * scale_factor);
                image
            }
        })
    }

    /// A picture of the session, or of `region` of it, with the windows it may not show covered (see
    /// [`Ri3::covered_windows`]; `release` as there), and which those are.
    fn capture(&mut self, region: Option<[f64; 4]>, scale_factor: f64, release: &Value) -> Result<(RgbImage, Vec<u64>), Failure> {
        let origin = self.space.outputs().next().and_then(|o| self.space.output_geometry(o)).map(|g| g.loc).unwrap_or_default();
        let covered = self.covered_windows(release, origin);
        let areas: Vec<Rectangle<i32, Logical>> = covered.iter().map(|(_, area)| *area).collect();
        let image = self.capture_rgb(region, scale_factor, &areas)?;
        let mut ids: Vec<u64> = covered.into_iter().map(|(id, _)| id).filter(|&id| id != 0).collect();
        ids.dedup();
        Ok((image, ids))
    }

    /// `release`: see [`Ri3::covered_windows`].
    pub(super) fn agent_screenshot(&mut self, scale: f64, release: &Value) -> Result<Value, Failure> {
        let t = timings_enabled().then(Instant::now);
        let (image, covered) = self.capture(None, scale, release)?;
        let capture_us = t.map(|s| s.elapsed().as_micros() as u64);
        Ok(redacted_reply(image_reply(&image, capture_us), covered))
    }

    pub(super) fn agent_zoom(&mut self, region: [f64; 4], release: &Value) -> Result<Value, Failure> {
        let t = timings_enabled().then(Instant::now);
        let (image, covered) = self.capture(Some(region), 1.0, release)?;
        let capture_us = t.map(|s| s.elapsed().as_micros() as u64);
        Ok(redacted_reply(image_reply(&image, capture_us), covered))
    }

    fn parse_scale(v: &Value) -> Result<f64, Failure> {
        match v {
            Value::Null => Ok(1.0),
            _ => match v.as_f64() {
                Some(s) if s.is_finite() && (0.25..=1.0).contains(&s) => Ok(s),
                _ => Err("scale must be a number between 0.25 and 1.0".into()),
            },
        }
    }

    /// Computes a fast 64-bit word hash of the pixels in `region` (screenshot coordinates).
    /// When `render_if_dirty` is false, reads the current CPU framebuffer without flushing pending redraws
    /// so a change already in flight is still detected when it renders.
    pub(super) fn region_hash(&mut self, region: [f64; 4], render_if_dirty: bool) -> Result<u64, Failure> {
        let output = self.space.outputs().next().cloned().ok_or(Failure::new("failed", "no output"))?;
        if self.backend.has_cpu_framebuffer(&output) {
            let can_render = !self.layouts.holds_frames() && !self.frame_clock.is_scheduled();
            if can_render
                && (self.backend.cpu_framebuffer(&output).is_none()
                    || (render_if_dirty && (self.needs_redraw || !self.damaged_outputs.is_empty())))
            {
                self.render();
            }
            if let Some(img) = self.backend.cpu_framebuffer(&output) {
                let (w, h, stride) = (img.width(), img.height(), img.stride());
                // Safety: `img` owns `stride * h` bytes and nothing mutates it while borrowed.
                let pixels = unsafe { std::slice::from_raw_parts(img.data().cast::<u8>(), stride * h) };
                let s = self.scale_to_screenshot_width(w as u32);
                let [x0, y0, x1, y1] = region;
                return Ok(hash_region_u64(pixels, w, h, stride, x0 / s, y0 / s, x1 / s, y1 / s));
            }
        }
        // Only compared, never shown: nothing needs covering.
        let img = self.capture_rgb(Some(region), 1.0, &[])?;
        Ok(hash_bytes_u64(&img.rgb))
    }

    pub(super) fn parse_region(&self, v: &Value, name: &str) -> Result<[f64; 4], Failure> {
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
        // Letting go of a key or mouse button is allowed as well, or it would stay down for the user.
        let mutating = !matches!(
            action,
            "screenshot"
                | "zoom"
                | "cursor_position"
                | "windows"
                | "status"
                | "wait"
                | "key_up"
                | "left_mouse_up"
                | "launch_status"
                | "close_windows"
                | "expect_focus"
                | "wait_for_window"
                | "wait_for_change"
                | "wait_for_idle"
                | "sync"
                | "settle"
                | "secret_guard_clear"
                | "secret_guard_lift"
                | "secret_looked"
                | "secret_verify_claim"
                | "secret_verify_done"
                | "secret_guard_rearm"
                | "secret_guard_forget"
                | "renderer_confirmed"
        );
        // Input for the apps: it waits for them (see [`ack`]). Releases (`key_up`, `left_mouse_up`) bypass guards.
        let input = matches!(
            action,
            "mouse_move"
                | "left_click"
                | "right_click"
                | "middle_click"
                | "double_click"
                | "triple_click"
                | "left_mouse_down"
                | "left_click_drag"
                | "scroll"
                | "type"
                | "key"
                | "key_down"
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
        // A window that went away with input it never took: the agent hears of it before it goes on.
        if input && let Some(note) = self.agent.acks.take_gone() {
            return Some(error("window_gone", note));
        }
        let target_window = r["target_window"].as_u64();
        let prev_window = r["prev_window"].as_u64();
        let prev_pid = r["prev_pid"].as_u64().map(|p| p as u32);
        let prev_dialog = r["prev_dialog"] == true;
        let allow_dialogs_pid = if r["allow_dialogs"] == true {
            r["target_pid"]
                .as_u64()
                .map(|p| p as u32)
                .or_else(|| target_window.and_then(|id| self.window_pid(ConId(id))))
        } else {
            None
        };
        // Enforce strict target window binding (`target_window_id`, for both keyboard focus and pointer targets)
        // or default liveness check (`prev_window`) before sending any non-secret input action.
        if input && !(action == "type" && r["secret"] == true) {
            let check = if let Some(tw) = target_window {
                self.check_target_window(tw, allow_dialogs_pid)
                    .and_then(|()| self.check_target_pointer_action(action, r, tw, allow_dialogs_pid))
            } else if let Some(pw) = prev_window {
                self.check_window_alive(pw, prev_pid, prev_dialog)
            } else {
                Ok(())
            };
            if let Err(failure) = check {
                let mut reply = failure.reply();
                if let Some(focused) = self.tree.focused(&Owner::User).and_then(|con| self.window_json(con)) {
                    reply["focused"] = focused;
                }
                return Some(reply);
            }
        }
        if input {
            self.agent.acks.begin_action();
        }
        let settle = match wait::SettleMode::parse(&r["settle"]) {
            Ok(settle) => settle.filter(|_| self.agent_name.is_some()),
            Err(failure) => return Some(failure.reply()),
        };
        // A picture's `release` counts when it is taken (see [`Ri3::covered_windows`]). `{"looked": true}`: the look
        // `ri3-agent` kept, if it still holds when the picture is taken at once; else it has to look (`look_needed`).
        let mut release = r["release"].clone();
        if release["looked"] == true && matches!(action, "screenshot" | "zoom") {
            match self.kept_look().filter(|_| settle.is_none()) {
                Some(kept) => release = kept,
                None => return Some(error("look_needed", "no look holds: look at the pages first")),
            }
        }
        let settle_options = wait::SettleOptions::from_request(r);
        if let (Some(mode), "screenshot") = (settle, action) {
            return match Self::parse_scale(&r["scale"]) {
                Ok(scale) => self.start_settled_shot(
                    client_id,
                    message_type,
                    wait::ShotKind::Screenshot { scale },
                    mode,
                    release,
                    settle_options,
                ),
                Err(failure) => Some(failure.reply()),
            };
        }
        // Only the settling of a picture: `ri3-agent` looks at pages a secret was typed into after it, before it takes
        // the picture.
        if action == "settle" {
            let mode = settle.unwrap_or(wait::SettleMode::Reaction);
            return self.start_settled_shot(
                client_id,
                message_type,
                wait::ShotKind::Nothing,
                mode,
                Value::Null,
                settle_options,
            );
        }
        if let (Some(mode), "zoom") = (settle, action) {
            return match self.parse_region(&r["region"], "zoom") {
                Ok(region) => self.start_settled_shot(
                    client_id,
                    message_type,
                    wait::ShotKind::Zoom(region),
                    mode,
                    release,
                    settle_options,
                ),
                Err(failure) => Some(failure.reply()),
            };
        }
        match action {
            "wait_for_window" => return self.start_wait_for_window(client_id, message_type, r),
            "wait_for_change" => return self.start_wait_for_change(client_id, message_type, r),
            "wait_for_idle" => return self.start_wait_for_idle(client_id, message_type, r),
            "sync" => return self.start_sync(client_id, message_type),
            _ => {}
        }
        let result: Result<Value, Failure> = match action {
            "screenshot" => Self::parse_scale(&r["scale"]).and_then(|scale| {
                let mut reply = self.agent_screenshot(scale, &release)?;
                if self.agent_name.is_some() {
                    reply["input_acked"] = json!(!self.agent.acks.outstanding());
                    reply["settled"] = json!(false);
                    reply["settle_reason"] = json!("settle_none");
                    reply["waited_ms"] = json!(0);
                }
                Ok(reply)
            }),
            "zoom" => self.parse_region(&r["region"], "zoom").and_then(|region| {
                let mut reply = self.agent_zoom(region, &release)?;
                if self.agent_name.is_some() {
                    reply["input_acked"] = json!(!self.agent.acks.outstanding());
                    reply["settled"] = json!(false);
                    reply["settle_reason"] = json!("settle_none");
                    reply["waited_ms"] = json!(0);
                }
                Ok(reply)
            }),
            "expect_focus" => self.expect_focus(r),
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
            "type" => match r["text"].as_str() {
                Some(text) => match r["secret"] == true {
                    true => self.type_secret(text, r),
                    // Text meant for another window, such as a password or a batch target, is not typed elsewhere.
                    false => {
                        let strict_window = r["window"].as_u64().or(target_window);
                        let exact_window = r["window"].as_u64().is_some() && target_window.is_none();
                        let type_allow_pid = if r["allow_dialogs"] == true {
                            allow_dialogs_pid.or_else(|| strict_window.and_then(|id| self.window_pid(ConId(id))))
                        } else {
                            None
                        };
                        let guard_alive_focused =
                            strict_window.is_none() && (prev_window.is_some() || r["report_focus"] == true);
                        self.type_text_guarded(
                            text,
                            strict_window,
                            prev_window,
                            prev_pid,
                            prev_dialog,
                            r["focus_serial"].as_u64(),
                            type_allow_pid,
                            false,
                            exact_window,
                            guard_alive_focused,
                        )
                        .map(|()| json!({ "success": true }))
                    }
                }
                .map(|mut reply| {
                    // Plain keyboard text does not wait on text-input commits and can go out at once; it still goes at
                    // the pace of the app (see [`Ri3::type_queued`]).
                    if !typing::needs_text_input(text) {
                        self.type_queued(false);
                    }
                    // `paced`: typing waits for the app, so the agent need not pause between parts of a long text.
                    reply["typing"] = json!(self.agent.typing.pending());
                    reply["paced"] = json!(true);
                    reply
                }),
                None => Err("type needs text".into()),
            },
            // The guards' requests (`secret_guard_*`, a picture's `release`, `own_titles`) are ri3-agent's own, and no
            // security boundary: any client of this socket can lift a guard or read the hidden titles. Only native
            // programs of the user's reach the socket, which could as well run `op read` themselves; a web page cannot,
            // and the agent, also one misled by a page, has `unlock_screenshots` anyway. Guards keep a secret from coming
            // back by accident and from pages, not from programs in the session.
            "secret_guard_lift" => {
                // ri3-agent saw these pages gone before and after a picture. They are kept for it to see whether one comes
                // back: a browser keeps a page it left, and going back shows it again.
                let named: Vec<u64> = r["serials"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
                let (lifted, kept): (Vec<SecretGuard>, Vec<SecretGuard>) =
                    std::mem::take(&mut self.agent.secret_guards).into_iter().partition(|g| named.contains(&g.serial));
                self.agent.secret_guards = kept;
                let count = lifted.len();
                self.agent.retired_guards.extend(lifted.into_iter().filter(|g| !g.page.is_null()));
                Ok(json!({ "success": true, "count": count }))
            }
            "secret_looked" => {
                // What ri3-agent's look saw, from when ri3 said `drawn` before it (see [`KeptLook`]).
                let release = r["release"].clone();
                match release["drawn"].as_u64() {
                    Some(drawn) => {
                        let guards = self.guard_serials();
                        self.agent.kept_look = Some(KeptLook { release, drawn, guards });
                    }
                    None => self.agent.kept_look = None,
                }
                Ok(json!({ "success": true }))
            }
            "secret_verify_claim" => {
                // One look in the background at a time (see ri3-agent's `verify_pages`), for at most so long.
                let now = Instant::now();
                let free = self.agent.verifying_until.is_none_or(|until| until <= now);
                if free {
                    self.agent.verifying_until = Some(now + std::time::Duration::from_secs(10));
                }
                Ok(json!({ "success": true, "claimed": free }))
            }
            "secret_verify_done" => {
                self.agent.verifying_until = None;
                Ok(json!({ "success": true }))
            }
            "secret_guard_rearm" | "secret_guard_forget" => {
                let named: Vec<u64> = r["serials"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
                let (back, kept): (Vec<SecretGuard>, Vec<SecretGuard>) =
                    std::mem::take(&mut self.agent.retired_guards).into_iter().partition(|g| named.contains(&g.serial));
                self.agent.retired_guards = kept;
                let count = back.len();
                if action == "secret_guard_rearm" {
                    self.agent.secret_guards.extend(back);
                }
                Ok(json!({ "success": true, "count": count }))
            }
            "secret_guard_clear" => {
                let named: Vec<u64> = r["serials"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
                let before = self.agent.secret_guards.len() + self.agent.retired_guards.len();
                self.agent.secret_guards.retain(|guard| !named.contains(&guard.serial));
                self.agent.retired_guards.retain(|guard| !named.contains(&guard.serial));
                let after = self.agent.secret_guards.len() + self.agent.retired_guards.len();
                Ok(json!({ "success": true, "cleared": before - after }))
            }
            "key" | "key_down" | "key_up" => match r["text"].as_str() {
                Some(combo) => {
                    // Keys need the session's keymap. One kept for an X11 window goes now, and what waited for it first
                    // (`ri3-agent` waits until text is typed, so this is only for clients that do not).
                    if self.agent.typing.pending() > 0 {
                        self.release_typing_keymap();
                        self.type_queued(true);
                    }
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
                let protected = self.protected(&r["release"]);
                let windows = self.windows_list(r["own_titles"] == true, &protected);
                Ok(json!({ "success": true, "user_in_control": self.agent.control.is_active(), "windows": windows }))
            }
            "status" => Ok(self.status(r["own_titles"] == true, &r["release"])),
            "renderer_confirmed" => Ok(self.renderer_confirmed(r)),
            "close_windows" => Ok(self.close_windows()),
            "wait" => Ok(json!({ "success": true })),
            other => Err(Failure::new("unknown_action", format!("unknown action {other:?}"))),
        };
        self.sync_hidden_titles();
        self.apply_layout();
        // What the input does goes out to the apps before the agent hears that it was done, not at the end of this turn
        // of the event loop: whatever ri3 does in between (other requests, a frame), an app reads it before anything
        // the agent sends after the reply. An agent session in a window here took control from the user's scroll, or
        // gave it back as their pointer left, only after the agent's next action (e2e `agent`, now and then in full runs).
        if (input || matches!(action, "key_up" | "left_mouse_up"))
            && let Err(err) = self.display_handle.flush_clients()
        {
            tracing::debug!(?err, "could not send the agent's input to the apps at once");
        }
        let mut reply = result.unwrap_or_else(Failure::reply);
        if (mutating || matches!(action, "key_up" | "left_mouse_up")) && reply["success"] == true {
            self.agent.record_action();
        }
        if input
            && r["report_focus"] == true
            && reply["success"] == true
            && let Some(con) = self.tree.focused(&Owner::User)
            && prev_window != Some(con.0)
        {
            let app_id = self.tree.get(con).window.as_ref().and_then(|w| w.class.as_deref());
            reply["_focused"] = json!({
                "id": con.0,
                "pid": self.window_pid(con),
                "browser": wait::is_multiprocess_browser(app_id),
                "dialog": self.is_dialog_window(con),
            });
        }
        // The reply waits while the app is behind: the agent goes at its pace. `wait`: until the text is typed.
        let typed = action == "type" && r["wait"] == true;
        if input && reply["success"] == true && (typed || self.agent.acks.backlogged()) {
            return self.defer_input_reply(client_id, message_type, reply, typed);
        }
        Some(reply)
    }

    // Agent input goes through the same paths as the user's devices: bindings, drags, the session lock.

    fn pointer_to(&mut self, location: Point<f64, Logical>) {
        self.pointer_motion_to(location, InputTime::now());
        self.agent_input(ack::Device::Pointer, 2);
    }

    fn button(&mut self, button: u32, pressed: bool) {
        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
        self.pointer_button(button, state, InputTime::now());
        self.agent_input(ack::Device::Pointer, 2);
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
        self.agent_input(ack::Device::Pointer, 4);
    }

    fn key(&mut self, keycode: u32, pressed: bool) {
        let state = if pressed { KeyState::Pressed } else { KeyState::Released };
        self.handle_key(keycode.into(), state, InputTime::now());
        self.agent_input(ack::Device::Keyboard, 1);
        if pressed && self.focused_is_browser() {
            self.agent.burst.record_browser_key(Instant::now());
        }
    }

    /// Holds `mods` down around `f`.
    fn with_modifiers(&mut self, mods: &[Keysym], f: impl FnOnce(&mut Self)) -> Result<(), String> {
        if mods.is_empty() {
            f(self);
            return Ok(());
        }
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

    pub(super) fn window_has_drawn(&self, con: ri3_tree::ConId) -> bool {
        let window = self.tree.get(con).window.as_ref();
        window.is_some_and(|w| w.x11_id.is_some() || w.id.is_some_and(|id| self.windows.has_content(id)))
    }

    /// A window as the waits tell of it: a hidden title is not given (see [`Ri3::title_for_tree`]).
    pub(super) fn window_json(&self, con: ri3_tree::ConId) -> Option<Value> {
        self.window_entry(con, false)
    }

    /// Whether `con` is a dialog or floating transient window.
    fn is_dialog_window(&self, con: ConId) -> bool {
        let Some(win) = self.tree.get(con).window.as_ref() else { return false };
        self.tree.is_floating(con) || win.window_type.as_deref() == Some("dialog") || win.transient_for.is_some()
    }

    /// Whether `focused` is a dialog of `target`: transient for it (X11 `WM_TRANSIENT_FOR`, Wayland
    /// `xdg_toplevel.set_parent`), also through other dialogs (a dialog of its Save As), and of the same process as
    /// `target` (or `target_pid`). A process's other windows have dialogs of their own: Mousepad's second document
    /// window opened with Ctrl+Shift+N is no dialog of the first, nor is its Save As. A window that names no parent (or
    /// one ri3 does not manage, such as an X11 group leader) is a dialog of nothing.
    pub(super) fn is_dialog_of(&self, focused: ConId, target: ConId, target_pid: Option<u32>) -> bool {
        let Some(target_window) = self.tree.try_get(target).and_then(|c| c.window.as_ref()).and_then(|w| w.id) else {
            return false;
        };
        if !self.tree.exists(focused) || !self.tree.is_transient_for(focused, target_window) {
            return false;
        }
        let expected_pid = self.window_pid(target).or(target_pid);
        expected_pid.is_some() && self.window_pid(focused) == expected_pid
    }

    /// The window `con` is transient for (its parent, see [`Ri3::is_dialog_of`]), as `windows` tells of it.
    fn transient_parent(&self, con: ConId) -> Option<ConId> {
        let parent = self.tree.get(con).window.as_ref()?.transient_for?;
        self.tree.find_window(parent)
    }

    /// Checks that the window that received the previous input in an unpinned batch still exists, allowing clean
    /// closure of dialogs or same-process child windows (when no input went unconfirmed and no crash occurred) to act
    /// like a normal focus return.
    pub(super) fn check_window_alive(&mut self, window_id: u64, prev_pid: Option<u32>, prev_dialog: bool) -> Result<(), Failure> {
        let target = ConId(window_id);
        if self.tree.focused(&Owner::User) == Some(target) || self.tree.all_windows().contains(&target) {
            return Ok(());
        }
        if !self.agent.acks.has_crash()
            && let Some(focused) = self.tree.focused(&Owner::User)
        {
            let same_process = prev_pid.is_some() && self.window_pid(focused) == prev_pid;
            if prev_dialog || same_process {
                return Ok(());
            }
        }
        Err(self.gone_failure(target))
    }

    /// A window leaves the tree: its name as the tree has it (a placeholder where its title is hidden), for
    /// [`Ri3::gone_failure`].
    pub fn agent_window_unmanaged(&mut self, con: ConId) {
        if self.agent_name.is_none() {
            return;
        }
        let Some(window) = self.tree.try_get(con).and_then(|c| c.window.as_ref()) else { return };
        let name = ack::describe(window.title.as_deref(), window.class.as_deref());
        let closed = &mut self.agent.closed;
        if closed.len() == CLOSED_NAMES {
            closed.pop_front();
        }
        closed.push_back((con, name));
    }

    /// `window_gone` for the window `target` that input was meant for and that is no more: what became of its app if
    /// that ended (see [`ack`]), else which window it was.
    fn gone_failure(&mut self, target: ConId) -> Failure {
        if let Some(note) = self.agent.acks.take_gone_or_crash() {
            return Failure::new("window_gone", note);
        }
        let message = match self.agent.closed.iter().rev().find(|(con, _)| *con == target) {
            Some((_, name)) => format!("the target window {name} went away; nothing more was sent"),
            None => "the target window went away; nothing more was sent".into(),
        };
        Failure::new("window_gone", message)
    }

    /// Checks that a pointer action pinned to `target_id` targets coordinates within `target_id` (or a same-process
    /// dialog/popup when `allow_dialogs_pid` is set).
    fn check_target_pointer_action(
        &mut self,
        action: &str,
        r: &Value,
        target_id: u64,
        allow_dialogs_pid: Option<u32>,
    ) -> Result<(), Failure> {
        let mut points = Vec::new();
        match action {
            "mouse_move" => {
                if let Some(p) = self.place(r, "coordinate")? {
                    points.push(p);
                }
            }
            "left_click_drag" => {
                if let Some(a) = self.place(r, "start_coordinate")? {
                    points.push(a);
                }
                if let Some(b) = self.place(r, "coordinate")? {
                    points.push(b);
                }
            }
            "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" | "left_mouse_down"
            | "scroll" => {
                let p = match self.place(r, "coordinate")? {
                    Some(p) => p,
                    None => self.seat.get_pointer().unwrap().current_location(),
                };
                points.push(p);
            }
            _ => return Ok(()),
        }
        let target = ConId(target_id);
        let expected_pid = self.window_pid(target).or(allow_dialogs_pid);
        for loc in points {
            let mut allowed = false;
            if let Some((win, _)) = self.space.element_under(loc) {
                if let Some(wid) = crate::windows::Windows::id_of(win)
                    && let Some(con) = self.tree.find_window(wid)
                {
                    allowed = con == target
                        || (allow_dialogs_pid.is_some() && self.is_dialog_of(con, target, allow_dialogs_pid));
                } else if let Some(x11) = win.x11_surface() {
                    // An X11 menu or tooltip (override-redirect, not in the tree) of the target's process, opened while
                    // the target or its dialog has the focus (checked before); where it names the window it belongs
                    // to, that has to be the target or its dialog, not another window of the process.
                    let owner = x11.is_transient_for().map(|_| self.x11_transient_for(x11).and_then(|w| self.tree.find_window(w)));
                    let owner_allowed = owner.is_none_or(|owner| {
                        owner.is_some_and(|con| {
                            con == target
                                || (allow_dialogs_pid.is_some() && self.is_dialog_of(con, target, allow_dialogs_pid))
                        })
                    });
                    allowed = expected_pid.is_some() && x11.pid() == expected_pid && owner_allowed;
                }
            } else if let Some(con) = self.tree.window_at(loc.x as i32, loc.y as i32) {
                allowed =
                    con == target || (allow_dialogs_pid.is_some() && self.is_dialog_of(con, target, allow_dialogs_pid));
            }
            if !allowed {
                if !self.tree.all_windows().contains(&target) {
                    return Err(self.gone_failure(target));
                }
                return Err(Failure::new(
                    "focus_changed",
                    "pointer coordinate is outside the pinned target window; nothing more was sent",
                ));
            }
        }
        Ok(())
    }

    /// Checks that keyboard focus is still on `target_id` (or on a same-process dialog when `allow_dialogs_pid` is set).
    pub(super) fn check_target_window(&mut self, target_id: u64, allow_dialogs_pid: Option<u32>) -> Result<(), Failure> {
        let target = ConId(target_id);
        let focused = self.tree.focused(&Owner::User);
        if focused == Some(target) {
            return Ok(());
        }
        if let Some(focused_con) = focused
            && allow_dialogs_pid.is_some()
            && self.is_dialog_of(focused_con, target, allow_dialogs_pid)
        {
            return Ok(());
        }
        if !self.tree.all_windows().contains(&target) {
            Err(self.gone_failure(target))
        } else {
            Err(Failure::new("focus_changed", "keyboard focus moved to another window; nothing more was sent"))
        }
    }

    /// The process of the window in `con`; none for a container that is no window or does not exist (any more: the
    /// agent names windows by id, also ones that closed).
    fn window_pid(&self, con: ConId) -> Option<u32> {
        self.pid_of_window(self.tree.try_get(con)?.window.as_ref()?.id?)
    }

    fn pid_of_window(&self, id: WindowId) -> Option<u32> {
        let window = self.windows.get(id)?;
        if let Some(x11) = window.x11_surface() {
            x11.pid()
        } else {
            let client = window.toplevel()?.wl_surface().client()?;
            client.get_credentials(&self.display_handle).ok().map(|c| c.pid as u32)
        }
    }

    /// Top-left corner of the window's surface in screenshot pixels (accounting for CSD shadow margins such as
    /// Chromium's 10 px offset, so AT-SPI extents map accurately to screenshot pixels).
    fn window_surface_origin(&self, con: ConId, scale: f64) -> (f64, f64) {
        let c = self.tree.get(con);
        let (rx, ry) = (c.rect.x + c.window_rect.x, c.rect.y + c.window_rect.y);
        let offset = c
            .window
            .as_ref()
            .and_then(|w| w.id)
            .and_then(|id| self.windows.get(id))
            .filter(|win| win.x11_surface().is_none())
            .map(|win| win.geometry().loc)
            .unwrap_or_default();
        (((rx - offset.x) as f64 * scale).round(), ((ry - offset.y) as f64 * scale).round())
    }

    /// A window as `windows` tells of it. `title_shown`: with its own title also while that is hidden.
    fn window_entry(&self, con: ConId, title_shown: bool) -> Option<Value> {
        let s = self.screenshot_scale();
        let focused = self.tree.focused(&Owner::User);
        let c = self.tree.get(con);
        let w = c.window.as_ref()?;
        let r = ri3_tree::Rect::new(
            c.rect.x + c.window_rect.x,
            c.rect.y + c.window_rect.y,
            c.window_rect.width,
            c.window_rect.height,
        );
        let (ox, oy) = self.window_surface_origin(con, s);
        let (title, hidden) = self.shown_title(con, title_shown);
        Some(json!({
            "id": con.0,
            "app_id": w.class,
            "title": title,
            "secret_protected": hidden && !title_shown,
            "pid": self.window_pid(con),
            "x11": w.x11_id.is_some(),
            "focused": focused == Some(con),
            "visible": self.tree.is_window_visible(con),
            "floating": self.tree.is_floating(con),
            "dialog": self.is_dialog_window(con),
            "transient_for": self.transient_parent(con).map(|parent| parent.0),
            "rect": [(r.x as f64 * s).round(), (r.y as f64 * s).round(), (r.width as f64 * s).round(), (r.height as f64 * s).round()],
            "surface_origin": [ox, oy],
        }))
    }

    /// The session's windows, with titles as [`Ri3::status`] tells them, of windows not `protected` (see
    /// [`Ri3::protected`]).
    fn windows_list(&self, own_titles: bool, protected: &(Vec<u32>, Vec<u64>)) -> Vec<Value> {
        let windows = self.tree.all_windows().into_iter();
        windows.filter_map(|con| self.window_entry(con, own_titles || !self.is_protected(con, protected))).collect()
    }
}

/// Returns this process's D-Bus session bus address only if it points to the private socket inside this session's own
/// `$XDG_RUNTIME_DIR` (never exposing a user's bus).
fn isolated_session_bus() -> Option<String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let expected = services::address(&dir);
    let actual = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
    (actual == expected && dir.join("bus").exists()).then_some(actual)
}

/// A picture's reply, saying which windows it covers.
fn redacted_reply(mut reply: Value, covered: Vec<u64>) -> Value {
    if !covered.is_empty() {
        reply["redacted"] = json!(covered);
    }
    reply
}

/// Paints over `areas` (`[x0, y0, x1, y1]` in pixels of the picture) of a picture with `channels` bytes per pixel, RGB
/// first: dark grey with lighter stripes, so that it is plain that something is hidden there.
fn cover_pixels(pixels: &mut [u8], width: u32, height: u32, channels: usize, areas: impl Iterator<Item = [f64; 4]>) {
    let (width, height) = (i64::from(width), i64::from(height));
    for [x0, y0, x1, y1] in areas {
        // Partly covered pixels are covered.
        let (x0, y0) = ((x0.floor() as i64).clamp(0, width), (y0.floor() as i64).clamp(0, height));
        let (x1, y1) = ((x1.ceil() as i64).clamp(0, width), (y1.ceil() as i64).clamp(0, height));
        for y in y0..y1 {
            for x in x0..x1 {
                let shade = if (x + y) % 24 < 4 { 0x40 } else { 0x20 };
                let at = (y * width + x) as usize * channels;
                pixels[at..at + 3].fill(shade);
                if channels == 4 {
                    pixels[at + 3] = 0xff;
                }
            }
        }
    }
}

/// Covers `areas` (logical pixels of the desktop) of a picture drawn `scale` times as large.
pub fn cover(shot: &mut Screenshot, areas: impl Iterator<Item = Rectangle<i32, Logical>>, scale: f64) {
    let px = |v: i32| f64::from(v) * scale;
    let areas = areas.map(|a| [px(a.loc.x), px(a.loc.y), px(a.loc.x + a.size.w), px(a.loc.y + a.size.h)]);
    cover_pixels(&mut shot.rgba, shot.width, shot.height, 4, areas);
}

/// Covers `areas` (logical pixels of the desktop) of a picture made of a drawn one with `drawn` pixels per logical pixel:
/// cut out from drawn pixel `at` on, then scaled by `scale`.
fn cover_rgb(image: &mut RgbImage, areas: &[Rectangle<i32, Logical>], drawn: f64, at: (usize, usize), scale: f64) {
    let px = |v: i32, from: usize| (f64::from(v) * drawn - from as f64) * scale;
    let areas = areas.iter().map(|a| {
        [px(a.loc.x, at.0), px(a.loc.y, at.1), px(a.loc.x + a.size.w, at.0), px(a.loc.y + a.size.h, at.1)]
    });
    cover_pixels(&mut image.rgb, image.width, image.height, 3, areas);
}

fn timings_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RI3_AGENT_TIMINGS_FILE").is_some_and(|v| !v.is_empty()))
}

fn image_reply(shot: &RgbImage, capture_us: Option<u64>) -> Value {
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

/// Whether `format` is 4-byte little-endian BGRX/BGRA (`true`) or RGBX/RGBA (`false`).
fn pixman_is_bgra(format: smithay::reexports::pixman::FormatCode) -> Option<bool> {
    use smithay::reexports::pixman::FormatCode;
    match format {
        FormatCode::A8R8G8B8 | FormatCode::X8R8G8B8 => Some(true),
        FormatCode::A8B8G8R8 | FormatCode::X8B8G8R8 => Some(false),
        _ => None,
    }
}

/// Extracts (and optionally box-filter downscales) a 4-byte-per-pixel buffer directly into packed RGB.
fn scale_to_rgb(pixels: &[u8], src_w: usize, src_h: usize, stride: usize, bgra: bool, scale: f64) -> RgbImage {
    let (r_i, b_i) = if bgra { (2, 0) } else { (0, 2) };
    if scale >= 1.0 - 1e-6 {
        let mut rgb = vec![0u8; src_w * src_h * 3];
        for (y, dst_row) in rgb.chunks_exact_mut(src_w * 3).enumerate() {
            let src_row = &pixels[y * stride..y * stride + src_w * 4];
            for (src, dst) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<3>().0.iter_mut()) {
                dst[0] = src[r_i];
                dst[1] = src[1];
                dst[2] = src[b_i];
            }
        }
        return RgbImage { width: src_w as u32, height: src_h as u32, rgb };
    }
    let dst_w = (src_w as f64 * scale).round().max(1.0) as usize;
    let dst_h = (src_h as f64 * scale).round().max(1.0) as usize;
    let x_ranges: Vec<(usize, usize)> = (0..dst_w)
        .map(|x| {
            let x0 = ((x as f64 / scale) as usize).min(src_w - 1);
            let x1 = (((x + 1) as f64 / scale) as usize).max(x0 + 1).min(src_w);
            (x0, x1)
        })
        .collect();
    // Precomputed fixed-point reciprocals for fast division: (sum * inv) >> 16 == sum / n for small n.
    let mut inv = [0u32; 65];
    for (n, slot) in inv.iter_mut().enumerate().skip(1) {
        *slot = (1u32 << 16).div_ceil(n as u32);
    }
    let mut rgb = vec![0u8; dst_w * dst_h * 3];
    for (y, dst_row) in rgb.chunks_exact_mut(dst_w * 3).enumerate() {
        let y0 = ((y as f64 / scale) as usize).min(src_h - 1);
        let y1 = (((y + 1) as f64 / scale) as usize).max(y0 + 1).min(src_h);
        let y_count = y1 - y0;
        for (&(x0, x1), dst) in x_ranges.iter().zip(dst_row.as_chunks_mut::<3>().0.iter_mut()) {
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                let row = &pixels[sy * stride + x0 * 4..sy * stride + x1 * 4];
                for px in row.as_chunks::<4>().0 {
                    sum[0] += px[r_i] as u32;
                    sum[1] += px[1] as u32;
                    sum[2] += px[b_i] as u32;
                }
            }
            let n = y_count * (x1 - x0);
            if n < inv.len() {
                let m = inv[n];
                dst[0] = ((sum[0] * m) >> 16) as u8;
                dst[1] = ((sum[1] * m) >> 16) as u8;
                dst[2] = ((sum[2] * m) >> 16) as u8;
            } else {
                let n = n as u32;
                dst[0] = (sum[0] / n) as u8;
                dst[1] = (sum[1] / n) as u8;
                dst[2] = (sum[2] / n) as u8;
            }
        }
    }
    RgbImage { width: dst_w as u32, height: dst_h as u32, rgb }
}

/// Crops a 4-byte-per-pixel buffer directly into packed RGB without copying the rest of the frame. Also returns where
/// the crop starts in the buffer.
#[allow(clippy::too_many_arguments)]
fn crop_to_rgb(
    pixels: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    bgra: bool,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) -> (RgbImage, (usize, usize)) {
    let clamp = |v: f64, max: usize| (v.round().max(0.0) as usize).min(max);
    let (lo_x, hi_x) = (x0.min(x1), x0.max(x1));
    let (lo_y, hi_y) = (y0.min(y1), y0.max(y1));
    let x0 = clamp(lo_x, src_w.saturating_sub(1));
    let x1 = clamp(hi_x, src_w).max((x0 + 1).min(src_w));
    let y0 = clamp(lo_y, src_h.saturating_sub(1));
    let y1 = clamp(hi_y, src_h).max((y0 + 1).min(src_h));
    let (w, h) = (x1 - x0, y1 - y0);
    let (r_i, b_i) = if bgra { (2, 0) } else { (0, 2) };
    let mut rgb = vec![0u8; w * h * 3];
    for (row_idx, dst_row) in rgb.chunks_exact_mut(w * 3).enumerate() {
        let src_row = &pixels[(y0 + row_idx) * stride + x0 * 4..(y0 + row_idx) * stride + x1 * 4];
        for (src, dst) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<3>().0.iter_mut()) {
            dst[0] = src[r_i];
            dst[1] = src[1];
            dst[2] = src[b_i];
        }
    }
    (RgbImage { width: w as u32, height: h as u32, rgb }, (x0, y0))
}

pub(super) fn region_to_physical_rect([x0, y0, x1, y1]: [f64; 4], (pw, ph): (i32, i32), scale: f64) -> Rectangle<i32, Physical> {
    let lo_x = (x0.min(x1) / scale).floor().max(0.0) as i32;
    let hi_x = (x0.max(x1) / scale).ceil().min(pw as f64) as i32;
    let lo_y = (y0.min(y1) / scale).floor().max(0.0) as i32;
    let hi_y = (y0.max(y1) / scale).ceil().min(ph as f64) as i32;
    Rectangle::new((lo_x, lo_y).into(), ((hi_x - lo_x).max(1), (hi_y - lo_y).max(1)).into())
}

/// Fast 4-lane 64-bit word hash for pixel rows (breaks serial multiply chains for ILP speed).
fn hash_slice_u64(state: &mut [u64; 4], bytes: &[u8]) {
    const K0: u64 = 0x9e37_79b9_7f4a_7c15;
    const K1: u64 = 0xbf58_476d_1ce4_e5b9;
    const K2: u64 = 0x94d0_49bb_1331_11eb;
    const K3: u64 = 0xd6e8_feb8_6659_fd93;

    let (blocks, rest) = bytes.as_chunks::<32>();
    for block in blocks {
        let w0 = u64::from_ne_bytes(block[0..8].try_into().unwrap());
        let w1 = u64::from_ne_bytes(block[8..16].try_into().unwrap());
        let w2 = u64::from_ne_bytes(block[16..24].try_into().unwrap());
        let w3 = u64::from_ne_bytes(block[24..32].try_into().unwrap());
        state[0] = (state[0] ^ w0).wrapping_mul(K0);
        state[1] = (state[1] ^ w1).wrapping_mul(K1);
        state[2] = (state[2] ^ w2).wrapping_mul(K2);
        state[3] = (state[3] ^ w3).wrapping_mul(K3);
    }
    let (words, tail) = rest.as_chunks::<8>();
    for (i, word) in words.iter().enumerate() {
        let w = u64::from_ne_bytes(*word);
        state[i & 3] = (state[i & 3] ^ w).wrapping_mul(K0);
    }
    if !tail.is_empty() {
        let mut last = 0u64;
        for (i, &b) in tail.iter().enumerate() {
            last |= u64::from(b) << (i * 8);
        }
        state[0] = (state[0] ^ last ^ (tail.len() as u64)).wrapping_mul(K1);
    }
}

fn finish_hash_u64(state: [u64; 4]) -> u64 {
    let mut h = state[0]
        ^ state[1].rotate_left(17)
        ^ state[2].rotate_left(31)
        ^ state[3].rotate_left(47);
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

fn hash_bytes_u64(bytes: &[u8]) -> u64 {
    let mut state = [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344, 0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89];
    hash_slice_u64(&mut state, bytes);
    finish_hash_u64(state)
}

#[allow(clippy::too_many_arguments)]
fn hash_region_u64(
    pixels: &[u8],
    src_w: usize,
    src_h: usize,
    stride: usize,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) -> u64 {
    let clamp = |v: f64, max: usize| (v.round().max(0.0) as usize).min(max);
    let (lo_x, hi_x) = (x0.min(x1), x0.max(x1));
    let (lo_y, hi_y) = (y0.min(y1), y0.max(y1));
    let x0 = clamp(lo_x, src_w.saturating_sub(1));
    let x1 = clamp(hi_x, src_w).max((x0 + 1).min(src_w));
    let y0 = clamp(lo_y, src_h.saturating_sub(1));
    let y1 = clamp(hi_y, src_h).max((y0 + 1).min(src_h));
    let mut state = [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344, 0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89];
    for y in y0..y1 {
        let row = &pixels[y * stride + x0 * 4..y * stride + x1 * 4];
        hash_slice_u64(&mut state, row);
    }
    finish_hash_u64(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covered_areas_are_painted_over_in_crops_and_scaled_pictures() {
        let grey = |image: &RgbImage, x: u32, y: u32| {
            let at = ((y * image.width + x) * 3) as usize;
            matches!(image.rgb[at], 0x20 | 0x40)
        };
        let area = [Rectangle::<i32, Logical>::new((1, 0).into(), (2, 2).into())];
        // Drawn twice as large (pixels 2..6 x 0..4), cut out from drawn pixel 2, 1 on.
        let mut crop = RgbImage { width: 6, height: 4, rgb: vec![0xff; 6 * 4 * 3] };
        cover_rgb(&mut crop, &area, 2.0, (2, 1), 1.0);
        let row = |image: &RgbImage, y| (0..image.width).map(|x| grey(image, x, y)).collect::<Vec<_>>();
        assert!((0..3).all(|y| row(&crop, y) == [true, true, true, true, false, false]));
        assert_eq!(row(&crop, 3), [false; 6]);
        // The same, scaled to half: pixels 1..3 x 0..2.
        let mut small = RgbImage { width: 4, height: 2, rgb: vec![0xff; 4 * 2 * 3] };
        cover_rgb(&mut small, &area, 2.0, (0, 0), 0.5);
        assert!((0..2).all(|y| row(&small, y) == [false, true, true, false]));
    }

    #[test]
    fn covered_areas_are_painted_over_in_the_picture_size() {
        let mut shot = Screenshot { width: 8, height: 4, rgba: vec![0xff; 8 * 4 * 4] };
        // Logical 1,0 2x2 in a picture drawn twice as large: pixels 2..6 x 0..4.
        cover(&mut shot, std::iter::once(Rectangle::new((1, 0).into(), (2, 2).into())), 2.0);
        let white = |shot: &Screenshot, x: usize, y: usize| shot.rgba[(y * 8 + x) * 4] == 0xff;
        let row = |shot: &Screenshot, y| [0, 1, 2, 5, 6, 7].map(|x| white(shot, x, y));
        assert!((0..4).all(|y| row(&shot, y) == [true, true, false, false, true, true]));
        // Areas beyond the picture are cut off.
        cover(&mut shot, std::iter::once(Rectangle::new((3, 1).into(), (100, 100).into())), 2.0);
        assert!(!white(&shot, 7, 3));
    }

    #[test]
    fn processes_are_told_apart_by_their_start() {
        // The name may have spaces and parentheses.
        let stat = "4242 (a) b (c)) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 12345 67 rest";
        assert_eq!(start_time(stat), Some(987654));
        assert_eq!(start_time("4242 (cut"), None);
        let me = std::process::id();
        let started = process_started(me);
        assert!(started.is_some());
        let guard = |started| SecretGuard { serial: 1, window: 1, pid: Some(me), started, page: Value::Null };
        assert!(guard(started).process_runs());
        // Another process with the same id.
        assert!(!guard(started.map(|s| s + 1)).process_runs());
        assert!(SecretGuard::new(1, 1, Some(me), Value::Null).process_runs());
        assert!(!SecretGuard::new(1, 1, Some(u32::MAX), Value::Null).process_runs());
        assert!(!SecretGuard::new(1, 1, None, Value::Null).process_runs());
    }

    #[test]
    fn window_titles_lead_back_to_the_session() {
        for user in [false, true] {
            assert_eq!(session_of_title(&window_title("upload.1", user)), Some("upload.1"));
        }
        assert_eq!(session_of_title("ri3 agent: old"), Some("old"));
        assert_eq!(session_of_title("something else"), None);
    }

    #[test]
    fn region_hash_only_tracks_pixels_inside_the_region() {
        let mut pixels = vec![10u8; 4 * 4 * 4];
        let h0 = hash_region_u64(&pixels, 4, 4, 16, 1.0, 1.0, 3.0, 3.0);
        // Outside (0, 0)
        pixels[0] = 99;
        assert_eq!(hash_region_u64(&pixels, 4, 4, 16, 1.0, 1.0, 3.0, 3.0), h0);
        // Inside (2, 2)
        pixels[(2 * 4 + 2) * 4] = 99;
        assert_ne!(hash_region_u64(&pixels, 4, 4, 16, 1.0, 1.0, 3.0, 3.0), h0);
    }

    #[test]
    fn word_hash_detects_tail_and_unaligned_changes() {
        let mut buf = vec![0x55u8; 37];
        let base = hash_bytes_u64(&buf);
        for i in 0..buf.len() {
            buf[i] ^= 1;
            assert_ne!(hash_bytes_u64(&buf), base, "byte {i}");
            buf[i] ^= 1;
        }
    }
}
