//! Capturing local keyboard and pointer input at monitor edges through
//! `org.freedesktop.impl.portal.InputCapture` (version 2), for KVM-sharing apps like Input Leap / Deskflow.
//!
//! Apps create a session (`CreateSession2`), ask for user consent (`Start`), query monitor `Zones`, install
//! `PointerBarriers` on external monitor edges, connect to EIS (`ConnectToEIS`), and `Enable` capture. When the
//! pointer crosses an armed barrier, local input is redirected over EIS until the app calls `Release` or `Disable`,
//! the user presses `Super+Escape`, clicks `[Stop]`, runs `ri3-msg -t input-capture`, or locks the screen.

pub mod barriers;
pub mod portal;

use std::collections::HashSet;
use std::time::Instant;

use serde_json::{Value, json};
use smithay::backend::input::InputTime;
use smithay::input::pointer::AxisFrame;
use smithay::utils::{Logical, Point};

use self::barriers::{Barrier, RawBarrier, Zone, crossed_barrier, validate_barrier};
use self::portal::{InputCaptureRequest, SUPPORTED_CAPABILITIES, Signal, StartOutcome, StartRequest};
use crate::eis::{DEV_KEYBOARD, DEV_POINTER, EisRole};
use crate::portal::ToPortal;
use crate::portal_grants::GrantKind;
use crate::prompt::consent::Consent;
use crate::prompt::{Action, Question, View};
use crate::remote_desktop::describe_devices;
use crate::state::Ri3;

const MAX_SESSIONS_PER_APP: usize = 8;
const MAX_SESSIONS_TOTAL: usize = 32;
const MAX_BARRIERS_PER_SESSION: usize = 64;

pub struct CaptureSession {
    pub id: u64,
    pub session: String,
    pub app_id: String,
    pub started: bool,
    pub capabilities: u32,
    pub enabled: bool,
    pub barriers: Vec<Barrier>,
    /// Persistent grant backing this session, if remembered or restored (revoked when the user stops the session).
    pub grant_id: Option<String>,
}

pub struct ActiveCapture {
    pub session: String,
    pub activation_id: u32,
}

pub struct InputCapture {
    pub sessions: Vec<CaptureSession>,
    pub active: Option<ActiveCapture>,
    zones: Vec<Zone>,
    zone_set: u32,
    next_id: u64,
    next_activation_id: u32,
}

impl Default for InputCapture {
    fn default() -> InputCapture {
        InputCapture {
            sessions: Vec::new(),
            active: None,
            zones: Vec::new(),
            zone_set: 1,
            next_id: 0,
            next_activation_id: 0,
        }
    }
}

impl InputCapture {
    pub fn is_capturing(&self) -> bool {
        self.active.is_some()
    }

    pub fn has_enabled(&self) -> bool {
        self.sessions.iter().any(|s| s.started && s.enabled)
    }

    pub fn active_session(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.session.as_str())
    }
}

impl Ri3 {
    /// Whether `cap` (`DEV_KEYBOARD` or `DEV_POINTER`) is currently captured by an active InputCapture session
    /// whose EIS receiver actually has a live, bound virtual device for that capability.
    pub fn is_capturing_capability(&self, cap: u32) -> bool {
        let Some(active) = &self.input_capture.active else { return false };
        let granted = self
            .input_capture
            .sessions
            .iter()
            .find(|s| s.session == active.session)
            .map_or(0, |s| s.capabilities);
        (granted & self.eis.ready_receiver_capabilities(&active.session) & cap) != 0
    }

    /// Whether any local button, key, modifier, drag, consumed/armed `--release` button, or global shortcut
    /// is currently held down (barrier activation waits until all local inputs are released).
    pub fn has_held_local_input(&self) -> bool {
        self.mouse.has_held_buttons()
            || self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
            || self.seat.get_keyboard().is_some_and(|k| !k.pressed_keys().is_empty())
            || self.local_mods.any_held()
            || self.app_shortcuts.has_held()
    }
    pub fn input_capture_request(&mut self, request: InputCaptureRequest) {
        match request {
            InputCaptureRequest::Create { session, app_id, reply } => {
                let per_app = self
                    .input_capture
                    .sessions
                    .iter()
                    .filter(|s| s.session != session && s.app_id == app_id)
                    .count();
                let total = self.input_capture.sessions.iter().filter(|s| s.session != session).count();
                if total >= MAX_SESSIONS_TOTAL || per_app >= MAX_SESSIONS_PER_APP {
                    tracing::warn!(app = %app_id, total, per_app, "input capture session limit reached");
                    let _ = reply.send(false);
                    return;
                }
                self.input_capture.next_id += 1;
                let id = self.input_capture.next_id;
                self.input_capture.sessions.retain(|s| s.session != session);
                self.input_capture.sessions.push(CaptureSession {
                    id,
                    session,
                    app_id,
                    started: false,
                    capabilities: 0,
                    enabled: false,
                    barriers: Vec::new(),
                    grant_id: None,
                });
                let _ = reply.send(true);
            }
            InputCaptureRequest::Start(req) => self.input_capture_start(req),
            InputCaptureRequest::GetZones { session, reply } => {
                let ok = self.input_capture.sessions.iter().any(|s| s.session == session && s.started);
                if !ok {
                    let _ = reply.send(None);
                    return;
                }
                self.refresh_capture_zones(false);
                let zones: Vec<(u32, u32, i32, i32)> = self.input_capture.zones.iter().map(|z| z.to_tuple()).collect();
                let _ = reply.send(Some((zones, self.input_capture.zone_set)));
            }
            InputCaptureRequest::SetPointerBarriers { session, barriers, zone_set, reply } => {
                let failed = self.set_pointer_barriers(&session, barriers, zone_set);
                let _ = reply.send(failed);
            }
            InputCaptureRequest::Enable { session, reply } => {
                let ok = self.enable_input_capture(&session);
                let _ = reply.send(ok);
            }
            InputCaptureRequest::Disable { session, reply } => {
                let ok = self.disable_input_capture(&session, false);
                let _ = reply.send(ok);
            }
            InputCaptureRequest::Release { session, activation_id, cursor_position, reply } => {
                let ok = self.release_input_capture_by_client(&session, activation_id, cursor_position);
                let _ = reply.send(ok);
            }
            InputCaptureRequest::ConnectToEis { session, reply } => {
                let result = match self.input_capture.sessions.iter().find(|s| s.session == session && s.started) {
                    Some(s) => self.eis_connect(EisRole::Receiver {
                        session: s.session.clone(),
                        capabilities: s.capabilities,
                    }),
                    None => Err("input capture session is not started".into()),
                };
                let _ = reply.send(result);
            }
        }
    }

    fn input_capture_start(&mut self, request: StartRequest) {
        tracing::info!(
            session = %request.session,
            app = %request.app_id,
            capabilities = request.capabilities,
            "input capture requested"
        );
        if self.lock.locked {
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        let exists = self.input_capture.sessions.iter().any(|s| s.session == request.session && !s.started);
        if !exists {
            let _ = request.reply.send(StartOutcome::Failed("session does not exist or is already started".into()));
            return;
        }
        let requested = request.capabilities & SUPPORTED_CAPABILITIES;
        if requested == 0 {
            let _ = request.reply.send(StartOutcome::Failed("no supported capabilities requested".into()));
            return;
        }
        let verified_id = request.restore.as_deref().and_then(|data| {
            self.portal_grants
                .verify(GrantKind::InputCapture, &request.app_id, requested, data)
                .map(|g| g.id.clone())
        });
        if let Some(grant_id) = verified_id {
            tracing::info!(session = %request.session, grant = %grant_id, "input capture restored without asking");
            self.allow_input_capture(request, true, Some(grant_id));
            return;
        }
        self.ask(Question::InputCapture(request));
    }

    pub fn input_capture_consent(&self, request: &StartRequest) -> Consent {
        let app = if request.app_id.is_empty() { "An app" } else { &request.app_id };
        let title = format!("{app} wants to capture your keyboard and mouse at screen edges");
        let detail = format!("Capabilities: {}", describe_devices(request.capabilities & SUPPORTED_CAPABILITIES, false));
        let warning = "Moving past a screen edge sends input to this app. Press Super+Escape to take it back.".into();
        let output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        Consent::new(title, detail, warning, request.persist_mode != 0, output, Instant::now())
    }

    pub fn allow_input_capture(&mut self, request: StartRequest, remember: bool, restored_grant: Option<String>) {
        if self.lock.locked {
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        let capabilities = request.capabilities & SUPPORTED_CAPABILITIES;
        if !self.input_capture.sessions.iter().any(|s| s.session == request.session) {
            let _ = request.reply.send(StartOutcome::Failed("session closed".into()));
            return;
        }
        let mut persist_mode = if remember { request.persist_mode } else { 0 };
        let (grant_id, restore) = if let Some(existing_id) = restored_grant {
            let signed = if persist_mode != 0 {
                self.portal_grants
                    .list(GrantKind::InputCapture)
                    .into_iter()
                    .find(|g| g.id == existing_id)
                    .map(|g| self.portal_grants.resign(g))
            } else {
                None
            };
            (Some(existing_id), signed)
        } else if persist_mode != 0 {
            match self.portal_grants.issue(GrantKind::InputCapture, &request.app_id, capabilities, None) {
                Ok((id, signed)) => (Some(id), Some(signed)),
                Err(err) => {
                    tracing::error!(app = %request.app_id, %err, "failed to persist input capture grant; granting once only");
                    persist_mode = 0;
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        if let Some(entry) = self.input_capture.sessions.iter_mut().find(|s| s.session == request.session) {
            entry.started = true;
            entry.capabilities = capabilities;
            entry.grant_id = grant_id;
        }
        self.refresh_capture_zones(false);
        tracing::info!(session = %request.session, capabilities, "input capture session started");
        if request.reply.send(StartOutcome::Started { capabilities, persist_mode, restore }).is_err() {
            self.close_input_capture(&request.session);
        }
    }

    fn set_pointer_barriers(&mut self, session: &str, raw_barriers: Vec<RawBarrier>, zone_set: u32) -> Option<Vec<u32>> {
        if !self.input_capture.sessions.iter().any(|s| s.session == session && s.started) {
            return None;
        }
        // Per spec: setting pointer barriers suspends the session until Enable() is called again.
        if self.input_capture.active_session() == Some(session) {
            self.deactivate_input_capture(true);
        }
        self.refresh_capture_zones(false);
        let zones = self.input_capture.zones.clone();
        let current_set = self.input_capture.zone_set;

        let mut accepted = Vec::new();
        let mut failed = Vec::new();
        let mut seen = HashSet::new();
        for raw in raw_barriers {
            if zone_set != current_set || !seen.insert(raw.id) || accepted.len() >= MAX_BARRIERS_PER_SESSION {
                if raw.id != 0 {
                    failed.push(raw.id);
                }
                continue;
            }
            match validate_barrier(raw, &zones) {
                Some(barrier) => accepted.push(barrier),
                None if raw.id != 0 => failed.push(raw.id),
                None => {}
            }
        }
        if let Some(s) = self.input_capture.sessions.iter_mut().find(|s| s.session == session) {
            s.enabled = false;
            s.barriers = accepted;
        }
        self.needs_redraw = true;
        Some(failed)
    }

    fn enable_input_capture(&mut self, session: &str) -> bool {
        let Some(s) = self.input_capture.sessions.iter_mut().find(|s| s.session == session && s.started) else {
            return false;
        };
        if !self.eis.has_ready_receiver(session) {
            tracing::debug!(session, "InputCapture.Enable called before EIS receiver bound devices");
        }
        s.enabled = true;
        self.needs_redraw = true;
        true
    }

    fn disable_input_capture(&mut self, session: &str, notify_signal: bool) -> bool {
        if !self.input_capture.sessions.iter().any(|s| s.session == session && s.started) {
            return false;
        }
        if self.input_capture.active_session() == Some(session) {
            self.deactivate_input_capture(true);
        }
        if let Some(s) = self.input_capture.sessions.iter_mut().find(|s| s.session == session) {
            s.enabled = false;
        }
        if notify_signal {
            self.tell_portal(ToPortal::InputCapture(Signal::Disabled { session: session.to_string() }));
        }
        self.needs_redraw = true;
        true
    }

    fn release_input_capture_by_client(
        &mut self,
        session: &str,
        activation_id: Option<u32>,
        cursor_position: Option<(f64, f64)>,
    ) -> bool {
        if !self.input_capture.sessions.iter().any(|s| s.session == session && s.started) {
            return false;
        }
        let matches = self
            .input_capture
            .active
            .as_ref()
            .is_some_and(|a| a.session == session && activation_id.is_none_or(|id| id == a.activation_id));
        if matches {
            // Spec: client-initiated Release does not emit Deactivated.
            self.deactivate_input_capture(false);
            if let Some((x, y)) = cursor_position
                && x.is_finite()
                && y.is_finite()
                && !self.lock.locked
            {
                let pos: Point<f64, Logical> = (x, y).into();
                if self.input_capture.zones.iter().any(|z| z.contains_point(pos)) {
                    let current = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
                    let clamped = self.clamp_to_outputs(current, pos);
                    self.pointer_motion_to(clamped, InputTime::now());
                }
            }
        }
        true
    }

    /// Releases ongoing capture (e.g. `Super+Escape`, lock screen, output change, or IPC `release`).
    pub fn deactivate_input_capture(&mut self, emit_signal: bool) {
        let Some(active) = self.input_capture.active.take() else { return };
        self.eis_stop_emulating(&active.session);
        // Restore local keyboard/pointer focus that was taken away while capturing.
        self.update_keyboard_focus();
        self.refresh_pointer_focus();
        if emit_signal {
            let pos = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
            self.tell_portal(ToPortal::InputCapture(Signal::Deactivated {
                session: active.session,
                activation_id: active.activation_id,
                cursor_position: (pos.x, pos.y),
            }));
        }
        self.needs_redraw = true;
    }

    /// Checks whether a relative pointer move `from -> to` crosses any armed InputCapture barrier.
    /// Returns `true` if capture activated and took the event.
    pub fn input_capture_check_barrier(&mut self, from: Point<f64, Logical>, to: Point<f64, Logical>) -> bool {
        if self.lock.locked || self.prompts.is_open() || self.input_capture.is_capturing() || self.has_held_local_input() {
            return false;
        }
        let hit = self.input_capture.sessions.iter().find_map(|s| {
            if !s.started || !s.enabled || (s.capabilities & self.eis.ready_receiver_capabilities(&s.session)) == 0 {
                return None;
            }
            let barrier_id = crossed_barrier(&s.barriers, from, to)?;
            Some((s.session.clone(), barrier_id))
        });
        let Some((session, barrier_id)) = hit else { return false };

        self.input_capture.next_activation_id = self.input_capture.next_activation_id.wrapping_add(1).max(1);
        let activation_id = self.input_capture.next_activation_id;
        tracing::info!(session = %session, barrier_id, activation_id, "input capture activated");
        self.input_capture.active = Some(ActiveCapture { session: session.clone(), activation_id });
        // Send wl_keyboard.leave / wl_pointer.leave to local windows so held keys stop repeating locally.
        self.update_keyboard_focus();
        self.refresh_pointer_focus();
        let mods = self.serialized_modifiers();
        self.eis_start_emulating(&session, activation_id, mods);
        self.tell_portal(ToPortal::InputCapture(Signal::Activated {
            session,
            activation_id,
            cursor_position: (to.x, to.y),
            barrier_id,
        }));
        self.needs_redraw = true;
        true
    }

    pub fn serialized_modifiers(&self) -> (u32, u32, u32, u32) {
        self.seat.get_keyboard().map_or((0, 0, 0, 0), |k| {
            let m = k.modifier_state().serialized;
            (m.depressed, m.latched, m.locked, m.layout_effective)
        })
    }

    /// Forwards a captured keyboard event to the active InputCapture session.
    pub fn input_capture_forward_key(&mut self, evdev_key: u32, pressed: bool) {
        let Some(session) = self.input_capture.active_session().map(str::to_string) else { return };
        let allowed = self
            .input_capture
            .sessions
            .iter()
            .any(|s| s.session == session && (s.capabilities & DEV_KEYBOARD) != 0);
        if allowed {
            let mods = self.serialized_modifiers();
            self.eis_send_key(&session, evdev_key, pressed, mods);
        }
    }

    /// Forwards a captured relative pointer motion to the active InputCapture session.
    pub fn input_capture_forward_motion(&mut self, dx: f64, dy: f64) {
        let Some(session) = self.input_capture.active_session().map(str::to_string) else { return };
        let allowed = self
            .input_capture
            .sessions
            .iter()
            .any(|s| s.session == session && (s.capabilities & DEV_POINTER) != 0);
        if allowed {
            self.eis_send_motion_relative(&session, dx, dy);
        }
    }

    /// Forwards a captured pointer button to the active InputCapture session.
    pub fn input_capture_forward_button(&mut self, button: u32, pressed: bool) {
        let Some(session) = self.input_capture.active_session().map(str::to_string) else { return };
        let allowed = self
            .input_capture
            .sessions
            .iter()
            .any(|s| s.session == session && (s.capabilities & DEV_POINTER) != 0);
        if allowed {
            self.eis_send_button(&session, button, pressed);
        }
    }

    /// Forwards a captured scroll frame to the active InputCapture session.
    pub fn input_capture_forward_axis(&mut self, frame: &AxisFrame) {
        let Some(session) = self.input_capture.active_session().map(str::to_string) else { return };
        let allowed = self
            .input_capture
            .sessions
            .iter()
            .any(|s| s.session == session && (s.capabilities & DEV_POINTER) != 0);
        if allowed {
            self.eis_send_scroll(&session, frame);
        }
    }

    /// Recomputes monitor zones; if they changed and `notify` is true, deactivates capture and emits `ZonesChanged`.
    pub fn refresh_capture_zones(&mut self, notify: bool) {
        let zones: Vec<Zone> = self
            .space
            .outputs()
            .filter_map(|o| {
                let geo = self.space.output_geometry(o)?;
                Some(Zone {
                    width: geo.size.w.max(0) as u32,
                    height: geo.size.h.max(0) as u32,
                    x: geo.loc.x,
                    y: geo.loc.y,
                })
            })
            .collect();
        if zones == self.input_capture.zones {
            return;
        }
        self.input_capture.zones = zones;
        self.input_capture.zone_set = self.input_capture.zone_set.wrapping_add(1).max(1);
        if notify {
            if self.input_capture.is_capturing() {
                self.deactivate_input_capture(true);
            }
            let started: Vec<String> = self
                .input_capture
                .sessions
                .iter_mut()
                .filter(|s| s.started)
                .map(|s| {
                    s.enabled = false;
                    s.barriers.clear();
                    s.session.clone()
                })
                .collect();
            for session in started {
                self.tell_portal(ToPortal::InputCapture(Signal::ZonesChanged { session }));
            }
            self.needs_redraw = true;
        }
    }

    /// Called when the app closes its InputCapture session via D-Bus.
    pub fn close_input_capture(&mut self, session: &str) {
        if let Some(id) = self.input_capture.sessions.iter().find(|s| s.session == session).map(|s| s.id) {
            self.end_input_capture_by_id(id, None, false);
        }
    }

    pub fn end_all_input_capture(&mut self, reason: &str, revoke_grants: bool) -> Option<String> {
        let ids: Vec<u64> = self.input_capture.sessions.iter().map(|s| s.id).collect();
        let mut first_err = None;
        for id in ids {
            if let Some(err) = self.end_input_capture_by_id(id, Some(reason), revoke_grants)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        first_err
    }

    /// Stops an InputCapture session. With `Some(reason)`, emits `Deactivated` (if active), `Disabled`, and `Closed`.
    /// When `revoke_grant` is true (user clicked Stop or ran IPC stop), revokes its saved grant.
    /// Always stops the session and revokes in memory; returns `Some(err)` if writing the revocation to disk failed.
    pub fn end_input_capture_by_id(&mut self, id: u64, reason: Option<&str>, revoke_grant: bool) -> Option<String> {
        let pos = self.input_capture.sessions.iter().position(|s| s.id == id)?;
        let session = self.input_capture.sessions.remove(pos);
        tracing::info!(id, session = %session.session, reason = reason.unwrap_or("closed by app"), revoke_grant, "input capture ended");
        let mut revoke_err = None;
        if revoke_grant && let Some(grant_id) = &session.grant_id {
            match self.portal_grants.revoke_by_id(grant_id) {
                Ok(true) => {
                    tracing::info!(grant = %grant_id, app = %session.app_id, "revoked remembered input capture grant");
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::error!(grant = %grant_id, app = %session.app_id, %err, "input capture grant revoked in memory only");
                    revoke_err = Some(err);
                }
            }
        }
        if self.input_capture.active_session() == Some(session.session.as_str()) {
            self.deactivate_input_capture(reason.is_some());
        }
        self.eis_disconnect_session(&session.session);
        if reason.is_some() {
            if session.started {
                self.tell_portal(ToPortal::InputCapture(Signal::Disabled { session: session.session.clone() }));
            }
            self.tell_portal(ToPortal::SessionClosed(session.session));
        }
        self.needs_redraw = true;
        revoke_err
    }

    // ----- IPC: `ri3-msg -t input-capture` -----

    pub fn handle_input_capture_ipc(&mut self, payload: &[u8]) -> Value {
        let request: Value = if payload.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            match serde_json::from_slice(payload) {
                Ok(v) => v,
                Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
            }
        };
        match request["action"].as_str().unwrap_or("status") {
            "status" => self.input_capture_status(),
            "allow" => {
                let Some((Question::InputCapture(_), View::Consent(consent))) = self.prompts.open() else {
                    return json!({ "success": false, "error": "no input capture request is waiting for consent" });
                };
                let remember = request["remember"].as_bool().unwrap_or(false);
                if remember && !consent.allow_persist {
                    return json!({ "success": false, "error": "this request did not ask to persist permissions" });
                }
                self.prompt_action(if remember { Action::AllowPersist } else { Action::Allow });
                json!({ "success": true })
            }
            "deny" | "cancel" => {
                if !matches!(self.prompts.open(), Some((Question::InputCapture(_), _))) {
                    return json!({ "success": false, "error": "no input capture prompt is open" });
                }
                self.prompt_action(Action::Cancel);
                json!({ "success": true })
            }
            "release" => {
                self.deactivate_input_capture(true);
                json!({ "success": true })
            }
            "stop" => {
                if request["all"].as_bool() == Some(true) {
                    return match self.end_all_input_capture("stopped by the user", true) {
                        None => json!({ "success": true }),
                        Some(err) => json!({ "success": false, "stopped": true, "revocation_persisted": false, "error": err }),
                    };
                }
                let id = request["id"].as_u64().or_else(|| {
                    let path = request["session"].as_str()?;
                    self.input_capture.sessions.iter().find(|s| s.session == path).map(|s| s.id)
                });
                let Some(id) = id else {
                    return json!({ "success": false, "error": "specify \"id\", \"session\", or \"all\": true" });
                };
                if !self.input_capture.sessions.iter().any(|s| s.id == id) {
                    return json!({ "success": false, "error": "no such session" });
                }
                match self.end_input_capture_by_id(id, Some("stopped by the user"), true) {
                    None => json!({ "success": true }),
                    Some(err) => json!({ "success": false, "stopped": true, "revocation_persisted": false, "error": err }),
                }
            }
            "revoke" => {
                if request["all"].as_bool() == Some(true) {
                    return match self.portal_grants.revoke_all(GrantKind::InputCapture) {
                        Ok(removed) => json!({ "success": true, "revoked": removed }),
                        Err(err) => json!({ "success": false, "revoked_in_memory": true, "error": err }),
                    };
                }
                if let Some(id) = request["id"].as_str() {
                    return match self.portal_grants.revoke_by_id(id) {
                        Ok(true) => json!({ "success": true, "revoked": 1 }),
                        Ok(false) => json!({ "success": false, "error": "no such grant" }),
                        Err(err) => json!({ "success": false, "revoked_in_memory": true, "error": err }),
                    };
                }
                if let Some(app_id) = request["app_id"].as_str() {
                    return match self.portal_grants.revoke_by_app(GrantKind::InputCapture, app_id) {
                        Ok(removed) => json!({ "success": true, "revoked": removed }),
                        Err(err) => json!({ "success": false, "revoked_in_memory": true, "error": err }),
                    };
                }
                json!({ "success": false, "error": "specify \"id\", \"app_id\", or \"all\": true" })
            }
            other => json!({ "success": false, "error": format!("unknown action {other:?}") }),
        }
    }

    fn input_capture_status(&self) -> Value {
        let prompt = match self.prompts.open() {
            Some((Question::InputCapture(req), View::Consent(consent))) => {
                let mut v = consent.to_json();
                v["kind"] = json!("consent");
                v["session"] = json!(req.session);
                v["app_id"] = json!(req.app_id);
                v["capabilities"] = json!(req.capabilities);
                v
            }
            _ => Value::Null,
        };
        let active_session = self.input_capture.active_session();
        let sessions: Vec<Value> = self
            .input_capture
            .sessions
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "session": s.session,
                    "app_id": s.app_id,
                    "started": s.started,
                    "capabilities": s.capabilities,
                    "enabled": s.enabled,
                    "capturing": active_session == Some(s.session.as_str()),
                    "barriers": s.barriers.iter().map(|b| b.id).collect::<Vec<_>>(),
                    "grant_id": s.grant_id,
                    "eis": self.eis.has_session(&s.session),
                })
            })
            .collect();
        let grants: Vec<Value> = self.portal_grants.list(GrantKind::InputCapture).into_iter().map(|g| g.to_json()).collect();
        json!({
            "success": true,
            "portal": self.portal.is_some(),
            "zone_set": self.input_capture.zone_set,
            "capturing": self.input_capture.is_capturing(),
            "prompt": prompt,
            "sessions": sessions,
            "grants": grants,
        })
    }
}
