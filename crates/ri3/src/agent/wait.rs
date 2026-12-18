//! Asynchronous waits for agent requests (settling after actions, waiting for windows or screen changes).
//!
//! Nothing here blocks the compositor: a request that cannot be answered at once is stored here, woken by the
//! event it waits for (a rendered frame, a client pong, a window change) or a single calloop timer, and replied to
//! over its IPC connection once ready.

use std::time::{Duration, Instant};

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::shell::xdg::ShellClient;

use crate::state::Ri3;

/// How long settling waits for at least one frame after a mutating action when the client draws nothing.
pub const REACT_WAIT: Duration = Duration::from_millis(150);
/// How long the picture must stay still after the last rendered frame before settling finishes.
pub const QUIET_AFTER_FRAME: Duration = Duration::from_millis(50);
/// Maximum time settling waits (e.g. during continuous animations or an unresponsive client).
pub const STILL_AT_MOST: Duration = Duration::from_secs(2);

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
}

struct SettleWait {
    started: Instant,
    deadline: Instant,
    /// `(action_at, frame_seq_at_action)` if we still need to see a frame after a recent action.
    action: Option<(Instant, u64)>,
    /// Wayland shell client pinged to ensure it has processed the action before declaring "nothing new".
    ping: Option<ShellClient>,
    shot: ShotKind,
}

enum Decision {
    Done(bool),
    Until(Instant),
}

impl Ri3 {
    /// Starts a settled `screenshot` or `zoom` request. Returns `Some(reply)` immediately if already settled,
    /// or `None` once queued for an asynchronous reply.
    pub(super) fn start_settled_shot(
        &mut self,
        client_id: u64,
        message_type: u32,
        shot: ShotKind,
    ) -> Option<serde_json::Value> {
        let now = Instant::now();
        let action = self.agent.last_action.filter(|&(at, seq)| {
            self.agent.frame_seq <= seq && now.saturating_duration_since(at) < REACT_WAIT
        });
        let mut wait = SettleWait {
            started: now,
            deadline: now + STILL_AT_MOST,
            action,
            ping: None,
            shot,
        };
        if let Decision::Done(settled) = self.evaluate_settle(&wait, now) {
            return Some(self.finish_settled_shot(&wait, settled, 0));
        }
        // Ask the focused Wayland client to acknowledge events already sent before we decide nothing changed.
        if wait.action.is_some()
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
        let con = self.tree.focused(&ri3_tree::Owner::User)?;
        let id = self.tree.get(con).window.as_ref()?.id?;
        let window = self.windows.get(id)?;
        Some(window.toplevel()?.client())
    }

    fn evaluate_settle(&self, wait: &SettleWait, now: Instant) -> Decision {
        if now >= wait.deadline {
            return Decision::Done(false);
        }
        if self.agent.typing.pending() > 0
            || self.layouts.holds_frames()
            || self.needs_redraw
            || !self.damaged_outputs.is_empty()
            || self.frame_clock.is_scheduled()
        {
            return Decision::Until(wait.deadline);
        }
        if let Some((action_at, base_frame)) = wait.action
            && self.agent.frame_seq <= base_frame
        {
            if wait.ping.is_some() {
                return Decision::Until(wait.deadline);
            }
            let react_until = (action_at + REACT_WAIT).min(wait.deadline);
            if now < react_until {
                return Decision::Until(react_until);
            }
            return Decision::Done(true);
        }
        let quiet_until = (self.agent.changed + QUIET_AFTER_FRAME).min(wait.deadline);
        if now < quiet_until {
            return Decision::Until(quiet_until);
        }
        Decision::Done(true)
    }

    fn finish_settled_shot(&mut self, wait: &SettleWait, settled: bool, settle_us: u64) -> serde_json::Value {
        let mut reply = match wait.shot {
            ShotKind::Screenshot { scale } => self.agent_screenshot(scale),
            ShotKind::Zoom(region) => self.agent_zoom(region),
        }
        .unwrap_or_else(super::Failure::reply);
        if reply["success"] == true {
            reply["settled"] = serde_json::json!(settled);
            if let Some(timings) = reply.get_mut("_timings").and_then(serde_json::Value::as_object_mut) {
                timings.insert("settle_us".into(), serde_json::json!(settle_us));
            }
        }
        reply
    }

    /// Called when a Wayland shell client answered a ping (or disconnected).
    pub fn agent_client_pong(&mut self, client: &ShellClient) {
        let mut woke = false;
        for wait in &mut self.agent.waits.pending {
            let WaitKind::Settle(settle) = &mut wait.kind;
            if settle.ping.as_ref() == Some(client) {
                settle.ping = None;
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
        let mut remaining = Vec::with_capacity(self.agent.waits.pending.len());
        let mut ready = Vec::new();
        for wait in std::mem::take(&mut self.agent.waits.pending) {
            match &wait.kind {
                WaitKind::Settle(settle) => match self.evaluate_settle(settle, now) {
                    Decision::Done(settled) => ready.push((wait, settled)),
                    Decision::Until(_) => remaining.push(wait),
                },
            }
        }
        self.agent.waits.pending = remaining;
        for (wait, settled) in ready {
            let reply = match &wait.kind {
                WaitKind::Settle(settle) => {
                    let settle_us = now.saturating_duration_since(settle.started).as_micros() as u64;
                    self.finish_settled_shot(settle, settled, settle_us)
                }
            };
            self.reply_ipc(wait.client_id, wait.message_type, &reply);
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
