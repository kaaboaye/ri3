//! The InputCapture interface of ri3's portal backend (see [`crate::portal`]), version 2.
//!
//! Used by KVM-sharing tools like Input Leap / Deskflow to capture local keyboard and pointer input when the cursor
//! crosses a monitor edge barrier, forwarding captured events over EIS (`ConnectToEIS`).

use std::collections::HashMap;
use std::os::fd::OwnedFd;

use futures_channel::oneshot;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectPath, ObjectServer, OwnedObjectPath, Variant, interface};

use super::barriers::{MAX_BARRIERS, RawBarrier};
use crate::eis::{DEV_KEYBOARD, DEV_POINTER};
use crate::portal::{CANCELLED, FAILED, OBJECT_PATH, Response, SUCCESS, Sessions, ToCompositor, Vardict, variant};
use crate::screencast::portal::restore_payload;

pub const SUPPORTED_CAPABILITIES: u32 = DEV_KEYBOARD | DEV_POINTER;

#[derive(Debug)]
pub enum StartOutcome {
    Started { capabilities: u32, persist_mode: u32, restore: Option<String> },
    Cancelled,
    Failed(String),
}

pub struct StartRequest {
    pub handle: String,
    pub session: String,
    pub app_id: String,
    pub capabilities: u32,
    pub persist_mode: u32,
    pub restore: Option<String>,
    pub reply: oneshot::Sender<StartOutcome>,
}

pub type ZoneTuple = (u32, u32, i32, i32);
pub type ZonesReply = (Vec<ZoneTuple>, u32);

pub enum InputCaptureRequest {
    Create { session: String, app_id: String, reply: oneshot::Sender<bool> },
    Start(StartRequest),
    GetZones { session: String, reply: oneshot::Sender<Option<ZonesReply>> },
    SetPointerBarriers {
        session: String,
        barriers: Vec<RawBarrier>,
        zone_set: u32,
        reply: oneshot::Sender<Option<Vec<u32>>>,
    },
    Enable { session: String, reply: oneshot::Sender<bool> },
    Disable { session: String, reply: oneshot::Sender<bool> },
    Release {
        session: String,
        activation_id: Option<u32>,
        cursor_position: Option<(f64, f64)>,
        reply: oneshot::Sender<bool>,
    },
    ConnectToEis { session: String, reply: oneshot::Sender<Result<OwnedFd, String>> },
}

/// Signals sent from the compositor to xdg-desktop-portal for an InputCapture session.
pub enum Signal {
    Disabled { session: String },
    Activated { session: String, activation_id: u32, cursor_position: (f64, f64), barrier_id: u32 },
    Deactivated { session: String, activation_id: u32, cursor_position: (f64, f64) },
    ZonesChanged { session: String },
}

pub struct InputCapturePortal {
    sessions: Sessions,
}

impl InputCapturePortal {
    pub fn new(sessions: Sessions) -> InputCapturePortal {
        InputCapturePortal { sessions }
    }

    /// Makes a session: the compositor takes it if the app and everybody have sessions to spare (see
    /// `MAX_SESSIONS_PER_APP`), and only then is it exported on the bus.
    async fn create(&self, server: &ObjectServer, session: &OwnedObjectPath, app_id: &str) -> bool {
        let (reply, created) = oneshot::channel();
        self.sessions.tell_compositor(ToCompositor::InputCapture(InputCaptureRequest::Create {
            session: session.to_string(),
            app_id: app_id.to_string(),
            reply,
        }));
        if !created.await.unwrap_or(false) {
            return false;
        }
        if !self.sessions.add(server, session).await {
            self.sessions.tell_compositor(ToCompositor::CloseSession { session: session.to_string() });
            return false;
        }
        true
    }
}

#[interface(name = "org.freedesktop.impl.portal.InputCapture")]
impl InputCapturePortal {
    /// Deprecated v1 method kept for compatibility: creates and immediately starts a session with consent.
    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of InputCapture.CreateSession")]
    async fn create_session(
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
        let path = session_handle.to_string();
        tracing::info!(session = %path, app = %app_id, "input capture session (v1)");
        if !self.create(server, &session_handle, &app_id).await {
            return Ok((FAILED, Vardict::new()));
        }
        let capabilities = options.get("capabilities").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        if capabilities == 0 {
            return Ok((FAILED, Vardict::new()));
        }
        let start = |reply| {
            ToCompositor::InputCapture(InputCaptureRequest::Start(StartRequest {
                handle: handle.to_string(),
                session: path.clone(),
                app_id,
                capabilities,
                persist_mode: 0,
                restore: None,
                reply,
            }))
        };
        Ok(match self.sessions.ask(server, &handle, start).await.unwrap_or(StartOutcome::Cancelled) {
            StartOutcome::Started { capabilities, .. } => {
                let results = HashMap::from([
                    ("session_id".to_string(), variant(path)),
                    ("capabilities".to_string(), variant(capabilities)),
                ]);
                (SUCCESS, results)
            }
            StartOutcome::Cancelled => (CANCELLED, Vardict::new()),
            StartOutcome::Failed(err) => {
                tracing::warn!(%err, "input capture v1 failed");
                (FAILED, Vardict::new())
            }
        })
    }

    async fn create_session2(
        &self,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Vardict> {
        self.sessions.require_frontend(&header).await?;
        let path = session_handle.to_string();
        tracing::info!(session = %path, app = %app_id, "input capture session (v2)");
        if !self.create(server, &session_handle, &app_id).await {
            return Err(zbus::fdo::Error::Failed("too many input capture sessions, or cannot export it".into()));
        }
        Ok(Vardict::new())
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of InputCapture.Start")]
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
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        let capabilities = options.get("capabilities").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        if capabilities == 0 {
            return Ok((FAILED, Vardict::new()));
        }
        let persist_mode = options.get("persist_mode").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let restore = options.get("restore_data").and_then(restore_payload);
        let start = |reply| {
            ToCompositor::InputCapture(InputCaptureRequest::Start(StartRequest {
                handle: handle.to_string(),
                session,
                app_id,
                capabilities,
                persist_mode,
                restore,
                reply,
            }))
        };
        Ok(match self.sessions.ask(server, &handle, start).await.unwrap_or(StartOutcome::Cancelled) {
            StartOutcome::Started { capabilities, persist_mode, restore } => {
                let mut results = HashMap::from([
                    ("capabilities".to_string(), variant(capabilities)),
                    ("clipboard_enabled".to_string(), variant(false)),
                ]);
                if let Some(data) = restore.filter(|_| persist_mode != 0) {
                    results.insert("persist_mode".into(), variant(persist_mode));
                    results.insert("restore_data".into(), variant(("ri3", 1u32, Variant::from(data))));
                }
                (SUCCESS, results)
            }
            StartOutcome::Cancelled => (CANCELLED, Vardict::new()),
            StartOutcome::Failed(err) => {
                tracing::warn!(%err, "input capture failed to start");
                (FAILED, Vardict::new())
            }
        })
    }

    async fn get_zones(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        let ask = |reply| ToCompositor::InputCapture(InputCaptureRequest::GetZones { session, reply });
        Ok(match self.sessions.ask(server, &handle, ask).await.flatten() {
            Some((zones, zone_set)) => {
                let results = HashMap::from([
                    ("zones".to_string(), variant(zones)),
                    ("zone_set".to_string(), variant(zone_set)),
                ]);
                (SUCCESS, results)
            }
            None => (FAILED, Vardict::new()),
        })
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of SetPointerBarriers")]
    async fn set_pointer_barriers(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        barriers: Vec<Vardict>,
        zone_set: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        // A D-Bus error would make xdg-desktop-portal close the session: answer that the call failed.
        let (parsed, failed_parse) = match parse_barriers(&barriers) {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::warn!(session, %err, "SetPointerBarriers turned away");
                return Ok((FAILED, Vardict::new()));
            }
        };
        let ask = |reply| {
            ToCompositor::InputCapture(InputCaptureRequest::SetPointerBarriers {
                session,
                barriers: parsed,
                zone_set,
                reply,
            })
        };
        Ok(match self.sessions.ask(server, &handle, ask).await.flatten() {
            Some(mut failed) => {
                failed.extend(failed_parse);
                (SUCCESS, HashMap::from([("failed_barriers".to_string(), variant(failed))]))
            }
            None => (FAILED, Vardict::new()),
        })
    }

    async fn enable(
        &self,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        let (reply, answer) = oneshot::channel();
        self.sessions.tell_compositor(ToCompositor::InputCapture(InputCaptureRequest::Enable { session, reply }));
        Ok(if answer.await.unwrap_or(false) { (SUCCESS, Vardict::new()) } else { (FAILED, Vardict::new()) })
    }

    async fn disable(
        &self,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        let (reply, answer) = oneshot::channel();
        self.sessions.tell_compositor(ToCompositor::InputCapture(InputCaptureRequest::Disable { session, reply }));
        Ok(if answer.await.unwrap_or(false) { (SUCCESS, Vardict::new()) } else { (FAILED, Vardict::new()) })
    }

    async fn release(
        &self,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        if !self.sessions.is_open(&session) {
            return Ok((FAILED, Vardict::new()));
        }
        let activation_id = options.get("activation_id").and_then(|v| u32::try_from(v).ok());
        let cursor_position = options.get("cursor_position").and_then(|v| {
            let variant = Variant::try_from(v).ok()?;
            variant.downcast::<(f64, f64)>().ok()
        });
        let (reply, answer) = oneshot::channel();
        self.sessions.tell_compositor(ToCompositor::InputCapture(InputCaptureRequest::Release {
            session,
            activation_id,
            cursor_position,
            reply,
        }));
        Ok(if answer.await.unwrap_or(false) { (SUCCESS, Vardict::new()) } else { (FAILED, Vardict::new()) })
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
        self.sessions.tell_compositor(ToCompositor::InputCapture(InputCaptureRequest::ConnectToEis {
            session,
            reply,
        }));
        match answer.await {
            Ok(Ok(fd)) => Ok(fd.into()),
            Ok(Err(err)) => Err(zbus::fdo::Error::Failed(err)),
            Err(_) => Err(zbus::fdo::Error::Failed("compositor did not reply".into())),
        }
    }

    #[zbus(signal)]
    async fn disabled(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn zones_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn supported_capabilities(&self) -> u32 {
        SUPPORTED_CAPABILITIES
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// The barriers of a `SetPointerBarriers` call, and the non-zero ids of those without a position. At most
/// [`MAX_BARRIERS`]: more is an error (which also keeps `failed_barriers` short).
fn parse_barriers(barriers: &[Vardict]) -> Result<(Vec<RawBarrier>, Vec<u32>), String> {
    if barriers.len() > MAX_BARRIERS {
        return Err(format!("{} pointer barriers, at most {MAX_BARRIERS}", barriers.len()));
    }
    let mut parsed = Vec::with_capacity(barriers.len());
    let mut failed = Vec::new();
    for dict in barriers {
        let id = dict.get("barrier_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        let pos = dict.get("position").and_then(|v| {
            let variant = Variant::try_from(v).ok()?;
            variant.downcast::<(i32, i32, i32, i32)>().ok()
        });
        match pos {
            Some((x1, y1, x2, y2)) => parsed.push(RawBarrier { id, x1, y1, x2, y2 }),
            None if id != 0 => failed.push(id),
            None => {}
        }
    }
    Ok((parsed, failed))
}

pub async fn emit(connection: &Connection, signal: Signal) {
    let emitter = SignalEmitter::new(connection, OBJECT_PATH).expect("valid portal path");
    let path = |session: String| ObjectPath::try_from(session).expect("came as an object path");
    let result = match signal {
        Signal::Disabled { session } => InputCapturePortal::disabled(&emitter, path(session), HashMap::new()).await,
        Signal::Activated { session, activation_id, cursor_position, barrier_id } => {
            let options = HashMap::from([
                ("activation_id", Variant::from(activation_id)),
                ("cursor_position", Variant::from(cursor_position)),
                ("barrier_id", Variant::from(barrier_id)),
            ]);
            InputCapturePortal::activated(&emitter, path(session), options).await
        }
        Signal::Deactivated { session, activation_id, cursor_position } => {
            let options = HashMap::from([
                ("activation_id", Variant::from(activation_id)),
                ("cursor_position", Variant::from(cursor_position)),
            ]);
            InputCapturePortal::deactivated(&emitter, path(session), options).await
        }
        Signal::ZonesChanged { session } => {
            InputCapturePortal::zones_changed(&emitter, path(session), HashMap::new()).await
        }
    };
    if let Err(err) = result {
        tracing::warn!(%err, "cannot emit InputCapture signal");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn barrier(id: u32) -> Vardict {
        HashMap::from([
            ("barrier_id".to_string(), variant(id)),
            ("position".to_string(), variant((1280i32, 0i32, 1280i32, 719i32))),
        ])
    }

    #[test]
    fn parses_barriers_up_to_the_limit() {
        let mut list: Vec<Vardict> = (1..=MAX_BARRIERS as u32).map(barrier).collect();
        list.push(HashMap::from([("barrier_id".to_string(), variant(99u32))]));
        assert!(parse_barriers(&list).unwrap_err().contains("at most 64"));
        list.pop();
        list.pop();
        list.push(HashMap::from([("barrier_id".to_string(), variant(99u32))]));
        let (parsed, failed) = parse_barriers(&list).unwrap();
        assert_eq!(parsed.len(), MAX_BARRIERS - 1);
        assert_eq!(failed, [99]);
    }
}
