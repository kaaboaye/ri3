//! Remote control of the desktop through `org.freedesktop.impl.portal.RemoteDesktop` (version 2).
//!
//! Apps (RustDesk, GNOME Connections, wayvnc via portal, Chrome Remote Desktop) request keyboard, pointer and
//! touchscreen access, optionally paired with a `ScreenCast` PipeWire stream in the same session. Every new session
//! requires explicit user consent via [`crate::prompt::consent::Consent`] (with a 600 ms grace period); remembering
//! permission (`restore_token`) only happens if the user explicitly picks "Allow & remember".
//!
//! All injected input flows through the same entry points as real hardware and agent sessions
//! (`Ri3::handle_key`, `pointer_motion_*`, `pointer_button`, `pointer_axis`, `touch_*`), except that portal input is
//! strictly blocked while the session is locked or while an on-screen prompt is open, and cannot trigger VT switches,
//! `Ctrl+Alt+BackSpace`, or `Super+Escape`.

pub mod portal;

use std::rc::Rc;
use std::time::Instant;

use serde_json::{Value, json};
use smithay::backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState};
use smithay::input::keyboard::{Keycode, KeymapFileId, Keysym, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::utils::{Logical, Point};

use self::portal::{InputAction, RemoteDesktopRequest, StartOutcome, StartRequest};
use crate::agent::KeyTable;
use crate::eis::{DEV_KEYBOARD, DEV_POINTER, DEV_TOUCHSCREEN, EisRole, RawEisRegion};
use crate::portal::ToPortal;
use crate::portal_grants::GrantKind;
use crate::prompt::consent::Consent;
use crate::prompt::{Action, Question, View};
use crate::screencast::Picker;
use crate::screencast::portal::StreamInfo;
use crate::screencast::target::{self, Target};
use crate::state::Ri3;

/// XKB keycode for Left Shift (evdev 42 + 8).
const XKB_SHIFT_L: u32 = 50;
/// Caps on simultaneously held synthetic inputs per RemoteDesktop session (keeps `wl_keyboard.enter` bounded).
const MAX_HELD_KEYS: usize = 64;
const MAX_HELD_KEYSYMS: usize = 64;
const MAX_HELD_BUTTONS: usize = 32;
const MAX_HELD_TOUCHES: usize = 16;
/// Per-session token bucket for RemoteDesktop input events (releases bypass it so keys/buttons never stick).
const RATE_LIMIT_PER_SEC: f64 = 2000.0;
const RATE_LIMIT_BURST: f64 = 500.0;

struct RateLimiter {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    fn new(now: Instant) -> RateLimiter {
        RateLimiter { tokens: RATE_LIMIT_BURST, last: now }
    }

    fn allow(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * RATE_LIMIT_PER_SEC).min(RATE_LIMIT_BURST);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// A combined RemoteDesktop + ScreenCast request whose remote-control consent was approved and now waits for the user
/// to pick a monitor, window or group.
pub struct ApprovedCast {
    pub request: StartRequest,
    pub remember: bool,
    pub restored_grant: Option<String>,
}

/// An active, user-approved RemoteDesktop session.
pub struct RemoteSession {
    pub id: u64,
    pub session: String,
    pub app_id: String,
    pub devices: u32,
    /// Persistent grant backing this session, if remembered or restored (revoked when the user stops the session).
    pub grant_id: Option<String>,
    /// XKB keycodes pressed via `NotifyKeyboardKeycode` / EIS `KeyboardKey` and not yet released.
    held_keys: Vec<u32>,
    /// Keysyms pressed via `NotifyKeyboardKeysym` / EIS `TextKeysym`: `(keysym, xkb_code, pressed_shift)`.
    held_keysyms: Vec<(u32, u32, bool)>,
    /// Evdev buttons pressed and not yet released.
    held_buttons: Vec<u32>,
    /// Active touch slots.
    held_touches: Vec<u32>,
    /// True after a touch down/motion/up was accepted and before its `touch_frame` is sent.
    touch_frame_pending: bool,
    rate: RateLimiter,
}

#[derive(Default)]
pub struct RemoteDesktop {
    pub sessions: Vec<RemoteSession>,
    next_id: u64,
    /// True while ri3 is dispatching an input event injected by a RemoteDesktop portal session.
    pub injecting: bool,
    /// Cached keymap lookup table (invalidated automatically when `KeymapFileId` changes).
    cached_keymap: Option<(KeymapFileId, Rc<KeyTable>)>,
}

impl RemoteDesktop {
    pub fn is_active(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub fn has_session(&self, session: &str) -> bool {
        self.sessions.iter().any(|s| s.session == session)
    }
}

pub fn describe_devices(mask: u32, with_screen: bool) -> String {
    let mut parts = Vec::new();
    if mask & DEV_KEYBOARD != 0 {
        parts.push("Keyboard");
    }
    if mask & DEV_POINTER != 0 {
        parts.push("Pointer");
    }
    if mask & DEV_TOUCHSCREEN != 0 {
        parts.push("Touchscreen");
    }
    if with_screen {
        parts.push("Screen sharing");
    }
    if parts.is_empty() { "None".into() } else { parts.join(", ") }
}

fn effective_persist_mode(request: &StartRequest) -> u32 {
    request.devices.persist_mode.max(request.cast.as_ref().map_or(0, |c| c.persist_mode))
}

impl Ri3 {
    pub fn remote_desktop_request(&mut self, request: RemoteDesktopRequest) {
        match request {
            RemoteDesktopRequest::Start(req) => self.remote_desktop_start(req),
            RemoteDesktopRequest::Input { session, action } => self.remote_desktop_input(&session, action),
            RemoteDesktopRequest::ConnectToEis { session, reply } => {
                let result = match self.remote_desktop.sessions.iter().find(|s| s.session == session) {
                    Some(s) => self.eis_connect(EisRole::Sender { session: s.session.clone(), devices: s.devices }),
                    None => Err("remote desktop session is not started".into()),
                };
                let _ = reply.send(result);
            }
        }
    }

    fn remote_desktop_start(&mut self, request: StartRequest) {
        tracing::info!(
            session = %request.session,
            app = %request.app_id,
            devices = request.devices.types,
            has_cast = request.cast.is_some(),
            "remote desktop requested"
        );
        if self.lock.locked {
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        // Check HMAC-signed restore data only when previously saved by user choice and not revoked.
        let restore_str = request.devices.restore.as_deref().or_else(|| request.cast.as_ref().and_then(|c| c.restore.as_deref()));
        let verified = restore_str.and_then(|data| {
            self.portal_grants
                .verify(GrantKind::RemoteDesktop, &request.app_id, request.devices.types, data)
                .map(|g| (g.id.clone(), g.cast.clone()))
        });
        if let Some((grant_id, remembered_cast)) = verified {
            match (&request.cast, remembered_cast) {
                (None, _) => {
                    tracing::info!(session = %request.session, grant = %grant_id, "remote desktop restored without asking");
                    self.activate_remote_desktop(request, Vec::new(), true, None, Some(grant_id));
                    return;
                }
                (Some(_), Some(cast_data)) => {
                    if let Some(target) = target::restore_target(&self.tree, &cast_data, self.screencast.instance(), &self.output_infos()) {
                        tracing::info!(session = %request.session, grant = %grant_id, ?target, "remote desktop + cast restored without asking");
                        self.begin_remote_desktop_cast(
                            ApprovedCast { request, remember: true, restored_grant: Some(grant_id) },
                            target,
                        );
                        return;
                    }
                }
                (Some(_), None) => {}
            }
        }
        self.ask(Question::RemoteDesktop(request));
    }

    pub fn remote_desktop_consent(&self, request: &StartRequest) -> Consent {
        let app = if request.app_id.is_empty() { "An app" } else { &request.app_id };
        let title = if request.cast.is_some() {
            format!("{app} wants to view and control your desktop")
        } else {
            format!("{app} wants to control your desktop")
        };
        let detail = format!("Requested: {}", describe_devices(request.devices.types, request.cast.is_some()));
        let warning = "This lets the app type, click and move the mouse as you. Press Super+Escape to stop it.".into();
        let allow_persist = effective_persist_mode(request) != 0;
        let output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        Consent::new(title, detail, warning, allow_persist, output, Instant::now())
    }

    pub fn remote_desktop_cast_picker(&self, approved: &ApprovedCast) -> Option<Picker> {
        let cast = approved.request.cast.as_ref()?;
        let candidates = target::candidates(&self.tree, &self.output_infos(), cast.types);
        let list_output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        let app = if approved.request.app_id.is_empty() { "an app" } else { &approved.request.app_id };
        let title = format!("Share & control with {app}: press a key or click. Arrows and Enter work too, Escape cancels.");
        (!candidates.is_empty()).then(|| Picker::new(title, candidates, 0, list_output))
    }

    /// Called when the user approves the RemoteDesktop consent dialog.
    pub fn allow_remote_desktop(&mut self, request: StartRequest, remember: bool) {
        if self.lock.locked {
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        if request.cast.is_some() {
            self.ask(Question::RemoteDesktopCast(ApprovedCast { request, remember, restored_grant: None }));
        } else {
            self.activate_remote_desktop(request, Vec::new(), remember, None, None);
        }
    }

    /// Starts the PipeWire stream for a combined RemoteDesktop + ScreenCast session.
    pub fn begin_remote_desktop_cast(&mut self, approved: ApprovedCast, target: Target) {
        let Some(cast_opts) = approved.request.cast.clone() else {
            self.activate_remote_desktop(approved.request, Vec::new(), approved.remember, None, approved.restored_grant);
            return;
        };
        let cast_restore = approved
            .remember
            .then(|| target::restore_data(&self.tree, &target, self.screencast.instance()));
        let session = approved.request.session.clone();
        let app_id = approved.request.app_id.clone();
        self.create_cast_for_remote_desktop(session, app_id, cast_opts, target, approved, cast_restore);
    }

    /// Finalizes a RemoteDesktop session (standalone or once its PipeWire stream is ready).
    pub fn activate_remote_desktop(
        &mut self,
        request: StartRequest,
        streams: Vec<StreamInfo>,
        remember: bool,
        cast_restore: Option<String>,
        restored_grant: Option<String>,
    ) {
        if self.lock.locked {
            self.close_casts(&request.session);
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        let devices = request.devices.types & (DEV_KEYBOARD | DEV_POINTER | DEV_TOUCHSCREEN);
        let mut persist_mode = if remember { effective_persist_mode(&request) } else { 0 };
        let (grant_id, restore) = if let Some(existing_id) = restored_grant {
            let signed = if persist_mode != 0 {
                self.portal_grants
                    .list(GrantKind::RemoteDesktop)
                    .into_iter()
                    .find(|g| g.id == existing_id)
                    .map(|g| self.portal_grants.resign(g))
            } else {
                None
            };
            (Some(existing_id), signed)
        } else if persist_mode != 0 {
            match self.portal_grants.issue(GrantKind::RemoteDesktop, &request.app_id, devices, cast_restore) {
                Ok((id, signed)) => (Some(id), Some(signed)),
                Err(err) => {
                    tracing::error!(app = %request.app_id, %err, "failed to persist remote desktop grant; granting once only");
                    persist_mode = 0;
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        // If the same session handle calls Start again, release any held inputs and drop its old EIS socket first.
        if let Some(pos) = self.remote_desktop.sessions.iter().position(|s| s.session == request.session) {
            let old = self.remote_desktop.sessions.remove(pos);
            self.release_remote_session_inputs(old.held_keys, old.held_keysyms, old.held_buttons, old.held_touches);
            self.eis_disconnect_session(&old.session);
        }

        self.remote_desktop.next_id += 1;
        let id = self.remote_desktop.next_id;
        tracing::info!(id, session = %request.session, app = %request.app_id, devices, "remote desktop session active");
        self.remote_desktop.sessions.push(RemoteSession {
            id,
            session: request.session,
            app_id: request.app_id,
            devices,
            grant_id,
            held_keys: Vec::new(),
            held_keysyms: Vec::new(),
            held_buttons: Vec::new(),
            held_touches: Vec::new(),
            touch_frame_pending: false,
            rate: RateLimiter::new(Instant::now()),
        });
        self.sync_touch_capability();
        self.needs_redraw = true;
        if request.reply.send(StartOutcome::Started { devices, streams, persist_mode, restore }).is_err() {
            self.end_remote_desktop_by_id(id, None, false);
        }
    }

    /// Advertises `wl_touch` on the seat only while a RemoteDesktop session with touchscreen access is active,
    /// so browsers and apps do not assume a touchscreen is present during normal desktop use.
    pub fn sync_touch_capability(&mut self) {
        let needed = self.remote_desktop.sessions.iter().any(|s| (s.devices & DEV_TOUCHSCREEN) != 0);
        let has = self.seat.get_touch().is_some();
        if needed && !has {
            self.seat.add_touch();
        } else if !needed && has {
            self.seat.remove_touch();
        }
    }

    /// Called when the app closed its session via D-Bus.
    pub fn close_remote_desktop(&mut self, session: &str) {
        if let Some(id) = self.remote_desktop.sessions.iter().find(|s| s.session == session).map(|s| s.id) {
            self.end_remote_desktop_by_id(id, None, false);
        }
    }

    /// Stops all active RemoteDesktop sessions (e.g. `Super+Escape` or compositor exit).
    /// When `revoke_grants` is true (user-initiated stop), remembered grants backing those sessions are revoked.
    /// Returns an error description if stopping succeeded but durable grant revocation failed to write to disk.
    pub fn end_all_remote_desktop(&mut self, reason: &str, revoke_grants: bool) -> Option<String> {
        let ids: Vec<u64> = self.remote_desktop.sessions.iter().map(|s| s.id).collect();
        let mut first_err = None;
        for id in ids {
            if let Some(err) = self.end_remote_desktop_by_id(id, Some(reason), revoke_grants)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        first_err
    }

    /// Stops one RemoteDesktop session. With `Some(reason)`, notifies the app via `Session::Closed`.
    /// When `revoke_grant` is true (user clicked Stop, pressed Super+Escape, or ran IPC stop), revokes its saved grant.
    /// Always stops the session and revokes in memory; returns `Some(err)` if writing the revocation to disk failed.
    pub fn end_remote_desktop_by_id(&mut self, id: u64, reason: Option<&str>, revoke_grant: bool) -> Option<String> {
        let pos = self.remote_desktop.sessions.iter().position(|s| s.id == id)?;
        let session = self.remote_desktop.sessions.remove(pos);
        tracing::info!(id, session = %session.session, reason = reason.unwrap_or("closed by app"), revoke_grant, "remote desktop ended");
        let mut revoke_err = None;
        if revoke_grant && let Some(grant_id) = &session.grant_id {
            match self.portal_grants.revoke_by_id(grant_id) {
                Ok(true) => {
                    tracing::info!(grant = %grant_id, app = %session.app_id, "revoked remembered remote desktop grant");
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::error!(grant = %grant_id, app = %session.app_id, %err, "remote desktop grant revoked in memory only");
                    revoke_err = Some(err);
                }
            }
        }
        self.release_remote_session_inputs(session.held_keys, session.held_keysyms, session.held_buttons, session.held_touches);
        self.eis_disconnect_session(&session.session);
        self.close_casts(&session.session);
        self.sync_touch_capability();
        if reason.is_some() {
            self.tell_portal(ToPortal::SessionClosed(session.session));
        }
        self.needs_redraw = true;
        revoke_err
    }

    /// Releases any held keys/buttons/touches for `session` (e.g. on EIS `stop_emulating` or disconnect).
    pub fn remote_desktop_release_held(&mut self, session: &str) {
        let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) else { return };
        let keys = std::mem::take(&mut s.held_keys);
        let keysyms = std::mem::take(&mut s.held_keysyms);
        let buttons = std::mem::take(&mut s.held_buttons);
        let touches = std::mem::take(&mut s.held_touches);
        self.release_remote_session_inputs(keys, keysyms, buttons, touches);
    }

    /// Releases all held keys/buttons/touches across every RemoteDesktop session (called before locking
    /// the session so modifiers and grabs clear cleanly without forwarding anything to the lock surface).
    pub fn remote_desktop_release_all(&mut self) {
        let held: Vec<_> = self
            .remote_desktop
            .sessions
            .iter_mut()
            .map(|s| {
                (
                    std::mem::take(&mut s.held_keys),
                    std::mem::take(&mut s.held_keysyms),
                    std::mem::take(&mut s.held_buttons),
                    std::mem::take(&mut s.held_touches),
                )
            })
            .collect();
        for (keys, keysyms, buttons, touches) in held {
            self.release_remote_session_inputs(keys, keysyms, buttons, touches);
        }
    }

    fn release_remote_session_inputs(
        &mut self,
        keys: Vec<u32>,
        keysyms: Vec<(u32, u32, bool)>,
        buttons: Vec<u32>,
        touches: Vec<u32>,
    ) {
        if keys.is_empty() && keysyms.is_empty() && buttons.is_empty() && touches.is_empty() {
            return;
        }
        let now = InputTime::now();
        self.remote_desktop.injecting = true;
        for code in keys {
            self.release_remote_key(Keycode::new(code), now);
        }
        for (_, code, shift) in keysyms {
            self.release_remote_key(Keycode::new(code), now);
            if shift {
                self.release_remote_key(Keycode::new(XKB_SHIFT_L), now);
            }
        }
        for button in buttons {
            self.release_remote_button(button, now);
        }
        if !touches.is_empty() && !self.lock.locked {
            for slot in touches {
                self.touch_up(slot, now);
            }
            self.touch_frame();
        }
        self.remote_desktop.injecting = false;
    }

    /// EIS absolute regions for `session`: its screen-cast stream(s) if any, else all outputs.
    pub fn remote_desktop_regions(&self, session: &str) -> Vec<RawEisRegion> {
        let cast_regions = self.cast_regions_for_session(session);
        if !cast_regions.is_empty() { cast_regions } else { self.eis_output_regions() }
    }

    fn remote_desktop_key_table(&mut self) -> Result<&KeyTable, String> {
        let id = self.seat.get_keyboard().unwrap().keymap_file().id();
        if self.remote_desktop.cached_keymap.as_ref().is_none_or(|(cached, _)| *cached != id) {
            let table = self.key_table()?;
            self.remote_desktop.cached_keymap = Some((id, table));
        }
        Ok(&*self.remote_desktop.cached_keymap.as_ref().unwrap().1)
    }

    // ----- Input injection (shared path with hardware & agent sessions) -----

    fn may_inject(&mut self, session: &str, device_bit: u32) -> bool {
        if self.lock.locked || self.prompts.is_open() {
            return false;
        }
        let now = Instant::now();
        self.remote_desktop
            .sessions
            .iter_mut()
            .find(|s| s.session == session && (s.devices & device_bit) != 0)
            .is_some_and(|s| s.rate.allow(now))
    }

    /// Releasing a key/button/touch previously pressed by `session` is still allowed while a prompt is open
    /// so modifiers and grabs do not get stuck, though never while the session is locked.
    fn may_release_held(&self, session: &str, device_bit: u32) -> bool {
        if self.lock.locked {
            return false;
        }
        self.remote_desktop
            .sessions
            .iter()
            .any(|s| s.session == session && (s.devices & device_bit) != 0)
    }

    fn remote_desktop_input(&mut self, session: &str, action: InputAction) {
        match action {
            InputAction::PointerMotion { dx, dy } => self.remote_desktop_pointer_motion(session, dx, dy),
            InputAction::PointerMotionAbsolute { stream, x, y } => {
                if let Some(pos) = self.map_stream_point(session, stream, x, y) {
                    self.remote_desktop_pointer_motion_absolute_logical(session, pos.x, pos.y);
                }
            }
            InputAction::PointerButton { button, pressed } => {
                if let Ok(button) = u32::try_from(button) {
                    self.remote_desktop_pointer_button(session, button, pressed);
                }
            }
            InputAction::PointerAxis { dx, dy, finish } => {
                if !self.may_inject(session, DEV_POINTER) || !dx.is_finite() || !dy.is_finite() {
                    return;
                }
                let dx = dx.clamp(-crate::mouse::MAX_SCROLL_DELTA, crate::mouse::MAX_SCROLL_DELTA);
                let dy = dy.clamp(-crate::mouse::MAX_SCROLL_DELTA, crate::mouse::MAX_SCROLL_DELTA);
                let mut frame = AxisFrame::new(InputTime::now()).source(AxisSource::Finger);
                if dx != 0.0 {
                    frame = frame.value(Axis::Horizontal, dx);
                }
                if dy != 0.0 {
                    frame = frame.value(Axis::Vertical, dy);
                }
                if finish {
                    frame = frame.stop(Axis::Horizontal).stop(Axis::Vertical);
                }
                self.remote_desktop_pointer_axis_frame(session, frame);
            }
            InputAction::PointerAxisDiscrete { axis, steps } => {
                if !self.may_inject(session, DEV_POINTER) || steps == 0 {
                    return;
                }
                let axis = match axis {
                    0 => Axis::Vertical,
                    1 => Axis::Horizontal,
                    _ => return,
                };
                let steps = steps.clamp(-crate::mouse::MAX_WHEEL_CLICKS_PER_FRAME, crate::mouse::MAX_WHEEL_CLICKS_PER_FRAME);
                let frame = AxisFrame::new(InputTime::now())
                    .source(AxisSource::Wheel)
                    .value(axis, f64::from(steps) * 15.0)
                    .v120(axis, steps.saturating_mul(120));
                self.remote_desktop_pointer_axis_frame(session, frame);
            }
            InputAction::KeyboardKeycode { keycode, pressed } => {
                if let Ok(code) = u32::try_from(keycode) {
                    self.remote_desktop_keyboard_keycode(session, code, pressed);
                }
            }
            InputAction::KeyboardKeysym { keysym, pressed } => {
                if let Ok(sym) = u32::try_from(keysym) {
                    self.remote_desktop_keyboard_keysym(session, sym, pressed);
                }
            }
            InputAction::TouchDown { stream, slot, x, y } => {
                if let Some(pos) = self.map_stream_point(session, stream, x, y) {
                    self.remote_desktop_touch_down_logical(session, slot, pos.x, pos.y);
                    self.remote_desktop_touch_frame(session);
                }
            }
            InputAction::TouchMotion { stream, slot, x, y } => {
                if let Some(pos) = self.map_stream_point(session, stream, x, y) {
                    self.remote_desktop_touch_motion_logical(session, slot, pos.x, pos.y);
                    self.remote_desktop_touch_frame(session);
                }
            }
            InputAction::TouchUp { slot } => {
                self.remote_desktop_touch_up(session, slot);
                self.remote_desktop_touch_frame(session);
            }
        }
    }

    fn map_stream_point(&self, session: &str, stream: u32, x: f64, y: f64) -> Option<Point<f64, Logical>> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if let Some(rect) = self.cast_rect_for_node(session, stream) {
            return Some((f64::from(rect.x) + x, f64::from(rect.y) + y).into());
        }
        Some((x, y).into())
    }

    pub fn remote_desktop_pointer_motion(&mut self, session: &str, dx: f64, dy: f64) {
        if !self.may_inject(session, DEV_POINTER) || !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let delta: Point<f64, Logical> = (dx, dy).into();
        self.remote_desktop.injecting = true;
        self.pointer_motion_relative(delta, delta, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_pointer_motion_absolute_logical(&mut self, session: &str, x: f64, y: f64) {
        if !self.may_inject(session, DEV_POINTER) || !x.is_finite() || !y.is_finite() {
            return;
        }
        let current = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let target = self.clamp_to_outputs(current, (x, y).into());
        self.remote_desktop.injecting = true;
        self.pointer_motion_to(target, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_pointer_button(&mut self, session: &str, button: u32, pressed: bool) {
        if pressed {
            if !self.may_inject(session, DEV_POINTER) {
                return;
            }
            if let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) {
                if s.held_buttons.contains(&button) || s.held_buttons.len() >= MAX_HELD_BUTTONS {
                    return;
                }
                s.held_buttons.push(button);
            }
            self.remote_desktop.injecting = true;
            self.pointer_button(button, ButtonState::Pressed, InputTime::now());
            self.remote_desktop.injecting = false;
            return;
        }
        if !self.may_release_held(session, DEV_POINTER) {
            return;
        }
        let was_held = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session).is_some_and(|s| {
            if let Some(pos) = s.held_buttons.iter().position(|&b| b == button) {
                s.held_buttons.remove(pos);
                true
            } else {
                false
            }
        });
        // Only forward releases for buttons actually held by this session (prevents rate-limit bypass and
        // prevents releasing buttons held by the local user).
        if !was_held {
            return;
        }
        if self.prompts.is_open() {
            self.remote_desktop.injecting = true;
            self.release_remote_button(button, InputTime::now());
            self.remote_desktop.injecting = false;
            return;
        }
        self.remote_desktop.injecting = true;
        self.pointer_button(button, ButtonState::Released, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_pointer_axis_frame(&mut self, session: &str, frame: AxisFrame) {
        if !self.may_inject(session, DEV_POINTER) {
            return;
        }
        self.remote_desktop.injecting = true;
        self.pointer_axis(frame);
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_keyboard_keycode(&mut self, session: &str, evdev_keycode: u32, pressed: bool) {
        let Some(xkb_code) = evdev_keycode.checked_add(8) else { return };
        if pressed {
            if !self.may_inject(session, DEV_KEYBOARD) {
                return;
            }
            self.use_real_keyboard();
            let valid = self.remote_desktop_key_table().is_ok_and(|t| t.contains_keycode(xkb_code));
            if !valid {
                tracing::debug!(evdev_keycode, xkb_code, "ignoring out-of-range remote keycode");
                return;
            }
            if let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) {
                if s.held_keys.contains(&xkb_code) || s.held_keys.len() >= MAX_HELD_KEYS {
                    return;
                }
                s.held_keys.push(xkb_code);
            }
            self.remote_desktop.injecting = true;
            self.handle_key(Keycode::new(xkb_code), KeyState::Pressed, InputTime::now());
            self.remote_desktop.injecting = false;
            return;
        }
        if !self.may_release_held(session, DEV_KEYBOARD) {
            return;
        }
        let was_held = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session).is_some_and(|s| {
            if let Some(pos) = s.held_keys.iter().position(|&k| k == xkb_code) {
                s.held_keys.remove(pos);
                true
            } else {
                false
            }
        });
        // Only forward releases for keys actually held by this session (prevents rate-limit bypass and
        // prevents releasing keys/modifiers held by the local user).
        if !was_held {
            return;
        }
        if self.prompts.is_open() {
            self.remote_desktop.injecting = true;
            self.release_remote_key(Keycode::new(xkb_code), InputTime::now());
            self.remote_desktop.injecting = false;
            return;
        }
        self.remote_desktop.injecting = true;
        self.use_real_keyboard();
        self.handle_key(Keycode::new(xkb_code), KeyState::Released, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_keyboard_keysym(&mut self, session: &str, keysym: u32, pressed: bool) {
        let sym = Keysym::new(keysym);
        let now = InputTime::now();
        if !pressed {
            if !self.may_release_held(session, DEV_KEYBOARD) {
                return;
            }
            let released = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session).and_then(|s| {
                let pos = s.held_keysyms.iter().position(|(k, ..)| *k == keysym)?;
                Some(s.held_keysyms.remove(pos))
            });
            if let Some((_, code, pressed_shift)) = released {
                self.remote_desktop.injecting = true;
                if self.prompts.is_open() {
                    self.release_remote_key(Keycode::new(code), now);
                    if pressed_shift {
                        self.release_remote_key(Keycode::new(XKB_SHIFT_L), now);
                    }
                } else {
                    self.handle_key(Keycode::new(code), KeyState::Released, now);
                    if pressed_shift {
                        self.handle_key(Keycode::new(XKB_SHIFT_L), KeyState::Released, now);
                    }
                }
                self.remote_desktop.injecting = false;
            }
            return;
        }
        if !self.may_inject(session, DEV_KEYBOARD) {
            return;
        }
        self.use_real_keyboard();
        if let Some(s) = self.remote_desktop.sessions.iter().find(|s| s.session == session)
            && (s.held_keysyms.iter().any(|(k, ..)| *k == keysym) || s.held_keysyms.len() >= MAX_HELD_KEYSYMS)
        {
            return;
        }
        if let Ok(found) = self.remote_desktop_key_table().map(|t| t.find(sym))
            && let Some((code, needs_shift)) = found
        {
            let already_shift = self.seat.get_keyboard().is_some_and(|k| k.modifier_state().shift);
            let press_shift = needs_shift && !already_shift;
            if let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) {
                s.held_keysyms.push((keysym, code, press_shift));
            }
            self.remote_desktop.injecting = true;
            if press_shift {
                self.handle_key(Keycode::new(XKB_SHIFT_L), KeyState::Pressed, now);
            }
            self.handle_key(Keycode::new(code), KeyState::Pressed, now);
            self.remote_desktop.injecting = false;
            return;
        }
        // Fallback for keysyms not present on the active layout (e.g. accented Unicode letters).
        if let Some(ch) = char::from_u32(xkb::keysym_to_utf32(sym)).filter(|c| *c != '\0') {
            self.remote_desktop_type_utf8(session, &ch.to_string());
        }
    }

    pub fn remote_desktop_type_utf8(&mut self, session: &str, text: &str) {
        if !self.may_inject(session, DEV_KEYBOARD) || text.is_empty() {
            return;
        }
        self.remote_desktop.injecting = true;
        if let Err(err) = self.type_text(text) {
            tracing::debug!(%err, "remote desktop utf8 typing failed");
        } else {
            self.type_queued(true);
        }
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_touch_down_logical(&mut self, session: &str, slot: u32, x: f64, y: f64) {
        if !self.may_inject(session, DEV_TOUCHSCREEN) || !x.is_finite() || !y.is_finite() {
            return;
        }
        let current = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let pos = self.clamp_to_outputs(current, (x, y).into());
        if let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) {
            if s.held_touches.contains(&slot) || s.held_touches.len() >= MAX_HELD_TOUCHES {
                return;
            }
            s.held_touches.push(slot);
            s.touch_frame_pending = true;
        }
        self.remote_desktop.injecting = true;
        self.touch_down(slot, pos, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_touch_motion_logical(&mut self, session: &str, slot: u32, x: f64, y: f64) {
        if !self.may_inject(session, DEV_TOUCHSCREEN) || !x.is_finite() || !y.is_finite() {
            return;
        }
        if let Some(s) = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session) {
            if !s.held_touches.contains(&slot) {
                return;
            }
            s.touch_frame_pending = true;
        }
        let current = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let pos = self.clamp_to_outputs(current, (x, y).into());
        self.remote_desktop.injecting = true;
        self.touch_motion(slot, pos, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_touch_up(&mut self, session: &str, slot: u32) {
        if !self.may_release_held(session, DEV_TOUCHSCREEN) {
            return;
        }
        let was_held = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session).is_some_and(|s| {
            if let Some(pos) = s.held_touches.iter().position(|&id| id == slot) {
                s.held_touches.remove(pos);
                s.touch_frame_pending = true;
                true
            } else {
                false
            }
        });
        if !was_held {
            return;
        }
        self.remote_desktop.injecting = true;
        self.touch_up(slot, InputTime::now());
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_touch_cancel(&mut self, session: &str) {
        if !self.may_release_held(session, DEV_TOUCHSCREEN) {
            return;
        }
        let had_touches = self.remote_desktop.sessions.iter_mut().find(|s| s.session == session).is_some_and(|s| {
            s.touch_frame_pending = false;
            if s.held_touches.is_empty() {
                false
            } else {
                s.held_touches.clear();
                true
            }
        });
        if !had_touches {
            return;
        }
        self.remote_desktop.injecting = true;
        self.touch_cancel();
        self.remote_desktop.injecting = false;
    }

    pub fn remote_desktop_touch_frame(&mut self, session: &str) {
        if !self.may_release_held(session, DEV_TOUCHSCREEN) {
            return;
        }
        let pending = self
            .remote_desktop
            .sessions
            .iter_mut()
            .find(|s| s.session == session)
            .is_some_and(|s| std::mem::take(&mut s.touch_frame_pending));
        if !pending {
            return;
        }
        self.remote_desktop.injecting = true;
        self.touch_frame();
        self.remote_desktop.injecting = false;
    }

    // ----- IPC: `ri3-msg -t remote-desktop` -----

    pub fn handle_remote_desktop_ipc(&mut self, payload: &[u8]) -> Value {
        let request: Value = if payload.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            match serde_json::from_slice(payload) {
                Ok(v) => v,
                Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
            }
        };
        match request["action"].as_str().unwrap_or("status") {
            "status" => self.remote_desktop_status(),
            "allow" => {
                let Some((Question::RemoteDesktop(_), View::Consent(consent))) = self.prompts.open() else {
                    return json!({ "success": false, "error": "no remote desktop request is waiting for consent" });
                };
                let remember = request["remember"].as_bool().unwrap_or(false);
                if remember && !consent.allow_persist {
                    return json!({ "success": false, "error": "this request did not ask to persist permissions" });
                }
                self.prompt_action(if remember { Action::AllowPersist } else { Action::Allow });
                json!({ "success": true })
            }
            "deny" | "cancel" => {
                if !matches!(self.prompts.open(), Some((Question::RemoteDesktop(_) | Question::RemoteDesktopCast(_), _))) {
                    return json!({ "success": false, "error": "no remote desktop prompt is open" });
                }
                self.prompt_action(Action::Cancel);
                json!({ "success": true })
            }
            "pick" => {
                let Some((Question::RemoteDesktopCast(_), View::Picker(picker))) = self.prompts.open() else {
                    return json!({ "success": false, "error": "no remote desktop picker is open" });
                };
                match picker.find(&request) {
                    Some(i) => {
                        self.prompt_action(Action::Choose(i));
                        json!({ "success": true })
                    }
                    None => json!({ "success": false, "error": "no such choice" }),
                }
            }
            "stop" => {
                if request["all"].as_bool() == Some(true) {
                    return match self.end_all_remote_desktop("stopped by the user", true) {
                        None => json!({ "success": true }),
                        Some(err) => json!({ "success": false, "stopped": true, "revocation_persisted": false, "error": err }),
                    };
                }
                let id = request["id"].as_u64().or_else(|| {
                    let path = request["session"].as_str()?;
                    self.remote_desktop.sessions.iter().find(|s| s.session == path).map(|s| s.id)
                });
                let Some(id) = id else {
                    return json!({ "success": false, "error": "specify \"id\", \"session\", or \"all\": true" });
                };
                if !self.remote_desktop.sessions.iter().any(|s| s.id == id) {
                    return json!({ "success": false, "error": "no such session" });
                }
                match self.end_remote_desktop_by_id(id, Some("stopped by the user"), true) {
                    None => json!({ "success": true }),
                    Some(err) => json!({ "success": false, "stopped": true, "revocation_persisted": false, "error": err }),
                }
            }
            "revoke" => {
                if request["all"].as_bool() == Some(true) {
                    return match self.portal_grants.revoke_all(GrantKind::RemoteDesktop) {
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
                    return match self.portal_grants.revoke_by_app(GrantKind::RemoteDesktop, app_id) {
                        Ok(removed) => json!({ "success": true, "revoked": removed }),
                        Err(err) => json!({ "success": false, "revoked_in_memory": true, "error": err }),
                    };
                }
                json!({ "success": false, "error": "specify \"id\", \"app_id\", or \"all\": true" })
            }
            other => json!({ "success": false, "error": format!("unknown action {other:?}") }),
        }
    }

    fn remote_desktop_status(&self) -> Value {
        let prompt = match self.prompts.open() {
            Some((Question::RemoteDesktop(req), View::Consent(consent))) => {
                let mut v = consent.to_json();
                v["kind"] = json!("consent");
                v["session"] = json!(req.session);
                v["app_id"] = json!(req.app_id);
                v["devices"] = json!(req.devices.types);
                v["has_cast"] = json!(req.cast.is_some());
                v
            }
            Some((Question::RemoteDesktopCast(approved), View::Picker(picker))) => {
                let mut v = picker.to_json();
                v["kind"] = json!("picker");
                v["session"] = json!(approved.request.session);
                v["app_id"] = json!(approved.request.app_id);
                v
            }
            _ => Value::Null,
        };
        let sessions: Vec<Value> = self
            .remote_desktop
            .sessions
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "session": s.session,
                    "app_id": s.app_id,
                    "devices": s.devices,
                    "label": describe_devices(s.devices, false),
                    "grant_id": s.grant_id,
                    "eis": self.eis.has_session(&s.session),
                })
            })
            .collect();
        let grants: Vec<Value> = self.portal_grants.list(GrantKind::RemoteDesktop).into_iter().map(|g| g.to_json()).collect();
        json!({
            "success": true,
            "portal": self.portal.is_some(),
            "prompt": prompt,
            "sessions": sessions,
            "grants": grants,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_caps_burst_and_refills() {
        let t0 = Instant::now();
        let mut limiter = RateLimiter::new(t0);
        for _ in 0..RATE_LIMIT_BURST as usize {
            assert!(limiter.allow(t0));
        }
        assert!(!limiter.allow(t0));
        // After 10 ms at 2000 events/s, 20 tokens are refilled.
        let t1 = t0 + std::time::Duration::from_millis(10);
        for _ in 0..20 {
            assert!(limiter.allow(t1));
        }
        assert!(!limiter.allow(t1));
    }
}
