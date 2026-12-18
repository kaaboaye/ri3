//! Asynchronous waits for agent requests (settling after actions, waiting for windows or screen changes).
//!
//! Nothing here blocks the compositor: a request that cannot be answered at once is stored here, woken by the
//! event it waits for (a rendered frame, a client pong, a window change) or a single calloop timer, and replied to
//! over its IPC connection once ready.

use std::time::{Duration, Instant};

use regex::Regex;
use ri3_tree::Owner;
use serde_json::{Value, json};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Physical, Rectangle, SERIAL_COUNTER};
use smithay::wayland::shell::xdg::ShellClient;

use super::Failure;
use crate::state::Ri3;

/// Minimum window after a mutating action during which settling stays open for delayed reactions
/// (e.g. a fast `:active`/menu-close frame followed by a SPA re-render or GTK dialog).
pub const ACTION_WINDOW: Duration = Duration::from_millis(260);
/// How long the picture must stay still after the last rendered frame (and after a client pong).
pub const QUIET_AFTER_FRAME: Duration = Duration::from_millis(80);
/// Maximum time settling waits (e.g. during continuous animations or an unresponsive client).
pub const STILL_AT_MOST: Duration = Duration::from_secs(2);
/// Default timeout for `wait_for_window` and `wait_for_change`.
const DEFAULT_WAIT_TIMEOUT: f64 = 5.0;

#[derive(Default)]
pub struct Waits {
    pending: Vec<PendingWait>,
    timer: Option<(RegistrationToken, Instant)>,
}

impl Waits {
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

pub enum ShotKind {
    Screenshot { scale: f64 },
    Zoom([f64; 4]),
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
}

struct SettleWait {
    started: Instant,
    deadline: Instant,
    /// When the last mutating action ran, if still within [`ACTION_WINDOW`].
    action_at: Option<Instant>,
    /// Wayland shell client pinged to ensure it has processed the action before settling finishes.
    ping: Option<ShellClient>,
    /// When the ping was answered (or the client disconnected), so we still wait [`QUIET_AFTER_FRAME`] after it.
    pong_at: Option<Instant>,
    shot: ShotKind,
}

struct WindowWait {
    started: Instant,
    deadline: Instant,
    timeout_s: f64,
    matcher: WindowMatcher,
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
        if title.is_none() && app_id.is_none() {
            return Err(Failure::from(format!("{action} needs title or app_id")));
        }
        Ok(WindowMatcher { title, app_id, focused })
    }

    fn matches(&self, title: Option<&str>, app_id: Option<&str>, is_focused: bool) -> bool {
        if self.focused && !is_focused {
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

enum Decision {
    Done(bool),
    Until(Instant),
}

impl Ri3 {
    /// Checks whether the currently focused window matches `title` and/or `app_id`.
    pub(super) fn expect_focus(&self, r: &Value) -> Result<Value, Failure> {
        let matcher = WindowMatcher::parse(r, "expect_focus", false)?;
        let focused_con = self.tree.focused(&Owner::User);
        let focused_window = focused_con.and_then(|con| {
            let win = self.tree.get(con).window.as_ref()?;
            Some((win.title.as_deref(), win.class.as_deref(), self.window_json(con)))
        });
        if let Some((title, app_id, info)) = focused_window {
            if matcher.matches(title, app_id, true) {
                return Ok(json!({ "success": true, "focused": info }));
            }
            let got = format!(
                "{} (app_id: {})",
                title.map_or_else(|| "untitled".into(), |t| format!("{t:?}")),
                app_id.map_or_else(|| "none".into(), |a| format!("{a:?}")),
            );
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
        if let Some(window) = self.find_matching_window(&matcher) {
            return Some(json!({ "success": true, "window": window, "waited_ms": 0 }));
        }
        let now = Instant::now();
        let timeout = Duration::from_secs_f64(timeout_s);
        if timeout.is_zero() {
            return Some(window_timeout_reply(&matcher, timeout_s));
        }
        self.agent.waits.pending.push(PendingWait {
            client_id,
            message_type,
            kind: WaitKind::Window(WindowWait { started: now, deadline: now + timeout, timeout_s, matcher }),
        });
        self.arm_agent_wait_timer();
        None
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
        self.arm_agent_wait_timer();
        None
    }

    /// Marks `wait_for_change` waiters whose watched region overlaps `damage` (or all if `damage` is empty
    /// or the primary output's physical size changed).
    pub(super) fn mark_change_waits_for_damage(&mut self, damage: &[Rectangle<i32, Physical>]) {
        let cur_size = self.primary_output_physical_size();
        let scale = self.scale_to_screenshot_width(cur_size.0.max(1) as u32);
        for wait in &mut self.agent.waits.pending {
            if let WaitKind::Change(chg) = &mut wait.kind {
                if chg.output_size != cur_size {
                    chg.phys_region = super::region_to_physical_rect(chg.region, cur_size, scale);
                    chg.output_size = cur_size;
                    chg.needs_check = true;
                } else if damage.is_empty() || damage.iter().any(|d| d.overlaps(chg.phys_region)) {
                    chg.needs_check = true;
                }
            }
        }
    }

    fn find_matching_window(&self, matcher: &WindowMatcher) -> Option<Value> {
        let focused = self.tree.focused(&Owner::User);
        for con in self.tree.all_windows() {
            if !self.window_has_drawn(con) {
                continue;
            }
            let Some(win) = self.tree.get(con).window.as_ref() else { continue };
            if matcher.matches(win.title.as_deref(), win.class.as_deref(), focused == Some(con)) {
                return self.window_json(con);
            }
        }
        None
    }

    /// Starts a settled `screenshot` or `zoom` request. Returns `Some(reply)` immediately if already settled,
    /// or `None` once queued for an asynchronous reply.
    pub(super) fn start_settled_shot(
        &mut self,
        client_id: u64,
        message_type: u32,
        shot: ShotKind,
    ) -> Option<Value> {
        let now = Instant::now();
        let action_at = self.agent.last_action.filter(|&at| now.saturating_duration_since(at) < ACTION_WINDOW);
        let mut wait = SettleWait {
            started: now,
            deadline: now + STILL_AT_MOST,
            action_at,
            ping: None,
            pong_at: None,
            shot,
        };
        if let Decision::Done(settled) = self.evaluate_settle(&wait, now) {
            return Some(self.finish_settled_shot(&wait, settled, 0));
        }
        // Ask the focused Wayland client to acknowledge events already sent before settling finishes.
        if wait.action_at.is_some()
            && let Some(shell_client) = self.focused_shell_client()
            && shell_client.send_ping(SERIAL_COUNTER.next_serial()).is_ok()
        {
            wait.ping = Some(shell_client);
        }
        self.agent.waits.pending.push(PendingWait { client_id, message_type, kind: WaitKind::Settle(wait) });
        self.arm_agent_wait_timer();
        None
    }

    fn focused_shell_client(&self) -> Option<ShellClient> {
        let con = self.tree.focused(&Owner::User)?;
        let id = self.tree.get(con).window.as_ref()?.id?;
        let window = self.windows.get(id)?;
        Some(window.toplevel()?.client())
    }

    fn evaluate_settle(&self, wait: &SettleWait, now: Instant) -> Decision {
        let busy = self.agent.typing.pending() > 0
            || self.layouts.holds_frames()
            || self.needs_redraw
            || !self.damaged_outputs.is_empty()
            || self.frame_clock.is_scheduled();
        settle_decision(now, wait.deadline, busy, wait.ping.is_some(), self.agent.changed, wait.action_at, wait.pong_at)
    }

    fn finish_settled_shot(&mut self, wait: &SettleWait, settled: bool, settle_us: u64) -> Value {
        let mut reply = match wait.shot {
            ShotKind::Screenshot { scale } => self.agent_screenshot(scale),
            ShotKind::Zoom(region) => self.agent_zoom(region),
        }
        .unwrap_or_else(Failure::reply);
        if reply["success"] == true {
            reply["settled"] = json!(settled);
            if let Some(timings) = reply.get_mut("_timings").and_then(Value::as_object_mut) {
                timings.insert("settle_us".into(), json!(settle_us));
            }
        }
        reply
    }

    /// Called when a Wayland shell client answered a ping (or disconnected).
    pub fn agent_client_pong(&mut self, client: &ShellClient) {
        let mut woke = false;
        let now = Instant::now();
        for wait in &mut self.agent.waits.pending {
            if let WaitKind::Settle(settle) = &mut wait.kind
                && settle.ping.as_ref() == Some(client)
            {
                settle.ping = None;
                settle.pong_at = Some(now);
                woke = true;
            }
        }
        if woke {
            self.poll_agent_waits();
        }
    }

    /// Drops any pending waits belonging to a disconnected IPC client.
    pub fn cancel_agent_waits(&mut self, client_id: u64) {
        self.agent.waits.pending.retain(|w| w.client_id != client_id);
        if self.agent.waits.pending.is_empty()
            && let Some((token, _)) = self.agent.waits.timer.take()
        {
            self.loop_handle.remove(token);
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
                    Decision::Done(settled) => {
                        let settle_us = now.saturating_duration_since(settle.started).as_micros() as u64;
                        let reply = self.finish_settled_shot(settle, settled, settle_us);
                        replies.push((wait.client_id, wait.message_type, reply));
                    }
                    Decision::Until(_) => remaining.push(wait),
                },
                WaitKind::Window(win_wait) => {
                    if let Some(window) = self.find_matching_window(&win_wait.matcher) {
                        let waited_ms = now.saturating_duration_since(win_wait.started).as_millis() as u64;
                        replies.push((
                            wait.client_id,
                            wait.message_type,
                            json!({ "success": true, "window": window, "waited_ms": waited_ms }),
                        ));
                    } else if now >= win_wait.deadline {
                        replies.push((
                            wait.client_id,
                            wait.message_type,
                            window_timeout_reply(&win_wait.matcher, win_wait.timeout_s),
                        ));
                    } else {
                        remaining.push(wait);
                    }
                }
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
            }
        }
        self.agent.waits.pending = remaining;
        for (client_id, message_type, reply) in replies {
            self.reply_ipc(client_id, message_type, &reply);
        }
        self.arm_agent_wait_timer();
    }

    fn arm_agent_wait_timer(&mut self) {
        let now = Instant::now();
        let next = self
            .agent
            .waits
            .pending
            .iter()
            .map(|wait| match &wait.kind {
                WaitKind::Settle(settle) => match self.evaluate_settle(settle, now) {
                    Decision::Until(at) => at,
                    Decision::Done(_) => now,
                },
                WaitKind::Window(win_wait) => win_wait.deadline,
                WaitKind::Change(chg) => chg.deadline,
            })
            .min();
        let Some(due) = next else {
            if let Some((token, _)) = self.agent.waits.timer.take() {
                self.loop_handle.remove(token);
            }
            return;
        };
        if let Some((token, at)) = self.agent.waits.timer.take() {
            if at <= due {
                self.agent.waits.timer = Some((token, at));
                return;
            }
            self.loop_handle.remove(token);
        }
        let timer = Timer::from_deadline(due);
        if let Ok(token) = self.loop_handle.insert_source(timer, |_, _, state| {
            state.agent.waits.timer = None;
            state.poll_agent_waits();
            TimeoutAction::Drop
        }) {
            self.agent.waits.timer = Some((token, due));
        }
    }
}

fn settle_decision(
    now: Instant,
    deadline: Instant,
    busy: bool,
    ping_pending: bool,
    changed: Instant,
    action_at: Option<Instant>,
    pong_at: Option<Instant>,
) -> Decision {
    if now >= deadline {
        return Decision::Done(false);
    }
    if busy || ping_pending {
        return Decision::Until(deadline);
    }
    let mut until = changed + QUIET_AFTER_FRAME;
    if let Some(at) = action_at {
        until = until.max(at + ACTION_WINDOW);
    }
    if let Some(at) = pong_at {
        until = until.max(at + QUIET_AFTER_FRAME);
    }
    let until = until.min(deadline);
    if now < until { Decision::Until(until) } else { Decision::Done(true) }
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
        assert!(m.matches(Some("Save As"), Some("gtk"), false));
        assert!(!m.matches(Some("Save As…"), Some("gtk"), false));

        let m = WindowMatcher::parse(&json!({ "title": "^Save", "app_id": "mouse", "regex": true, "focused": true }), "wait_for_window", true).unwrap();
        assert!(m.matches(Some("Save As"), Some("org.xfce.mousepad"), true));
        assert!(!m.matches(Some("Save As"), Some("org.xfce.mousepad"), false));
        assert!(!m.matches(Some("Open"), Some("org.xfce.mousepad"), true));

        assert_eq!(WindowMatcher::parse(&json!({}), "wait_for_window", true).err().unwrap().code, "invalid_params");
        assert_eq!(
            WindowMatcher::parse(&json!({ "title": "[unclosed", "regex": true }), "wait_for_window", true).err().unwrap().code,
            "invalid_params"
        );
    }

    #[test]
    fn settle_keeps_action_window_after_minor_frame_and_waits_after_late_pong() {
        let t0 = Instant::now();
        let deadline = t0 + STILL_AT_MOST;
        let ms = |n| t0 + Duration::from_millis(n);

        // Idle screen: already past QUIET_AFTER_FRAME and no recent action -> immediate Done(true).
        assert!(matches!(settle_decision(ms(500), deadline, false, false, t0, None, None), Decision::Done(true)));

        // Fast minor frame at +15ms after action at t0 does NOT end ACTION_WINDOW early.
        match settle_decision(ms(100), deadline, false, false, ms(15), Some(t0), Some(ms(2))) {
            Decision::Until(at) => assert_eq!(at, t0 + ACTION_WINDOW),
            Decision::Done(_) => panic!("settled too early after minor frame"),
        }

        // Real reaction frame at +210ms extends quiet until +210 + QUIET_AFTER_FRAME.
        match settle_decision(ms(260), deadline, false, false, ms(210), Some(t0), Some(ms(2))) {
            Decision::Until(at) => assert_eq!(at, ms(210) + QUIET_AFTER_FRAME),
            Decision::Done(_) => panic!("did not wait QUIET_AFTER_FRAME after late frame"),
        }
        assert!(matches!(
            settle_decision(ms(210) + QUIET_AFTER_FRAME, deadline, false, false, ms(210), Some(t0), Some(ms(2))),
            Decision::Done(true)
        ));

        // Busy client answers pong late at +300ms (past ACTION_WINDOW): still waits QUIET_AFTER_FRAME after pong.
        match settle_decision(ms(300), deadline, false, false, t0, Some(t0), Some(ms(300))) {
            Decision::Until(at) => assert_eq!(at, ms(300) + QUIET_AFTER_FRAME),
            Decision::Done(_) => panic!("returned immediately on late pong"),
        }
        assert!(matches!(
            settle_decision(ms(300) + QUIET_AFTER_FRAME, deadline, false, false, t0, Some(t0), Some(ms(300))),
            Decision::Done(true)
        ));

        // Timeout returns Done(false).
        assert!(matches!(settle_decision(deadline, deadline, true, false, deadline, Some(t0), None), Decision::Done(false)));
    }
}
