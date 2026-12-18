//! The RemoteDesktop interface of ri3's portal backend (see [`crate::portal`]), version 2.
//!
//! Supports both direct D-Bus input injection (`NotifyPointer*`, `NotifyKeyboard*`, `NotifyTouch*`) and EIS
//! (`ConnectToEIS`), standalone or combined with a `ScreenCast` stream in the same session.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use zbus::{ObjectServer, OwnedObjectPath, Variant, interface};

use crate::eis::{DEV_KEYBOARD, DEV_POINTER, DEV_TOUCHSCREEN};
use crate::portal::{CANCELLED, FAILED, Response, SUCCESS, Sessions, ToCompositor, Vardict, variant};
use crate::screencast::portal::{
    SourceOptions, StreamInfo, restore_payload, stream_properties,
};

/// Device options remembered from `SelectDevices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceOptions {
    pub types: u32,
    pub persist_mode: u32,
    pub restore: Option<String>,
}

impl Default for DeviceOptions {
    fn default() -> DeviceOptions {
        DeviceOptions {
            types: DEV_KEYBOARD | DEV_POINTER | DEV_TOUCHSCREEN,
            persist_mode: 0,
            restore: None,
        }
    }
}

/// Outcome of `RemoteDesktop.Start`.
#[derive(Debug)]
pub enum StartOutcome {
    Started {
        devices: u32,
        streams: Vec<StreamInfo>,
        persist_mode: u32,
        restore: Option<String>,
    },
    Cancelled,
    Failed(String),
}

/// A `RemoteDesktop.Start` call waiting for user consent (and screen-cast source choice if combined).
pub struct StartRequest {
    pub handle: String,
    pub session: String,
    pub app_id: String,
    pub devices: DeviceOptions,
    /// Present when the app also called `ScreenCast.SelectSources` on this session.
    pub cast: Option<SourceOptions>,
    pub reply: oneshot::Sender<StartOutcome>,
}

/// Direct D-Bus input notifications from an active RemoteDesktop session.
#[derive(Debug)]
pub enum InputAction {
    PointerMotion { dx: f64, dy: f64 },
    PointerMotionAbsolute { stream: u32, x: f64, y: f64 },
    PointerButton { button: i32, pressed: bool },
    PointerAxis { dx: f64, dy: f64, finish: bool },
    PointerAxisDiscrete { axis: u32, steps: i32 },
    KeyboardKeycode { keycode: i32, pressed: bool },
    KeyboardKeysym { keysym: i32, pressed: bool },
    TouchDown { stream: u32, slot: u32, x: f64, y: f64 },
    TouchMotion { stream: u32, slot: u32, x: f64, y: f64 },
    TouchUp { slot: u32 },
}

pub enum RemoteDesktopRequest {
    Start(StartRequest),
    Input { session: String, action: InputAction },
    ConnectToEis { session: String, reply: oneshot::Sender<Result<OwnedFd, String>> },
}

const MAX_SESSIONS_PER_APP: usize = 8;
const MAX_SESSIONS_TOTAL: usize = 32;

#[derive(Debug, Clone)]
struct SessionSlot {
    app_id: String,
    options: DeviceOptions,
    /// False while `sessions.add().await` is still in flight; prevents concurrent `CreateSession` calls from
    /// pruning or bypassing the reservation before the D-Bus object is exported.
    ready: bool,
}

/// Reserves a slot under the lock before `.await`, pruning closed ready sessions first.
fn reserve_slot(
    slots: &mut HashMap<String, SessionSlot>,
    path: &str,
    app_id: &str,
    is_open: impl Fn(&str) -> bool,
) -> bool {
    slots.retain(|session, slot| !slot.ready || is_open(session));
    if slots.contains_key(path) {
        return false;
    }
    let per_app = slots.values().filter(|s| s.app_id == app_id).count();
    if slots.len() >= MAX_SESSIONS_TOTAL || per_app >= MAX_SESSIONS_PER_APP {
        return false;
    }
    slots.insert(path.to_string(), SessionSlot { app_id: app_id.to_string(), options: DeviceOptions::default(), ready: false });
    true
}

/// RAII guard that releases an uncommitted slot if `sessions.add().await` fails or is cancelled.
struct ReservationGuard<'a> {
    slots: &'a Mutex<HashMap<String, SessionSlot>>,
    path: String,
    committed: bool,
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.slots.lock().unwrap().remove(&self.path);
        }
    }
}

pub struct RemoteDesktopPortal {
    sessions: Sessions,
    /// Open and in-flight sessions: `session_handle -> SessionSlot`.
    devices: Mutex<HashMap<String, SessionSlot>>,
    /// Shared with [`crate::screencast::portal::ScreenCastPortal`] so `ScreenCast.SelectSources` on a
    /// RemoteDesktop session attaches to the same session handle.
    cast_sources: Arc<Mutex<HashMap<String, SourceOptions>>>,
}

impl RemoteDesktopPortal {
    pub fn new(sessions: Sessions, cast_sources: Arc<Mutex<HashMap<String, SourceOptions>>>) -> RemoteDesktopPortal {
        RemoteDesktopPortal { sessions, devices: Mutex::default(), cast_sources }
    }
}

#[interface(name = "org.freedesktop.impl.portal.RemoteDesktop")]
impl RemoteDesktopPortal {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let path = session_handle.to_string();
        tracing::info!(session = %path, app = %app_id, "remote desktop session");
        {
            let mut devices = self.devices.lock().unwrap();
            if !reserve_slot(&mut devices, &path, &app_id, |s| self.sessions.is_open(s)) {
                tracing::warn!(app = %app_id, total = devices.len(), "remote desktop session limit reached");
                return Ok((FAILED, Vardict::new()));
            }
        }
        let mut guard = ReservationGuard { slots: &self.devices, path: path.clone(), committed: false };
        if !self.sessions.add(server, &session_handle).await {
            return Ok((FAILED, Vardict::new()));
        }
        if let Some(slot) = self.devices.lock().unwrap().get_mut(&path) {
            slot.ready = true;
            guard.committed = true;
        }
        Ok((SUCCESS, HashMap::from([("session_id".to_string(), variant(path))])))
    }

    async fn select_devices(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let mut devices = self.devices.lock().unwrap();
        let Some(slot) = devices.get_mut(session_handle.as_str()).filter(|s| s.ready) else {
            return Ok((FAILED, Vardict::new()));
        };
        slot.options = parse_device_options(&options);
        tracing::debug!(options = ?slot.options, "remote desktop devices");
        Ok((SUCCESS, Vardict::new()))
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of RemoteDesktop.Start")]
    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        let mut devices = match self.devices.lock().unwrap().get(&session).filter(|s| s.ready).map(|s| s.options.clone()) {
            Some(d) if self.sessions.is_open(&session) => d,
            _ => return Ok((FAILED, Vardict::new())),
        };
        if let Some(mode) = options.get("persist_mode").and_then(|v| u32::try_from(v).ok()) {
            devices.persist_mode = mode;
        }
        if devices.restore.is_none() {
            devices.restore = options.get("restore_data").and_then(restore_payload);
        }
        let cast = self.cast_sources.lock().unwrap().get(&session).cloned();
        let start = |reply| {
            ToCompositor::RemoteDesktop(RemoteDesktopRequest::Start(StartRequest {
                handle: handle.to_string(),
                session,
                app_id,
                devices,
                cast,
                reply,
            }))
        };
        Ok(match self.sessions.ask(server, &handle, start).await.unwrap_or(StartOutcome::Cancelled) {
            StartOutcome::Started { devices, streams, persist_mode, restore } => {
                let mut results = Vardict::new();
                results.insert("devices".into(), variant(devices));
                results.insert("clipboard_enabled".into(), variant(false));
                if !streams.is_empty() {
                    let streams: Vec<(u32, HashMap<String, zbus::OwnedVariant>)> =
                        streams.into_iter().map(|s| (s.node_id, stream_properties(&s))).collect();
                    results.insert("streams".into(), variant(streams));
                }
                if let Some(data) = restore.filter(|_| persist_mode != 0) {
                    results.insert("persist_mode".into(), variant(persist_mode));
                    results.insert("restore_data".into(), variant(("ri3", 1u32, Variant::from(data))));
                }
                (SUCCESS, results)
            }
            StartOutcome::Cancelled => (CANCELLED, Vardict::new()),
            StartOutcome::Failed(err) => {
                tracing::warn!(%err, "remote desktop failed to start");
                (FAILED, Vardict::new())
            }
        })
    }

    async fn notify_pointer_motion(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        dx: f64,
        dy: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::PointerMotion { dx, dy });
        Ok(())
    }

    async fn notify_pointer_motion_absolute(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        stream: u32,
        x: f64,
        y: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::PointerMotionAbsolute { stream, x, y });
        Ok(())
    }

    async fn notify_pointer_button(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        button: i32,
        state: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::PointerButton { button, pressed: state != 0 });
        Ok(())
    }

    async fn notify_pointer_axis(
        &self,
        session_handle: OwnedObjectPath,
        options: Vardict,
        dx: f64,
        dy: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        let finish = options.get("finish").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
        self.send_input(session_handle, InputAction::PointerAxis { dx, dy, finish });
        Ok(())
    }

    async fn notify_pointer_axis_discrete(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        axis: u32,
        steps: i32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::PointerAxisDiscrete { axis, steps });
        Ok(())
    }

    async fn notify_keyboard_keycode(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        keycode: i32,
        state: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::KeyboardKeycode { keycode, pressed: state != 0 });
        Ok(())
    }

    async fn notify_keyboard_keysym(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        keysym: i32,
        state: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::KeyboardKeysym { keysym, pressed: state != 0 });
        Ok(())
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of RemoteDesktop.NotifyTouchDown")]
    async fn notify_touch_down(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        stream: u32,
        slot: u32,
        x: f64,
        y: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::TouchDown { stream, slot, x, y });
        Ok(())
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of RemoteDesktop.NotifyTouchMotion")]
    async fn notify_touch_motion(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        stream: u32,
        slot: u32,
        x: f64,
        y: f64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::TouchMotion { stream, slot, x, y });
        Ok(())
    }

    async fn notify_touch_up(
        &self,
        session_handle: OwnedObjectPath,
        _options: Vardict,
        slot: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.send_input(session_handle, InputAction::TouchUp { slot });
        Ok(())
    }

    #[zbus(name = "ConnectToEIS")]
    async fn connect_to_eis(
        &self,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<zbus::OwnedFd> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Err(zbus::fdo::Error::Failed("unknown session".into()));
        }
        let (reply, answer) = oneshot::channel();
        self.sessions.tell_compositor(ToCompositor::RemoteDesktop(RemoteDesktopRequest::ConnectToEis {
            session,
            reply,
        }));
        match answer.await {
            Ok(Ok(fd)) => Ok(fd.into()),
            Ok(Err(err)) => Err(zbus::fdo::Error::Failed(err)),
            Err(_) => Err(zbus::fdo::Error::Failed("compositor did not reply".into())),
        }
    }

    #[zbus(property)]
    fn available_device_types(&self) -> u32 {
        DEV_KEYBOARD | DEV_POINTER | DEV_TOUCHSCREEN
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

impl RemoteDesktopPortal {
    fn send_input(&self, session_handle: OwnedObjectPath, action: InputAction) {
        let session = session_handle.to_string();
        if self.sessions.is_open(&session) {
            self.sessions.tell_compositor(ToCompositor::RemoteDesktop(RemoteDesktopRequest::Input { session, action }));
        }
    }
}

pub fn parse_device_options(options: &Vardict) -> DeviceOptions {
    let mut out = DeviceOptions::default();
    let u32_of = |key: &str| options.get(key).and_then(|v| u32::try_from(v).ok());
    if let Some(types) = u32_of("types") {
        out.types = types & (DEV_KEYBOARD | DEV_POINTER | DEV_TOUCHSCREEN);
    }
    if let Some(mode) = u32_of("persist_mode") {
        out.persist_mode = mode;
    }
    out.restore = options.get("restore_data").and_then(restore_payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_options_and_restore_data() {
        let restore = variant(("ri3", 1u32, Variant::from("{\"kind\":\"remote_desktop\",\"devices\":3}")));
        let options = HashMap::from([
            ("types".to_string(), variant(3u32)),
            ("persist_mode".to_string(), variant(2u32)),
            ("restore_data".to_string(), restore),
        ]);
        let parsed = parse_device_options(&options);
        assert_eq!(parsed.types, DEV_KEYBOARD | DEV_POINTER);
        assert_eq!(parsed.persist_mode, 2);
        assert_eq!(parsed.restore.as_deref(), Some("{\"kind\":\"remote_desktop\",\"devices\":3}"));
    }

    #[test]
    fn defaults_to_all_devices() {
        let parsed = parse_device_options(&HashMap::new());
        assert_eq!(parsed.types, DEV_KEYBOARD | DEV_POINTER | DEV_TOUCHSCREEN);
        assert_eq!(parsed.persist_mode, 0);
        assert!(parsed.restore.is_none());
    }

    #[test]
    fn slot_reservation_enforces_limits_for_inflight_sessions() {
        let slots = Mutex::new(HashMap::new());
        for i in 0..MAX_SESSIONS_PER_APP {
            let path = format!("/s/{i}");
            // In-flight reservations (ready = false) are not yet in `sessions.is_open`, yet must count against limit.
            assert!(reserve_slot(&mut slots.lock().unwrap(), &path, "org.test.App", |_| false));
        }
        // 9th concurrent session for the same app must be rejected before `.await`.
        assert!(!reserve_slot(&mut slots.lock().unwrap(), "/s/overflow", "org.test.App", |_| false));

        // Dropping an uncommitted ReservationGuard frees the slot immediately.
        {
            let _guard = ReservationGuard { slots: &slots, path: "/s/0".into(), committed: false };
        }
        assert!(reserve_slot(&mut slots.lock().unwrap(), "/s/replacement", "org.test.App", |_| false));
    }
}
