//! Asynchronous waits for agent requests (settling after actions, waiting for windows, screen changes, apps that take
//! their input, or idle windows).
//!
//! Nothing here blocks the compositor: a request that cannot be answered at once is stored here, woken by the
//! event it waits for (a rendered frame, a client pong, a window change) or a single calloop timer, and replied to
//! over its IPC connection once ready.
//!
//! Settling: a picture after an action shows the app's reaction to it. The app first has to take the input (it
//! confirms that, see [`super::ack`]) and draw; some react later still, after a timer, a request or a dialog that
//! opens, so the picture waits [`ACTION_WINDOW`] after the app took the input (`settle: "reaction"`, the default), or
//! only [`INPUT_WINDOW`] for what it draws at once (`settle: "input"`), and then for the picture to be still for a
//! moment.

use std::time::{Duration, Instant};

use regex::Regex;
use ri3_tree::Owner;
use serde_json::{Value, json};
use smithay::utils::{Physical, Rectangle};
use smithay::wayland::shell::xdg::ShellClient;

use super::Failure;
use crate::state::Ri3;
use crate::timer::Alarm;

/// Minimum window after the app took the input of a mutating action during which settling stays open for delayed
/// reactions (e.g. a fast `:active`/menu-close frame followed by a SPA re-render or GTK dialog).
pub const ACTION_WINDOW: Duration = Duration::from_millis(260);
/// How long the picture must stay still after the last rendered frame.
pub const QUIET_AFTER_FRAME: Duration = Duration::from_millis(80);
/// `settle: "input"`: what an app draws for input it took comes within a frame or two (Chromium's renderer and GPU
/// process take two), and the picture is still that long after it.
pub const INPUT_WINDOW: Duration = Duration::from_millis(50);
pub const QUIET_AFTER_INPUT: Duration = Duration::from_millis(40);
/// `wait_for_idle`: the window with the focus drew nothing for this long after it took all input. Apps check what was
/// typed in the background, and only take a submit once they are done: GTK's file chooser ignores Return and its Save
/// button for ~0.2 s after a name was typed, and shows nothing of that.
const IDLE_QUIET: Duration = Duration::from_millis(250);
/// Maximum time settling waits for small actions (e.g. during continuous animations or an unresponsive client).
pub const STILL_AT_MOST: Duration = Duration::from_secs(2);
/// Multi-process browsers (Chromium, Firefox, Electron) confirm Wayland pings in their browser process while their
/// renderer process is still draining queued input. Matches whole identifier words (like `domain::is_browser_app_id`)
/// so unrelated app IDs such as `"zenity"` or `"ledger"` are never treated as browsers.
pub(super) fn is_multiprocess_browser(app_id: Option<&str>) -> bool {
    const BROWSERS: &[&str] = &[
        "browser", "chromium", "chrome", "firefox", "librewolf", "waterfox", "zen", "brave", "vivaldi", "opera",
        "msedge", "edge", "epiphany", "falkon", "qutebrowser", "midori", "torbrowser", "mullvadbrowser", "floorp",
        "thorium", "konqueror", "webkit", "seamonkey", "palemoon", "icecat", "electron",
    ];
    let Some(id) = app_id else { return false };
    id.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|word| BROWSERS.contains(&word))
}

/// Cap adaptive quiet below typical 500 ms text-caret blink periods so focused editors can settle cleanly.
const ADAPTIVE_QUIET_CAP: Duration = Duration::from_millis(420);
/// Settle floor when a multi-process browser hit input backpressure and no AT-SPI confirmation is available.
const BACKLOG_BROWSER_WINDOW: Duration = Duration::from_millis(250);
const BACKLOG_BROWSER_QUIET: Duration = Duration::from_millis(220);
const BACKLOG_BROWSER_DEADLINE_EXTRA: Duration = Duration::from_secs(4);
const BACKLOG_IDLE_QUIET: Duration = Duration::from_millis(350);
/// A multi-process browser's renderer can take a long burst of keys long after its browser process confirmed them, and
/// while it works through them it may draw nothing at all (2000 arrow keys to a page that takes 1.5 ms for each: one
/// frame, then none for 2.6 s), so nothing ri3 sees tells when it is done. Each key is taken as done this long after
/// the later of when it went out and when the key before it was done (an assumption: a page may take longer), unless
/// `ri3-agent` confirmed through AT-SPI that the renderer took them: the typed text is in the field, or a wait for what
/// the keys do succeeded (`renderer_confirmed`). A picture waits for that, but at most [`RENDERER_WAIT`]; one taken
/// before is not settled (`renderer_unconfirmed`). The time waited grows with the keys and then stays at that bound,
/// without a step: a burst a key longer waits a little longer, not eight times less (round 4 waited only where the
/// whole was under 2 s: 398 arrows 2060 ms, 402 arrows 262 ms). A few keys are done within the usual windows anyway.
pub const RENDERER_PER_KEY: Duration = Duration::from_millis(5);
/// How long a picture or `wait_for_idle` waits at most for a renderer to be through with keys (see
/// [`RENDERER_PER_KEY`]), counted from when it was asked for.
pub const RENDERER_WAIT: Duration = STILL_AT_MOST;

/// Adaptive `(window, quiet, deadline_extra, require_update)` driven by observed renderer drawing cadence
/// and real input backpressure (`had_backlog`) in multi-process browsers, never by raw event count alone (many keys
/// are waited for by [`RENDERER_PER_KEY`]).
///
/// The longer window and quiet, the later deadline and a frame after the last input (`require_update`) only where the
/// app's answers came late: frames alone do not say that the renderer is behind with the keys. A new Chromium window
/// draws its tab's loading spinner at 60 Hz for a few hundred milliseconds; where it stopped before the last key and
/// the keys drew nothing, a picture waited for a frame that did not come, until Chromium happened to redraw its page
/// (the picture waited 3.4–3.9 s) or the deadline (6 s, e2e `agent-mcp5` in full runs). And text typed into a page's
/// field draws a frame or two for its keys: with three frames in the burst every step into a browser waited 250 ms (and
/// a quiet of 220 ms) where `settle: "input"` says 50 (and 40), although nothing was behind. Keys still in the renderer
/// are waited for by [`RENDERER_PER_KEY`], typed text is checked in the field by `ri3-agent`, and frames that go on
/// keep the picture waiting by the quiet after them, which follows their pace (`cadence_quiet`).
fn adaptive_settle_params(
    mode: SettleMode,
    had_backlog: bool,
    updates_in_burst: u32,
    updates_after_input: u32,
    inter_update_gap: Duration,
    browser: bool,
    renderer_caught_up: bool,
) -> (Duration, Duration, Duration, bool) {
    let base_window = mode.window();
    let base_quiet = mode.quiet();
    if !browser || renderer_caught_up {
        return (base_window, base_quiet, Duration::ZERO, false);
    }
    let cadence_quiet = if updates_in_burst >= 2 {
        inter_update_gap.saturating_mul(2).min(ADAPTIVE_QUIET_CAP)
    } else {
        Duration::ZERO
    };
    if had_backlog {
        return (
            base_window.max(BACKLOG_BROWSER_WINDOW),
            base_quiet.max(cadence_quiet).max(BACKLOG_BROWSER_QUIET),
            BACKLOG_BROWSER_DEADLINE_EXTRA,
            true,
        );
    }
    if updates_after_input >= 2 {
        return (base_window, base_quiet.max(cadence_quiet), Duration::ZERO, false);
    }
    (base_window, base_quiet, Duration::ZERO, false)
}
/// Default timeout for `wait_for_window` and `wait_for_change`.
const DEFAULT_WAIT_TIMEOUT: f64 = 5.0;

#[derive(Default)]
pub struct Waits {
    pending: Vec<PendingWait>,
    /// Registered with the first wait and kept: moved and disarmed, never taken out (see [`crate::timer`]).
    timer: Option<Alarm>,
}

impl Waits {
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

pub enum ShotKind {
    Screenshot { scale: f64 },
    Zoom([f64; 4]),
    /// Only the settling.
    Nothing,
}

/// How long a picture waits after the last action.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SettleMode {
    /// Until the app took the input, drew, and did not react later within [`ACTION_WINDOW`].
    Reaction,
    /// Until the app took the input and drew what it draws at once.
    Input,
    /// Until the app took the input and drew once since, at most [`INPUT_WINDOW`]; no quiet after it. `ri3-agent` waits
    /// so before it reads a browser field that keys just changed (a selection the text then replaces).
    Drawn,
}

/// What `ri3-agent` knows about a browser's renderer when it asks for a settled picture.
#[derive(Clone, Copy, Default, Debug)]
pub struct SettleOptions {
    /// It confirmed through AT-SPI that the renderer took the typed text.
    pub renderer_caught_up: bool,
    /// Count the reaction window from now (after it waited for that) instead of from the last action.
    pub settle_from_now: bool,
    /// It checks the typed text through AT-SPI right after this settling: the keys of the text do not count as keys
    /// the renderer may still be busy with (see [`RENDERER_PER_KEY`]); if the text is not there, it says so itself.
    pub text_check: bool,
}

impl SettleOptions {
    pub fn from_request(r: &Value) -> SettleOptions {
        SettleOptions {
            renderer_caught_up: r["renderer_caught_up"] == true,
            settle_from_now: r["settle_from_now"] == true,
            text_check: r["text_check"] == true,
        }
    }
}

impl SettleMode {
    /// `settle` of a request: `true` or `"reaction"`, `"input"`; nothing for none.
    pub fn parse(v: &Value) -> Result<Option<SettleMode>, Failure> {
        match v {
            Value::Null | Value::Bool(false) => Ok(None),
            Value::Bool(true) => Ok(Some(SettleMode::Reaction)),
            Value::String(s) => match s.as_str() {
                "reaction" => Ok(Some(SettleMode::Reaction)),
                "input" => Ok(Some(SettleMode::Input)),
                "drawn" => Ok(Some(SettleMode::Drawn)),
                "none" => Ok(None),
                _ => Err(Failure::from(format!("settle must be \"reaction\", \"input\" or \"none\", not {s:?}"))),
            },
            _ => Err(Failure::from("settle must be \"reaction\", \"input\" or \"none\"")),
        }
    }

    fn window(self) -> Duration {
        match self {
            SettleMode::Reaction => ACTION_WINDOW,
            SettleMode::Input => INPUT_WINDOW,
            SettleMode::Drawn => Duration::ZERO,
        }
    }

    fn quiet(self) -> Duration {
        match self {
            SettleMode::Reaction => QUIET_AFTER_FRAME,
            SettleMode::Input => QUIET_AFTER_INPUT,
            SettleMode::Drawn => Duration::ZERO,
        }
    }
}

struct PendingWait {
    client_id: u64,
    message_type: u32,
    kind: WaitKind,
}

enum WaitKind {
    Settle(SettleWait),
    Window(WindowWait),
    Change(ChangeWait),
    Input(InputWait),
    Idle(IdleWait),
}

struct SettleWait {
    started: Instant,
    deadline: Instant,
    mode: SettleMode,
    shot: ShotKind,
    /// The picture's `release` (see [`Ri3::covered_windows`]), which counts when it is taken.
    release: Value,
    options: SettleOptions,
}

/// The reply to an input action, held back until the apps took enough of the input (see [`super::ack`]).
struct InputWait {
    reply: Value,
    /// Also until everything given to `type` is typed.
    typed: bool,
    /// Until the apps took all of it, not only all but [`super::ack::LIMIT`] events.
    all: bool,
    /// The action whose recipients it waits for; `sync`: input from after this.
    action: u64,
    since: Option<Instant>,
    started: Instant,
}

struct IdleWait {
    started: Instant,
    deadline: Instant,
    timeout_s: f64,
    /// How long nothing may be drawn.
    quiet: Duration,
    /// Whether the caller explicitly specified `quiet` (otherwise adapts to heavy input bursts).
    custom_quiet: bool,
    /// Before Return after typing (`ri3-agent` does that on its own): only dialogs wait for quiet, and not getting it
    /// is no failure.
    submit: bool,
    /// The window with the focus, where on the screen it is, and since when it drew nothing.
    focus: Option<ri3_tree::ConId>,
    rect: Option<Rectangle<i32, Physical>>,
    quiet_since: Instant,
}

struct WindowWait {
    started: Instant,
    deadline: Instant,
    matcher: WindowMatcher,
    /// `ri3-agent`'s `release` (see [`Ri3::protected`]): windows whose hidden titles it may match, as `windows` shows them.
    release: Value,
    /// `ri3-agent` wants to hear when only a window whose title is hidden matches, by its own title (`title_hidden`),
    /// to look whether its page is gone. Never passed on: the agent learns nothing of a title that may show a secret.
    hidden_matches: bool,
    /// How long `ri3-agent` waited before it asked, and its whole timeout (see [`Ri3::start_wait_for_window`]).
    waited_before: Duration,
    timeout_total: f64,
}

/// What a wait for a window found.
enum Found {
    Window(Value),
    /// Only a window whose title is hidden, by its own title (see [`WindowWait::hidden_matches`]).
    Hidden,
    Nothing,
}

struct ChangeWait {
    started: Instant,
    deadline: Instant,
    timeout_s: f64,
    region: [f64; 4],
    /// Physical rectangle on the primary output when `initial_hash` was computed.
    phys_region: Rectangle<i32, Physical>,
    output_size: (i32, i32),
    initial_hash: u64,
    needs_check: bool,
}

enum Pattern {
    Exact(String),
    Regex(Regex),
}

impl Pattern {
    fn parse(raw: &str, is_regex: bool) -> Result<Pattern, Failure> {
        if is_regex {
            Regex::new(raw)
                .map(Pattern::Regex)
                .map_err(|err| Failure::new("invalid_params", format!("invalid regex {raw:?}: {err}")))
        } else {
            Ok(Pattern::Exact(raw.to_string()))
        }
    }

    fn matches(&self, value: &str) -> bool {
        match self {
            Pattern::Exact(s) => value == s,
            Pattern::Regex(re) => re.is_match(value),
        }
    }

    fn describe(&self) -> String {
        match self {
            Pattern::Exact(s) => format!("{s:?}"),
            Pattern::Regex(re) => format!("/{}/", re.as_str()),
        }
    }
}

pub(super) struct WindowMatcher {
    id: Option<u64>,
    title: Option<Pattern>,
    app_id: Option<Pattern>,
    focused: bool,
}

impl WindowMatcher {
    pub(super) fn parse(r: &Value, action: &str, allow_focused: bool) -> Result<WindowMatcher, Failure> {
        let is_regex = match &r["regex"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(Failure::from("regex must be a boolean")),
        };
        let focused = if allow_focused {
            match &r["focused"] {
                Value::Null => false,
                Value::Bool(b) => *b,
                _ => return Err(Failure::from("focused must be a boolean")),
            }
        } else {
            false
        };
        let id = match (&r["window_id"], &r["id"]) {
            (Value::Null, Value::Null) => None,
            (v, Value::Null) | (Value::Null, v) => match v.as_u64() {
                Some(n) => Some(n),
                None => return Err(Failure::from("window_id must be a non-negative integer")),
            },
            (a, b) => match (a.as_u64(), b.as_u64()) {
                (Some(x), Some(y)) if x == y => Some(x),
                _ => return Err(Failure::from("window_id and id must match when both are given")),
            },
        };
        let title = match &r["title"] {
            Value::Null => None,
            Value::String(s) => Some(Pattern::parse(s, is_regex)?),
            _ => return Err(Failure::from("title must be a string")),
        };
        let app_id = match &r["app_id"] {
            Value::Null => None,
            Value::String(s) => Some(Pattern::parse(s, is_regex)?),
            _ => return Err(Failure::from("app_id must be a string")),
        };
        if id.is_none() && title.is_none() && app_id.is_none() {
            return Err(Failure::from(format!("{action} needs window_id, title or app_id")));
        }
        Ok(WindowMatcher { id, title, app_id, focused })
    }

    fn matches(&self, id: u64, title: Option<&str>, app_id: Option<&str>, is_focused: bool) -> bool {
        if self.focused && !is_focused {
            return false;
        }
        if let Some(expected_id) = self.id
            && id != expected_id
        {
            return false;
        }
        if let Some(pat) = &self.title
            && !title.is_some_and(|t| pat.matches(t))
        {
            return false;
        }
        if let Some(pat) = &self.app_id
            && !app_id.is_some_and(|a| pat.matches(a))
        {
            return false;
        }
        true
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(id) = self.id {
            parts.push(format!("window_id {id}"));
        }
        if let Some(t) = &self.title {
            parts.push(format!("title {}", t.describe()));
        }
        if let Some(a) = &self.app_id {
            parts.push(format!("app_id {}", a.describe()));
        }
        if self.focused {
            parts.push("focused".into());
        }
        parts.join(", ")
    }
}

fn parse_timeout(v: &Value, default_s: f64) -> Result<f64, Failure> {
    match v {
        Value::Null => Ok(default_s),
        _ => match v.as_f64() {
            Some(s) if s.is_finite() && (0.0..=300.0).contains(&s) => Ok(s),
            _ => Err(Failure::from("timeout must be a number of seconds between 0 and 300")),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettleOutcome {
    settled: bool,
    reason: Option<&'static str>,
    input_acked: bool,
}

enum Decision {
    Done(SettleOutcome),
    Until(Instant),
}

impl Ri3 {
    /// Checks whether the currently focused window matches `window_id`, `title`, and/or `app_id`. A title hidden after a
    /// secret counts only where the request's `release` shows it (see [`Ri3::title_seen`]).
    pub(super) fn expect_focus(&mut self, r: &Value) -> Result<Value, Failure> {
        let matcher = WindowMatcher::parse(r, "expect_focus", false)?;
        let protected = self.protected(&r["release"]);
        let focused_con = self.tree.focused(&Owner::User);
        let focused_window = focused_con.and_then(|con| {
            let win = self.tree.get(con).window.as_ref()?;
            let (title, shown) = self.title_seen(con, &protected);
            Some((con.0, title, shown, win.class.as_deref(), self.window_entry(con, shown)))
        });
        if let Some((id, title, shown, app_id, info)) = focused_window {
            if matcher.matches(id, title.as_deref(), app_id, true) {
                return Ok(json!({ "success": true, "focused": info }));
            }
            let title = match (title, shown) {
                (Some(title), _) => format!("{title:?}"),
                (None, true) => "untitled".into(),
                (None, false) => "with its title hidden after a secret".into(),
            };
            let got = format!("id {id} {title} (app_id: {})", app_id.map_or_else(|| "none".into(), |a| format!("{a:?}")));
            return Ok(json!({
                "success": false,
                "code": "focus_changed",
                "error": format!("focused window is {got}, expected {}", matcher.describe()),
                "focused": info,
            }));
        }
        Ok(json!({
            "success": false,
            "code": "focus_changed",
            "error": format!("no window has the focus, expected {}", matcher.describe()),
            "focused": null,
        }))
    }

    /// Starts a `wait_for_window` request. Replies immediately if already matched, or defers until matched/timeout.
    ///
    /// `ri3-agent` waits for a title with a `release` of the windows whose pages it saw gone (see [`Ri3::protected`]),
    /// `hidden_matches` (see [`WindowWait::hidden_matches`]), `waited_ms`, how long it waited already, and
    /// `timeout_total`, the whole time it waits (for the reply's `waited_ms` and the message of its timeout).
    pub(super) fn start_wait_for_window(
        &mut self,
        client_id: u64,
        message_type: u32,
        r: &Value,
    ) -> Option<Value> {
        let matcher = match WindowMatcher::parse(r, "wait_for_window", true) {
            Ok(m) => m,
            Err(f) => return Some(f.reply()),
        };
        let timeout_s = match parse_timeout(&r["timeout"], DEFAULT_WAIT_TIMEOUT) {
            Ok(t) => t,
            Err(f) => return Some(f.reply()),
        };
        let now = Instant::now();
        let wait = WindowWait {
            started: now,
            deadline: now + Duration::from_secs_f64(timeout_s),
            matcher,
            release: r["release"].clone(),
            hidden_matches: r["hidden_matches"] == true,
            waited_before: Duration::from_millis(r["waited_ms"].as_u64().unwrap_or(0)),
            timeout_total: r["timeout_total"].as_f64().filter(|t| t.is_finite()).unwrap_or(timeout_s),
        };
        if let Some(reply) = self.window_wait_reply(&wait, now) {
            return Some(reply);
        }
        self.agent.waits.pending.push(PendingWait { client_id, message_type, kind: WaitKind::Window(wait) });
        self.arm_agent_wait_timer(now);
        None
    }

    /// The reply to a wait for a window, once it can go.
    fn window_wait_reply(&mut self, wait: &WindowWait, now: Instant) -> Option<Value> {
        let waited = wait.waited_before + now.saturating_duration_since(wait.started);
        match self.find_matching_window(&wait.matcher, &wait.release) {
            Found::Window(window) => Some(json!({ "success": true, "window": window, "waited_ms": waited.as_millis() as u64 })),
            Found::Hidden if wait.hidden_matches => Some(json!({
                "success": false,
                "code": "title_hidden",
                "error": "only a window whose title is hidden after a secret matches",
            })),
            _ if now >= wait.deadline => {
                let protected = self.protected(&wait.release);
                let hidden = wait.matcher.title.is_some()
                    && self.tree.all_windows().into_iter().any(|con| self.is_protected(con, &protected));
                let mut reply = window_timeout_reply(&wait.matcher, wait.timeout_total);
                if hidden && let Some(error) = reply["error"].as_str() {
                    reply["error"] = json!(format!(
                        "{error}; a window whose title is hidden after a secret (secret_protected in windows) is matched \
                         by its title only once its page is gone"
                    ));
                }
                Some(reply)
            }
            _ => None,
        }
    }

    /// Starts a `wait_for_change` request. Defers until pixels in `region` differ from their initial hash or timeout.
    pub(super) fn start_wait_for_change(
        &mut self,
        client_id: u64,
        message_type: u32,
        r: &Value,
    ) -> Option<Value> {
        let region = if r["region"].is_null() {
            let (w, h) = self.screenshot_size();
            [0.0, 0.0, w, h]
        } else {
            match self.parse_region(&r["region"], "wait_for_change") {
                Ok(region) => region,
                Err(f) => return Some(f.reply()),
            }
        };
        let timeout_s = match parse_timeout(&r["timeout"], DEFAULT_WAIT_TIMEOUT) {
            Ok(t) => t,
            Err(f) => return Some(f.reply()),
        };
        let initial_hash = match self.region_hash(region, false) {
            Ok(h) => h,
            Err(f) => return Some(f.reply()),
        };
        let now = Instant::now();
        let timeout = Duration::from_secs_f64(timeout_s);
        if timeout.is_zero() {
            return Some(change_timeout_reply(region, timeout_s));
        }
        let (phys_region, output_size) = self.region_physical_rect(region);
        self.agent.waits.pending.push(PendingWait {
            client_id,
            message_type,
            kind: WaitKind::Change(ChangeWait {
                started: now,
                deadline: now + timeout,
                timeout_s,
                region,
                phys_region,
                output_size,
                initial_hash,
                needs_check: false,
            }),
        });
        self.arm_agent_wait_timer(now);
        None
    }

    /// Marks `wait_for_change` waiters whose watched region overlaps `damage` (or all if `damage` is empty
    /// or the primary output's physical size changed).
    pub(super) fn mark_change_waits_for_damage(&mut self, damage: &[Rectangle<i32, Physical>]) {
        let cur_size = self.primary_output_physical_size();
        let scale = self.scale_to_screenshot_width(cur_size.0.max(1) as u32);
        let now = Instant::now();
        for wait in &mut self.agent.waits.pending {
            match &mut wait.kind {
                WaitKind::Change(chg) => {
                    if chg.output_size != cur_size {
                        chg.phys_region = super::region_to_physical_rect(chg.region, cur_size, scale);
                        chg.output_size = cur_size;
                        chg.needs_check = true;
                    } else if damage.is_empty() || damage.iter().any(|d| d.overlaps(chg.phys_region)) {
                        chg.needs_check = true;
                    }
                }
                WaitKind::Idle(idle)
                    if damage.is_empty() || idle.rect.is_none_or(|rect| damage.iter().any(|d| d.overlaps(rect))) =>
                {
                    idle.quiet_since = now;
                }
                _ => {}
            }
        }
    }

    /// The first window `matcher` matches. A title hidden after a secret counts only where `release` shows it, as
    /// `windows` does (see [`Ri3::title_seen`]); else such a window is matched by everything but its title.
    fn find_matching_window(&mut self, matcher: &WindowMatcher, release: &Value) -> Found {
        let protected = self.protected(release);
        let focused = self.tree.focused(&Owner::User);
        let mut hidden = false;
        for con in self.tree.all_windows() {
            if !self.window_has_drawn(con) {
                continue;
            }
            let Some(win) = self.tree.get(con).window.as_ref() else { continue };
            let (title, shown) = self.title_seen(con, &protected);
            if matcher.matches(con.0, title.as_deref(), win.class.as_deref(), focused == Some(con)) {
                return self.window_entry(con, shown).map_or(Found::Nothing, Found::Window);
            }
            if !shown {
                let own = self.shown_title(con, true).0;
                hidden |= matcher.matches(con.0, own.as_deref(), win.class.as_deref(), focused == Some(con));
            }
        }
        if hidden { Found::Hidden } else { Found::Nothing }
    }

    /// Resets `quiet_since` on active `wait_for_idle` waiters when renderer text-input activity arrives.
    pub(super) fn mark_idle_waits_active(&mut self, now: Instant) {
        for wait in &mut self.agent.waits.pending {
            if let WaitKind::Idle(idle) = &mut wait.kind {
                idle.quiet_since = now;
            }
        }
    }

    pub(super) fn focused_is_browser(&self) -> bool {
        let app_id = self
            .tree
            .focused(&Owner::User)
            .and_then(|con| self.tree.get(con).window.as_ref())
            .and_then(|w| w.class.as_deref());
        is_multiprocess_browser(app_id)
    }

    /// Starts a settled `screenshot` or `zoom` request. Returns `Some(reply)` immediately if already settled,
    /// or `None` once queued for an asynchronous reply.
    pub(super) fn start_settled_shot(
        &mut self,
        client_id: u64,
        message_type: u32,
        shot: ShotKind,
        mode: SettleMode,
        release: Value,
        options: SettleOptions,
    ) -> Option<Value> {
        let now = Instant::now();
        let (_, _, deadline_extra, _) = adaptive_settle_params(
            mode,
            self.renderer_backlog(),
            self.agent.burst.updates_in_burst,
            self.agent.burst.updates_after_input,
            self.agent.burst.inter_update_gap,
            self.focused_is_browser(),
            options.renderer_caught_up,
        );
        let deadline = match mode {
            SettleMode::Drawn => now + INPUT_WINDOW,
            _ => now + STILL_AT_MOST + deadline_extra,
        };
        let wait = SettleWait { started: now, deadline, mode, shot, release, options };
        if let Decision::Done(outcome) = self.evaluate_settle(&wait, now) {
            return Some(self.finish_settled_shot(&wait, outcome, 0));
        }
        self.agent.waits.pending.push(PendingWait { client_id, message_type, kind: WaitKind::Settle(wait) });
        self.arm_agent_wait_timer(now);
        None
    }

    /// Whether the picture may change any moment: something is typed, drawn, or input not taken yet.
    fn busy(&self) -> bool {
        self.agent.typing.pending() > 0
            || self.layouts.holds_frames()
            || self.needs_redraw
            || !self.damaged_outputs.is_empty()
            || self.frame_clock.is_scheduled()
            || self.agent.acks.pending()
    }

    fn evaluate_settle(&self, wait: &SettleWait, now: Instant) -> Decision {
        // Reactions count from when the app took the input, if it said so after the action.
        // If `ri3-agent` just waited on AT-SPI for a browser renderer to finish draining, count from `wait.started`
        // (or from when it confirmed that before, `renderer_confirmed`) so the compositor still waits for the final
        // painted frame: the accessibility tree may show the result a frame before the picture does.
        let reaction_from = if wait.options.settle_from_now {
            Some(wait.started)
        } else {
            let action = self.agent.last_action;
            let from = match (action, self.agent.acks.confirmed_at()) {
                (Some(action), Some(taken)) => Some(action.max(taken)),
                (action, _) => action,
            };
            from.max(self.agent.burst.renderer_confirmed_at)
        };
        let (window, quiet, _, require_update) = adaptive_settle_params(
            wait.mode,
            self.renderer_backlog(),
            self.agent.burst.updates_in_burst,
            self.agent.burst.updates_after_input,
            self.agent.burst.inter_update_gap,
            self.focused_is_browser(),
            wait.options.renderer_caught_up,
        );
        // Drawn once since the input, whoever drew.
        let require_update = require_update || wait.mode == SettleMode::Drawn;
        let input_acked = !self.agent.acks.pending() && !self.agent.acks.outstanding();
        let waiting_for_renderer = require_update && self.agent.burst.updates_after_input == 0;
        let drawing = self.needs_redraw
            || !self.damaged_outputs.is_empty()
            || self.frame_clock.is_scheduled()
            || now < self.agent.changed + quiet;
        // Keys into a browser: not settled before the renderer surely took them (see [`RENDERER_PER_KEY`]); waited for
        // up to a bound.
        let unconfirmed = self.renderer_unconfirmed_until(wait.options, now);
        let confirmed_by = unconfirmed.map(|until| (until, self.agent.burst.renderer_wait_until(wait.started)));
        settle_decision(
            now,
            wait.deadline,
            self.busy(),
            self.agent.changed,
            reaction_from,
            window,
            quiet,
            input_acked,
            drawing,
            waiting_for_renderer,
            confirmed_by,
        )
    }

    /// Until when a picture cannot be sure a browser's renderer took the keys it got (see [`RENDERER_PER_KEY`]).
    fn renderer_unconfirmed_until(&self, options: SettleOptions, now: Instant) -> Option<Instant> {
        let checked = options.renderer_caught_up || options.text_check;
        if checked || !self.focused_is_browser() {
            return None;
        }
        self.agent.burst.renderer_until(now)
    }

    /// Whether a browser's renderer may be behind with input: its answers came late.
    fn renderer_backlog(&self) -> bool {
        self.agent.burst.had_backlog
    }

    /// `renderer_confirmed`: `ri3-agent` saw what the keys into the browser `window` do in its accessibility tree (a
    /// wait for it succeeded), so its renderer took them. Only for the window with the focus, which got them.
    pub(super) fn renderer_confirmed(&mut self, r: &Value) -> Value {
        let now = Instant::now();
        let focused = self.tree.focused(&Owner::User).map(|con| con.0);
        let applies = r["window"].as_u64().is_some() && r["window"].as_u64() == focused && self.focused_is_browser();
        let pending = applies && self.agent.burst.renderer_until(now).is_some();
        if pending {
            self.agent.burst.renderer_done(Some(now));
        }
        json!({ "success": true, "confirmed": pending })
    }

    fn finish_settled_shot(&mut self, wait: &SettleWait, outcome: SettleOutcome, settle_us: u64) -> Value {
        // A settling before more input (`drawn`) keeps what the burst was.
        if outcome.settled && wait.mode != SettleMode::Drawn {
            self.agent.burst.renderer_done(None);
        }
        if outcome.reason == Some("renderer_unconfirmed") {
            self.agent.burst.renderer_waited_out = true;
        }
        let mut reply = match wait.shot {
            ShotKind::Screenshot { scale } => self.agent_screenshot(scale, &wait.release),
            ShotKind::Zoom(region) => self.agent_zoom(region, &wait.release),
            ShotKind::Nothing => Ok(json!({ "success": true })),
        }
        .unwrap_or_else(Failure::reply);
        if reply["success"] == true {
            reply["input_acked"] = json!(outcome.input_acked);
            reply["settled"] = json!(outcome.settled);
            if let Some(reason) = outcome.reason {
                reply["settle_reason"] = json!(reason);
            }
            reply["waited_ms"] = json!(settle_us / 1000);
            // The picture shows what is left of a window that went away with input it did not take.
            if let Some(note) = self.agent.acks.take_gone_or_crash() {
                reply["window_gone"] = json!(note);
            }
            if let Some(timings) = reply.get_mut("_timings").and_then(Value::as_object_mut) {
                timings.insert("settle_us".into(), json!(settle_us));
            }
        }
        reply
    }

    /// Called when a Wayland shell client answered a ping.
    pub fn agent_client_pong(&mut self, client: &ShellClient) {
        self.agent_pong(client);
        self.after_agent_answer();
    }

    /// Called when a Wayland shell client's `xdg_wm_base` went away: the app ended or lost its connection. smithay
    /// calls this before it counts the object as dead (`client.alive()` is still true here), and in the same turn of
    /// the event loop as it takes the app's windows away: the next input action finds what became of it at once, also
    /// one read in that turn.
    pub fn agent_client_gone(&mut self, client: &ShellClient) {
        self.agent_shell_gone(client);
        self.after_agent_answer();
    }

    /// Holds back the reply to an input action until the apps took enough of the input, or the text is typed.
    pub(super) fn defer_input_reply(&mut self, client_id: u64, message_type: u32, reply: Value, typed: bool) -> Option<Value> {
        let action = self.agent.acks.current_action();
        let wait = InputWait { reply, typed, all: false, action, since: None, started: Instant::now() };
        self.start_input_wait(client_id, message_type, wait)
    }

    /// `sync`: answers once the apps took all of the agent's input, and went through what they made of it (asked once
    /// more: GTK may answer before it handles what it read, but reads the second question only after). A batch ends
    /// with it, so an app that crashes on its last keys fails it. Input an app has not taken for longer than
    /// [`super::ack::PATIENCE`] is not waited for: that app hung before, and was reported.
    pub(super) fn start_sync(&mut self, client_id: u64, message_type: u32) -> Option<Value> {
        let started = Instant::now();
        let since = started.checked_sub(super::ack::PATIENCE);
        let wait = InputWait { reply: json!({ "success": true }), typed: true, all: true, action: 0, since, started };
        self.start_input_wait(client_id, message_type, wait)
    }

    fn start_input_wait(&mut self, client_id: u64, message_type: u32, wait: InputWait) -> Option<Value> {
        let now = Instant::now();
        if let Some(reply) = self.input_wait_reply(&wait, now) {
            return Some(reply);
        }
        self.agent.waits.pending.push(PendingWait { client_id, message_type, kind: WaitKind::Input(wait) });
        self.arm_agent_wait_timer(now);
        None
    }

    /// The reply, once it can go.
    fn input_wait_reply(&mut self, wait: &InputWait, now: Instant) -> Option<Value> {
        let acks = &mut self.agent.acks;
        if let Some(note) = if wait.all { acks.take_gone_or_crash() } else { acks.take_gone() } {
            return Some(Failure::new("window_gone", note).reply());
        }
        if wait.typed
            && let Some((code, message)) = self.agent.typing.take_failure()
        {
            return Some(Failure::new(code, message).reply());
        }
        // Text bound to a focus (`window`, `focus_serial`) that moved on was let go of.
        if wait.typed
            && !wait.all
            && let Some(reason) = self.agent.typing.abort_reason()
        {
            return Some(match reason {
                super::typing::AbortReason::WindowGone => {
                    let mut reply = Failure::new(
                        "window_gone",
                        "the target window went away while typing; the rest was not typed",
                    )
                    .reply();
                    if let Some(focused) = self.tree.focused(&Owner::User).and_then(|con| self.window_json(con)) {
                        reply["focused"] = focused;
                    }
                    reply
                }
                super::typing::AbortReason::FocusChanged => {
                    let message = "the keyboard focus changed while typing; the rest was not typed";
                    Failure::new("focus_changed", message).reply()
                }
            });
        }
        let acks = &self.agent.acks;
        let owing = if wait.all { acks.owing(wait.since) } else { acks.behind(wait.action) };
        let typing = wait.typed && self.agent.typing.pending() > 0;
        if owing.is_none() && !typing && (!wait.all || self.agent_probe(2)) {
            let mut reply = wait.reply.clone();
            if wait.all && reply["success"] == true {
                reply["input_acked"] = json!(true);
                reply["waited_ms"] = json!(now.saturating_duration_since(wait.started).as_millis() as u64);
            }
            return Some(reply);
        }
        let owing = owing.or((wait.all && !typing).then_some(wait.started));
        if owing.is_some_and(|since| now >= since + super::ack::PATIENCE) {
            let left = self.agent.typing.pending();
            let mut message = format!(
                "the window has not taken the input it got for {} s: its app is busy or hangs. Nothing more was sent",
                super::ack::PATIENCE.as_secs()
            );
            if wait.typed && left > 0 {
                self.agent.typing.clear();
                message.push_str(&format!(" and {left} parts of the text were not typed"));
            }
            return Some(Failure::new("not_responding", message).reply());
        }
        None
    }

    /// Starts `wait_for_idle`: until the apps took all input, the window with the focus went through what it queued for
    /// itself and drew nothing for [`IDLE_QUIET`].
    pub(super) fn start_wait_for_idle(&mut self, client_id: u64, message_type: u32, r: &Value) -> Option<Value> {
        let timeout_s = match parse_timeout(&r["timeout"], DEFAULT_WAIT_TIMEOUT) {
            Ok(t) => t,
            Err(f) => return Some(f.reply()),
        };
        let custom_quiet = !r["quiet"].is_null();
        let quiet = match &r["quiet"] {
            Value::Null => IDLE_QUIET,
            v => match v.as_f64() {
                Some(s) if (0.0..=5.0).contains(&s) => Duration::from_secs_f64(s),
                _ => return Some(Failure::from("quiet must be a number of seconds between 0 and 5").reply()),
            },
        };
        let submit = r["submit"] == true;
        let dialog = self.tree.focused(&Owner::User).is_some_and(|con| self.tree.is_floating(con));
        let now = Instant::now();
        let mut wait = IdleWait {
            started: now,
            deadline: now + Duration::from_secs_f64(timeout_s),
            timeout_s,
            quiet: if submit && !dialog { Duration::ZERO } else { quiet },
            custom_quiet,
            submit,
            focus: None,
            rect: None,
            quiet_since: now,
        };
        self.track_idle_focus(&mut wait, now);
        // A frame drawn just before counts: the picture may not be still yet.
        wait.quiet_since = self.agent.changed.min(now);
        // An answer now goes back as the reply; one that has to wait comes through the IPC client's deferred reply.
        if let Some(reply) = self.idle_decision(&mut wait, now) {
            return Some(reply);
        }
        self.agent.waits.pending.push(PendingWait { client_id, message_type, kind: WaitKind::Idle(wait) });
        self.arm_agent_wait_timer(now);
        None
    }

    /// Follows the window with the focus: another one starts the quiet anew.
    fn track_idle_focus(&self, wait: &mut IdleWait, now: Instant) {
        let focus = self.tree.focused(&Owner::User);
        let rect = focus.and_then(|con| self.window_json(con)).and_then(|w| {
            let r: Vec<f64> = w["rect"].as_array()?.iter().filter_map(Value::as_f64).collect();
            Some(self.region_physical_rect([r[0], r[1], r[0] + r[2], r[1] + r[3]]).0)
        });
        if focus != wait.focus || rect != wait.rect {
            wait.focus = focus;
            wait.rect = rect;
            wait.quiet_since = now;
        }
    }

    fn idle_decision(&mut self, wait: &mut IdleWait, now: Instant) -> Option<Value> {
        if let Some(note) = self.agent.acks.take_gone_or_crash() {
            return Some(Failure::new("window_gone", note).reply());
        }
        self.track_idle_focus(wait, now);
        let busy = self.agent.typing.pending() > 0 || self.layouts.holds_frames() || self.agent.acks.pending();
        if busy {
            wait.quiet_since = now;
        }
        // Asked twice since its last input: it also went through what it queued for itself. A browser whose answers
        // came late draws once more after it (not one that only drew a lot: see `adaptive_settle_params`).
        let waiting_for_renderer = !wait.submit
            && self.focused_is_browser()
            && self.agent.burst.had_backlog
            && self.agent.burst.updates_after_input == 0;
        let answered = !busy && !waiting_for_renderer && self.agent_probe(2);
        let waited_ms = now.saturating_duration_since(wait.started).as_millis() as u64;
        if answered && now >= self.idle_due(wait, now) {
            let mut reply = json!({ "success": true, "waited_ms": waited_ms });
            if !wait.submit && self.idle_renderer(wait, now).is_some() {
                // Not through with the keys yet as far as anyone knows: the picture after says so too, without waiting
                // for them again.
                reply["renderer_unconfirmed"] = json!(true);
                self.agent.burst.reset();
                self.agent.burst.renderer_waited_out = true;
            } else if !wait.submit {
                self.agent.burst.renderer_done(None);
            }
            return Some(reply);
        }
        if now >= wait.deadline && wait.submit {
            return Some(json!({ "success": true, "idle": false, "waited_ms": waited_ms }));
        }
        if now >= wait.deadline {
            return Some(Failure::new("timeout", format!(
                "the window with the focus did not become idle within {} s: it keeps drawing or does not answer",
                wait.timeout_s
            )).reply());
        }
        None
    }

    /// Until when a browser's renderer may still work through keys, for `wait_for_idle` (see [`RENDERER_PER_KEY`]).
    fn idle_renderer(&self, wait: &IdleWait, now: Instant) -> Option<Instant> {
        if wait.submit {
            return None;
        }
        self.renderer_unconfirmed_until(SettleOptions::default(), now)
    }

    /// When `wait_for_idle` may end, as far as time goes: once the window was quiet long enough, and a browser's renderer
    /// surely took its keys or was waited for as long as a picture would ([`RENDERER_WAIT`]).
    fn idle_due(&self, wait: &IdleWait, now: Instant) -> Instant {
        let quiet = wait.quiet_since + self.idle_effective_quiet(wait);
        let at_most = self.agent.burst.renderer_wait_until(wait.started);
        let renderer = self.idle_renderer(wait, now).map(|until| until.min(at_most).min(wait.deadline));
        renderer.map_or(quiet, |renderer| quiet.max(renderer))
    }

    /// Drops any pending waits belonging to a disconnected IPC client.
    pub fn cancel_agent_waits(&mut self, client_id: u64) {
        self.agent.waits.pending.retain(|w| w.client_id != client_id);
        if self.agent.waits.pending.is_empty()
            && let Some(timer) = &self.agent.waits.timer
        {
            timer.cancel(&self.loop_handle);
        }
    }

    /// Re-evaluates pending waits and replies to any that are ready.
    pub fn poll_agent_waits(&mut self) {
        if self.agent.waits.pending.is_empty() {
            return;
        }
        let now = Instant::now();
        let pending = std::mem::take(&mut self.agent.waits.pending);
        let mut remaining = Vec::with_capacity(pending.len());
        let mut replies: Vec<(u64, u32, Value)> = Vec::new();
        for mut wait in pending {
            match &mut wait.kind {
                WaitKind::Settle(settle) => match self.evaluate_settle(settle, now) {
                    Decision::Done(outcome) => {
                        let settle_us = now.saturating_duration_since(settle.started).as_micros() as u64;
                        let reply = self.finish_settled_shot(settle, outcome, settle_us);
                        replies.push((wait.client_id, wait.message_type, reply));
                    }
                    Decision::Until(_) => remaining.push(wait),
                },
                WaitKind::Window(win_wait) => match self.window_wait_reply(win_wait, now) {
                    Some(reply) => replies.push((wait.client_id, wait.message_type, reply)),
                    None => remaining.push(wait),
                },
                WaitKind::Change(chg) => {
                    let mut done_reply = None;
                    if std::mem::take(&mut chg.needs_check) {
                        match self.region_hash(chg.region, true) {
                            Ok(hash) if hash != chg.initial_hash => {
                                let waited_ms = now.saturating_duration_since(chg.started).as_millis() as u64;
                                done_reply = Some(json!({ "success": true, "changed": true, "waited_ms": waited_ms }));
                            }
                            Ok(_) => {}
                            Err(f) => done_reply = Some(f.reply()),
                        }
                    }
                    if let Some(reply) = done_reply {
                        replies.push((wait.client_id, wait.message_type, reply));
                    } else if now >= chg.deadline {
                        replies.push((
                            wait.client_id,
                            wait.message_type,
                            change_timeout_reply(chg.region, chg.timeout_s),
                        ));
                    } else {
                        remaining.push(wait);
                    }
                }
                WaitKind::Input(input) => match self.input_wait_reply(input, now) {
                    Some(reply) => replies.push((wait.client_id, wait.message_type, reply)),
                    None => remaining.push(wait),
                },
                WaitKind::Idle(idle) => match self.idle_decision(idle, now) {
                    Some(reply) => replies.push((wait.client_id, wait.message_type, reply)),
                    None => remaining.push(wait),
                },
            }
        }
        self.agent.waits.pending = remaining;
        for (client_id, message_type, reply) in replies {
            self.reply_ipc(client_id, message_type, &reply);
        }
        self.arm_agent_wait_timer(now);
    }

    /// Arms the timer for the first moment a wait may end by time alone, as the waits were looked at `now`. Answers,
    /// frames, requests and the like are events: they wake the event loop, which looks at the waits after every turn.
    fn arm_agent_wait_timer(&mut self, now: Instant) {
        // Input that stops counting as recent: an app that does not answer is no longer waited for.
        let ages = self.agent.acks.next_change(now);
        let or_ages = |at: Instant| ages.map_or(at, |ages| at.min(ages));
        let next = self
            .agent
            .waits
            .pending
            .iter()
            .map(|wait| match &wait.kind {
                WaitKind::Settle(settle) => match self.evaluate_settle(settle, now) {
                    Decision::Until(at) => or_ages(at),
                    Decision::Done(_) => now,
                },
                WaitKind::Window(win_wait) => win_wait.deadline,
                WaitKind::Change(chg) => chg.deadline,
                WaitKind::Input(input) => {
                    let acks = &self.agent.acks;
                    let owing = if input.all { acks.owing(input.since) } else { acks.behind(input.action) };
                    or_ages(owing.map_or(now + super::ack::PATIENCE, |since| since + super::ack::PATIENCE))
                }
                // Once the window was still for long enough, what is left are the apps' answers (events).
                WaitKind::Idle(idle) => {
                    let due = self.idle_due(idle, now);
                    or_ages(if due > now { idle.deadline.min(due) } else { idle.deadline })
                }
            })
            .min();
        let Some(due) = next else {
            if let Some(timer) = &self.agent.waits.timer {
                timer.cancel(&self.loop_handle);
            }
            return;
        };
        if self.agent.waits.timer.is_none() {
            self.agent.waits.timer = Alarm::new(&self.loop_handle, Ri3::poll_agent_waits);
        }
        if let Some(timer) = &self.agent.waits.timer {
            timer.set_earlier(&self.loop_handle, due);
        }
    }
    fn idle_effective_quiet(&self, wait: &IdleWait) -> Duration {
        if wait.submit || wait.custom_quiet || !self.focused_is_browser() {
            return wait.quiet;
        }
        let cadence = if self.agent.burst.updates_in_burst >= 2 {
            self.agent.burst.inter_update_gap.saturating_mul(2).min(ADAPTIVE_QUIET_CAP)
        } else {
            Duration::ZERO
        };
        // Only where its answers came late, as for a picture (see `adaptive_settle_params`).
        let backlog = if self.agent.burst.had_backlog {
            BACKLOG_IDLE_QUIET
        } else {
            Duration::ZERO
        };
        wait.quiet.max(cadence).max(backlog)
    }
}

/// Whether a picture is settled: nothing busy, the reaction window after the input was taken over, and the picture
/// still for `quiet` after the last frame. `unconfirmed`: until when it cannot be sure that a browser's renderer took
/// the input, and until when at most to wait for that; a picture before is not settled (`renderer_unconfirmed`).
#[allow(clippy::too_many_arguments)]
fn settle_decision(
    now: Instant,
    deadline: Instant,
    busy: bool,
    changed: Instant,
    reaction_from: Option<Instant>,
    window: Duration,
    quiet: Duration,
    input_acked: bool,
    drawing: bool,
    waiting_for_renderer: bool,
    unconfirmed: Option<(Instant, Instant)>,
) -> Decision {
    let unconfirmed_now = unconfirmed.filter(|(until, _)| now < *until);
    if now >= deadline {
        let reason = if !input_acked {
            "input_unacked"
        } else if waiting_for_renderer {
            "renderer_busy"
        } else if unconfirmed_now.is_some() {
            "renderer_unconfirmed"
        } else if drawing {
            "still_drawing"
        } else {
            "timeout"
        };
        return Decision::Done(SettleOutcome { settled: false, reason: Some(reason), input_acked });
    }
    if busy || waiting_for_renderer {
        return Decision::Until(deadline);
    }
    let mut until = changed + quiet;
    if let Some(at) = reaction_from {
        until = until.max(at + window);
    }
    if let Some((confirmed, at_most)) = unconfirmed_now {
        until = until.max(confirmed.min(at_most));
    }
    let until = until.min(deadline);
    if now < until {
        Decision::Until(until)
    } else if unconfirmed_now.is_some() {
        Decision::Done(SettleOutcome { settled: false, reason: Some("renderer_unconfirmed"), input_acked })
    } else {
        Decision::Done(SettleOutcome { settled: true, reason: None, input_acked })
    }
}

fn window_timeout_reply(matcher: &WindowMatcher, timeout_s: f64) -> Value {
    Failure::new("timeout", format!("no window matching {} appeared within {timeout_s} s", matcher.describe())).reply()
}

fn change_timeout_reply([x0, y0, x1, y1]: [f64; 4], timeout_s: f64) -> Value {
    Failure::new(
        "timeout",
        format!("region [{x0}, {y0}, {x1}, {y1}] did not change within {timeout_s} s"),
    )
    .reply()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_matcher_exact_and_regex() {
        let m = WindowMatcher::parse(&json!({ "title": "Save As" }), "wait_for_window", true).unwrap();
        assert!(m.matches(1, Some("Save As"), Some("gtk"), false));
        assert!(!m.matches(1, Some("Save As…"), Some("gtk"), false));

        let m = WindowMatcher::parse(&json!({ "title": "^Save", "app_id": "mouse", "regex": true, "focused": true }), "wait_for_window", true).unwrap();
        assert!(m.matches(1, Some("Save As"), Some("org.xfce.mousepad"), true));
        assert!(!m.matches(1, Some("Save As"), Some("org.xfce.mousepad"), false));
        assert!(!m.matches(1, Some("Open"), Some("org.xfce.mousepad"), true));

        let m = WindowMatcher::parse(&json!({ "window_id": 42 }), "expect_focus", false).unwrap();
        assert!(m.matches(42, None, None, true));
        assert!(!m.matches(43, None, None, true));

        let m = WindowMatcher::parse(&json!({ "id": 7 }), "expect_focus", false).unwrap();
        assert!(m.matches(7, None, None, true));
        assert!(!m.matches(8, None, None, true));

        assert_eq!(WindowMatcher::parse(&json!({ "window_id": 1, "id": 2 }), "expect_focus", false).err().unwrap().code, "invalid_params");
        assert_eq!(WindowMatcher::parse(&json!({}), "wait_for_window", true).err().unwrap().code, "invalid_params");
        assert_eq!(
            WindowMatcher::parse(&json!({ "title": "[unclosed", "regex": true }), "wait_for_window", true).err().unwrap().code,
            "invalid_params"
        );
    }

    #[test]
    fn settle_keeps_the_reaction_window_after_a_minor_frame_and_counts_it_from_when_the_input_was_taken() {
        let t0 = Instant::now();
        let deadline = t0 + STILL_AT_MOST;
        let ms = |n| t0 + Duration::from_millis(n);
        let reaction = |now, changed, from| {
            settle_decision(
                now,
                deadline,
                false,
                changed,
                from,
                ACTION_WINDOW,
                QUIET_AFTER_FRAME,
                true,
                now < changed + QUIET_AFTER_FRAME,
                false,
                None,
            )
        };

        // Idle screen: already past QUIET_AFTER_FRAME and no recent action -> immediate Done(settled: true).
        assert!(matches!(reaction(ms(500), t0, None), Decision::Done(o) if o.settled && o.reason.is_none() && o.input_acked));

        // Fast minor frame at +15ms after the input was taken at t0 does NOT end ACTION_WINDOW early.
        match reaction(ms(100), ms(15), Some(t0)) {
            Decision::Until(at) => assert_eq!(at, t0 + ACTION_WINDOW),
            Decision::Done(_) => panic!("settled too early after minor frame"),
        }

        // Real reaction frame at +210ms extends quiet until +210 + QUIET_AFTER_FRAME.
        match reaction(ms(260), ms(210), Some(t0)) {
            Decision::Until(at) => assert_eq!(at, ms(210) + QUIET_AFTER_FRAME),
            Decision::Done(_) => panic!("did not wait QUIET_AFTER_FRAME after late frame"),
        }
        assert!(matches!(reaction(ms(210) + QUIET_AFTER_FRAME, ms(210), Some(t0)), Decision::Done(o) if o.settled));

        // A busy app takes the input late, at +300 ms: its reactions count from then.
        match reaction(ms(310), t0, Some(ms(300))) {
            Decision::Until(at) => assert_eq!(at, ms(300) + ACTION_WINDOW),
            Decision::Done(_) => panic!("returned before the late app could react"),
        }

        // "input": only what is drawn at once.
        let input = |now, changed, from| {
            settle_decision(
                now,
                deadline,
                false,
                changed,
                from,
                INPUT_WINDOW,
                QUIET_AFTER_INPUT,
                true,
                now < changed + QUIET_AFTER_INPUT,
                false,
                None,
            )
        };
        assert!(matches!(input(ms(10), t0, Some(t0)), Decision::Until(at) if at == t0 + INPUT_WINDOW));
        assert!(matches!(input(ms(55), ms(20), Some(t0)), Decision::Until(at) if at == ms(20) + QUIET_AFTER_INPUT));
        assert!(matches!(input(ms(60), ms(10), Some(t0)), Decision::Done(o) if o.settled));

        // Timeout returns Done(settled: false) with reason.
        assert!(matches!(
            settle_decision(deadline, deadline, true, deadline, Some(t0), ACTION_WINDOW, QUIET_AFTER_FRAME, true, true, false, None),
            Decision::Done(o) if !o.settled && o.reason == Some("still_drawing")
        ));
        assert!(matches!(
            settle_decision(deadline, deadline, true, deadline, Some(t0), ACTION_WINDOW, QUIET_AFTER_FRAME, false, false, false, None),
            Decision::Done(o) if !o.settled && o.reason == Some("input_unacked") && !o.input_acked
        ));
        // Heavy burst in a browser waiting for its renderer never lies `settled: true`.
        assert!(matches!(
            settle_decision(ms(500), deadline, false, t0, Some(t0), ACTION_WINDOW, QUIET_AFTER_FRAME, true, false, true, None),
            Decision::Until(at) if at == deadline
        ));
        assert!(matches!(
            settle_decision(deadline, deadline, false, t0, Some(t0), ACTION_WINDOW, QUIET_AFTER_FRAME, true, false, true, None),
            Decision::Done(o) if !o.settled && o.reason == Some("renderer_busy")
        ));
    }

    #[test]
    fn many_keys_into_a_browser_settle_only_once_the_renderer_surely_took_them() {
        let t0 = Instant::now();
        let deadline = t0 + STILL_AT_MOST;
        let ms = |n| t0 + Duration::from_millis(n);
        let decide = |now, unconfirmed| {
            settle_decision(now, deadline, false, t0, Some(t0), INPUT_WINDOW, QUIET_AFTER_INPUT, true, false, false, unconfirmed)
        };
        let bound = t0 + RENDERER_WAIT;
        // Near: waited for, then settled.
        assert!(matches!(decide(ms(100), Some((ms(300), bound))), Decision::Until(at) if at == ms(300)));
        assert!(matches!(decide(ms(300), Some((ms(300), bound))), Decision::Done(o) if o.settled));
        // Far (2000 keys, 10 s): waited for up to the bound, and not settled then.
        assert!(matches!(decide(ms(100), Some((ms(10_000), bound))), Decision::Until(at) if at == bound));
        assert!(matches!(
            decide(bound, Some((ms(10_000), bound))),
            Decision::Done(o) if !o.settled && o.reason == Some("renderer_unconfirmed")
        ));
        // At the deadline the reason says so as well.
        assert!(matches!(
            settle_decision(deadline, deadline, true, t0, Some(t0), INPUT_WINDOW, QUIET_AFTER_INPUT, true, true, false, Some((ms(20_000), bound))),
            Decision::Done(o) if !o.settled && o.reason == Some("renderer_unconfirmed")
        ));
    }

    #[test]
    fn the_renderer_is_waited_for_once_for_the_same_keys() {
        let t0 = Instant::now();
        let mut burst = super::super::BurstTracker::default();
        burst.record_input(t0);
        (0..5000).for_each(|_| burst.record_browser_key(t0));
        assert_eq!(burst.renderer_wait_until(t0), t0 + RENDERER_WAIT);
        // wait_for_idle waited its 2 s and was not sure: the picture after it is not settled, at once.
        burst.renderer_waited_out = true;
        let later = t0 + RENDERER_WAIT;
        let unconfirmed = burst.renderer_until(later).map(|until| (until, burst.renderer_wait_until(later)));
        assert!(matches!(
            settle_decision(later, later + STILL_AT_MOST, false, t0, Some(t0), INPUT_WINDOW, QUIET_AFTER_INPUT, true, false, false, unconfirmed),
            Decision::Done(o) if !o.settled && o.reason == Some("renderer_unconfirmed")
        ));
        // More keys are waited for anew.
        burst.record_browser_key(later);
        assert_eq!(burst.renderer_wait_until(later), later + RENDERER_WAIT);
    }

    /// How long a picture waits for `keys` sent at once into a browser, and whether it is settled then.
    fn picture_after(keys: u32) -> (Duration, bool) {
        let t0 = Instant::now();
        let mut burst = super::super::BurstTracker::default();
        burst.record_input(t0);
        (0..keys).for_each(|_| burst.record_browser_key(t0));
        let deadline = t0 + STILL_AT_MOST + BACKLOG_BROWSER_DEADLINE_EXTRA;
        let mut now = t0;
        loop {
            let unconfirmed = burst.renderer_until(now).map(|until| (until, t0 + RENDERER_WAIT));
            let decision = settle_decision(
                now, deadline, false, t0, Some(t0), INPUT_WINDOW, QUIET_AFTER_INPUT, true, false, false, unconfirmed,
            );
            match decision {
                Decision::Until(at) => now = at,
                Decision::Done(outcome) => return (now - t0, outcome.settled),
            }
        }
    }

    #[test]
    fn the_wait_for_a_renderer_grows_with_the_keys_without_a_step() {
        // Astra: 398 arrows waited 2060 ms, 402 arrows 262 ms. Now about the same.
        let (w398, settled398) = picture_after(398);
        let (w402, settled402) = picture_after(402);
        assert!(settled398 && !settled402, "only those that surely went through are settled");
        assert!(w398 <= w402 && w402 - w398 < Duration::from_millis(30), "{w398:?} {w402:?}");
        // Growing, then bounded, never shorter for more keys.
        let mut before = Duration::ZERO;
        for keys in [0, 1, 10, 16, 17, 50, 100, 200, 399, 400, 401, 1000, 5000] {
            let (waited, _) = picture_after(keys);
            assert!(waited >= before && waited <= RENDERER_WAIT, "{keys} keys: {waited:?} after {before:?}");
            before = waited;
        }
        // A few keys add nothing to the picture's own window.
        assert_eq!(picture_after(5).0, INPUT_WINDOW);
    }

    #[test]
    fn a_renderer_works_through_keys_one_after_another_and_a_pause_does_not_forget_them() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut burst = super::super::BurstTracker::default();
        burst.record_input(t0);
        (0..100).for_each(|_| burst.record_browser_key(t0));
        assert_eq!(burst.renderer_until(t0), Some(ms(500)));
        // Keys that come slower than it takes them do not pile up.
        let mut slow = super::super::BurstTracker::default();
        (0..10).for_each(|i| slow.record_browser_key(ms(i * 20)));
        assert_eq!(slow.renderer_until(ms(180)), Some(ms(185)));
        // A new burst (input after a pause) keeps what the renderer still has to do; once that passed, it is gone.
        burst.record_input(ms(300));
        assert_eq!(burst.renderer_until(ms(300)), Some(ms(500)));
        assert_eq!(burst.renderer_until(ms(500)), None);
        // Confirmed: nothing left, and reactions count from then.
        (0..100).for_each(|_| burst.record_browser_key(ms(600)));
        burst.renderer_done(Some(ms(610)));
        assert_eq!((burst.renderer_until(ms(611)), burst.renderer_confirmed_at), (None, Some(ms(610))));
    }

    #[test]
    fn adaptive_settle_depends_on_backlog_and_cadence_not_raw_count() {
        // Immediate single-frame action: exact baseline timings, no extra wait.
        assert_eq!(
            adaptive_settle_params(SettleMode::Input, false, 1, 1, Duration::from_millis(120), true, false),
            (INPUT_WINDOW, QUIET_AFTER_INPUT, Duration::ZERO, false)
        );
        // Non-browser (GTK/terminal): exact baseline timings even across multi-frame bursts.
        assert_eq!(
            adaptive_settle_params(SettleMode::Input, true, 5, 2, Duration::from_millis(150), false, false),
            (INPUT_WINDOW, QUIET_AFTER_INPUT, Duration::ZERO, false)
        );
        // Two post-input frames in a browser extend quiet based on observed inter-frame cadence.
        assert_eq!(
            adaptive_settle_params(SettleMode::Input, false, 2, 2, Duration::from_millis(150), true, false),
            (INPUT_WINDOW, Duration::from_millis(300), Duration::ZERO, false)
        );
        // A backlogged browser without AT-SPI confirmation requires an update and extends quiet/deadline.
        let (win, quiet, extra, req) =
            adaptive_settle_params(SettleMode::Input, true, 3, 0, Duration::from_millis(350), true, false);
        assert!(win >= BACKLOG_BROWSER_WINDOW);
        assert_eq!(quiet, ADAPTIVE_QUIET_CAP);
        assert_eq!(extra, BACKLOG_BROWSER_DEADLINE_EXTRA);
        assert!(req);
        // Frames alone, however many, do not: the keys still in its renderer are waited for by RENDERER_PER_KEY, and
        // frames that go on by the quiet after them (see the tests below).
        for (updates, after) in [(3, 1), (4, 1), (15, 14), (30, 0)] {
            assert_eq!(
                adaptive_settle_params(SettleMode::Input, false, updates, after, Duration::from_millis(17), true, false),
                (INPUT_WINDOW, QUIET_AFTER_INPUT, Duration::ZERO, false),
                "{updates} updates, {after} after the input"
            );
        }
        assert_eq!(
            adaptive_settle_params(SettleMode::Reaction, false, 5, 1, Duration::from_millis(17), true, false),
            (ACTION_WINDOW, QUIET_AFTER_FRAME, Duration::ZERO, false)
        );
        // Once AT-SPI confirmed the browser renderer caught up, no artificial backlog floor or require_update.
        assert_eq!(
            adaptive_settle_params(SettleMode::Input, true, 5, 1, Duration::from_millis(200), true, true),
            (INPUT_WINDOW, QUIET_AFTER_INPUT, Duration::ZERO, false)
        );
    }

    #[test]
    fn keys_that_draw_nothing_while_a_browser_animated_settle_without_a_frame_after_them() {
        // A new Chromium window: its tab's loading spinner drew 11 frames while the keys went in and stopped before the
        // last one, the keys drew nothing, and the renderer surely took them. Waited for a frame after the keys until
        // Chromium happened to redraw (3.4–3.9 s) or the deadline (6 s, renderer_busy).
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let (window, quiet, extra, require_update) =
            adaptive_settle_params(SettleMode::Input, false, 11, 0, Duration::from_millis(17), true, false);
        let waiting_for_renderer = require_update; // no frame after the last input
        let decide = |now| {
            settle_decision(now, t0 + STILL_AT_MOST + extra, false, t0, Some(ms(100)), window, quiet, true, false,
                            waiting_for_renderer, None)
        };
        assert!(matches!(decide(ms(110)), Decision::Until(at) if at == ms(100) + window));
        assert!(matches!(decide(ms(100) + window), Decision::Done(o) if o.settled));
        // A browser whose answers came late still draws once more first.
        let late = adaptive_settle_params(SettleMode::Input, true, 11, 0, Duration::from_millis(17), true, false).3;
        assert!(late);
    }

    /// When a picture after `keys` sent 1 ms apart into a browser at `t0`, which drew `frames` frames while they went
    /// in, is taken (counted from `t0`), and whether it is settled.
    fn picture_after_keys_that_drew(keys: u64, frames: u64) -> (Duration, bool) {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut burst = super::super::BurstTracker::default();
        let mut changed = t0;
        for i in 0..keys {
            burst.record_input(ms(i));
            burst.record_browser_key(ms(i));
            if frames > 0 && i % (keys / frames).max(1) == 0 && burst.updates_in_burst < frames as u32 {
                changed = ms(i + 1);
                burst.record_update(changed);
            }
        }
        // The browser process took the last key at once.
        let taken = ms(keys);
        let (window, quiet, extra, require_update) = adaptive_settle_params(
            SettleMode::Input,
            burst.had_backlog,
            burst.updates_in_burst,
            burst.updates_after_input,
            burst.inter_update_gap,
            true,
            false,
        );
        let waiting_for_renderer = require_update && burst.updates_after_input == 0;
        let mut now = taken;
        loop {
            let unconfirmed = burst.renderer_until(now).map(|until| (until, taken + RENDERER_WAIT));
            let decision = settle_decision(now, taken + STILL_AT_MOST + extra, false, changed, Some(taken), window,
                                           quiet, true, false, waiting_for_renderer, unconfirmed);
            match decision {
                Decision::Until(at) => now = at,
                Decision::Done(outcome) => return (now - t0, outcome.settled),
            }
        }
    }

    #[test]
    fn frames_of_the_keys_do_not_stretch_the_window_and_the_renderer_is_waited_for_all_the_same() {
        // The ten everyday steps into a page's field (e2e agent-mcp5 everyday, tests/perf/agent.py --browser): 18 keys,
        // the text drew three frames, and the picture waited 250 ms after the input and 220 ms after the last frame,
        // where `settle: "input"` says 50 and 40 (with two frames it did). Now 5 ms a key, as for keys that draw
        // nothing.
        let (waited, settled) = picture_after_keys_that_drew(18, 3);
        assert!(settled);
        assert_eq!(waited, Duration::from_millis(18 * 5));
        // However many frames came, the same: agent-mcp4's 10 keys into a busy page drew one frame, and its picture
        // never had the longer window. 50 ms after the last key was taken.
        for frames in [0, 1, 2, 3, 10] {
            assert_eq!(picture_after_keys_that_drew(10, frames), (Duration::from_millis(60), true), "{frames} frames");
        }
        // Bursts (agent-mcp5 bursts): 400 keys are waited for at 5 ms a key, 2000 up to RENDERER_WAIT, as before.
        assert_eq!(picture_after_keys_that_drew(400, 20), (Duration::from_millis(2000), true));
        assert_eq!(picture_after_keys_that_drew(2000, 20), (Duration::from_millis(2000) + RENDERER_WAIT, false));
    }

    #[test]
    fn the_quiet_follows_the_pace_of_the_app_not_of_the_agent() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut burst = super::super::BurstTracker::default();
        burst.record_input(ms(0));
        burst.record_update(ms(5));
        // The agent pauses for 100 ms (it reads a field, or waits for the app to answer an emoji it committed) and
        // types on: that is not how fast the app draws (two pictures of agent-mcp5's emoji waited 181 and 191 ms, a
        // quiet of twice such a gap).
        burst.record_input(ms(105));
        burst.record_update(ms(110));
        assert_eq!(burst.inter_update_gap, Duration::ZERO);
        let params = |b: &super::super::BurstTracker| {
            adaptive_settle_params(SettleMode::Input, false, b.updates_in_burst, b.updates_after_input,
                                   b.inter_update_gap, true, false)
        };
        burst.record_update(ms(126));
        assert_eq!(params(&burst), (INPUT_WINDOW, QUIET_AFTER_INPUT, Duration::ZERO, false));
        // What it draws for the same input at its own pace keeps the picture waiting twice as long as its slowest gap.
        burst.record_update(ms(226));
        assert_eq!(burst.inter_update_gap, Duration::from_millis(100));
        assert_eq!(params(&burst), (INPUT_WINDOW, Duration::from_millis(200), Duration::ZERO, false));
    }

    #[test]
    fn multiprocess_browser_matches_whole_words_only() {
        assert!(is_multiprocess_browser(Some("chromium")));
        assert!(is_multiprocess_browser(Some("org.mozilla.firefox")));
        assert!(is_multiprocess_browser(Some("zen-browser")));
        assert!(is_multiprocess_browser(Some("microsoft-edge")));
        assert!(is_multiprocess_browser(Some("Electron")));
        assert!(!is_multiprocess_browser(Some("zenity")));
        assert!(!is_multiprocess_browser(Some("ledger")));
        assert!(!is_multiprocess_browser(Some("knowledge-base")));
        assert!(!is_multiprocess_browser(Some("foot")));
        assert!(!is_multiprocess_browser(None));
    }

    #[test]
    fn settle_modes() {
        assert_eq!(SettleMode::parse(&json!(true)).unwrap(), Some(SettleMode::Reaction));
        assert_eq!(SettleMode::parse(&json!("input")).unwrap(), Some(SettleMode::Input));
        assert_eq!(SettleMode::parse(&json!("drawn")).unwrap(), Some(SettleMode::Drawn));
        assert_eq!((SettleMode::Drawn.window(), SettleMode::Drawn.quiet()), (Duration::ZERO, Duration::ZERO));
        assert_eq!(SettleMode::parse(&json!("none")).unwrap(), None);
        assert_eq!(SettleMode::parse(&Value::Null).unwrap(), None);
        assert_eq!(SettleMode::parse(&json!("fast")).err().unwrap().code, "invalid_params");
    }
}
