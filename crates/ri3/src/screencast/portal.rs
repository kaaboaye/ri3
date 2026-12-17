//! The xdg-desktop-portal ScreenCast backend: `org.freedesktop.impl.portal.ScreenCast` on the session bus under
//! `org.freedesktop.impl.portal.desktop.ri3`. xdg-desktop-portal forwards apps' requests here (see
//! `contrib/ri3.portal` and `contrib/ri3-portals.conf`).
//!
//! The D-Bus side runs on a thread of its own and only translates: `Start` goes to the compositor, which
//! asks the user (or restores an earlier choice), starts the PipeWire streams and answers with their nodes.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures_channel::{mpsc, oneshot};
use futures_core::Stream;
use smithay::reexports::calloop::channel::Sender;
use zbus::object_server::SignalEmitter;
use zbus::{ObjectServer, OwnedObjectPath, OwnedVariant, Variant, interface};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.ri3";
const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// Source types (`AvailableSourceTypes`): monitors and windows. Groups are offered as windows.
pub const SOURCE_MONITOR: u32 = 1;
pub const SOURCE_WINDOW: u32 = 2;
/// Cursor modes (`AvailableCursorModes`): hidden or drawn into the frames.
pub const CURSOR_HIDDEN: u32 = 1;
pub const CURSOR_EMBEDDED: u32 = 2;

/// What an app asked for in `SelectSources`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceOptions {
    pub types: u32,
    pub multiple: bool,
    pub cursor_mode: u32,
    pub persist_mode: u32,
    /// ri3's private data from an earlier session's `restore_data`, if it is ours.
    pub restore: Option<String>,
}

impl Default for SourceOptions {
    fn default() -> SourceOptions {
        SourceOptions { types: SOURCE_MONITOR, multiple: false, cursor_mode: CURSOR_HIDDEN, persist_mode: 0, restore: None }
    }
}

/// One started PipeWire stream, as `Start` reports it.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub node_id: u32,
    pub id: String,
    pub size: (i32, i32),
    /// Only for monitors.
    pub position: Option<(i32, i32)>,
    pub source_type: u32,
}

#[derive(Debug)]
pub enum StartOutcome {
    Started { streams: Vec<StreamInfo>, persist_mode: u32, restore: Option<String> },
    Cancelled,
    Failed(String),
}

/// Requests from the portal thread to the compositor.
pub enum ToCompositor {
    Start { session: String, app_id: String, options: SourceOptions, reply: oneshot::Sender<StartOutcome> },
    /// The app (or xdg-desktop-portal) gave up waiting for `Start`.
    CancelStart { session: String },
    CloseSession { session: String },
}

/// Messages to the portal thread.
pub enum ToPortal {
    /// The compositor ended the session's casts (the window closed, the stream broke…): tell the app.
    SessionClosed(String),
    /// Unexport a session object.
    RemoveSession(String),
}

/// The compositor's end of the portal thread.
pub struct Portal {
    tx: mpsc::UnboundedSender<ToPortal>,
}

impl Portal {
    /// Starts serving the portal on the session bus. Without a session bus (tests, a bare console) the thread
    /// logs why and ends; screen casting is then simply unavailable.
    pub fn spawn(to_compositor: Sender<ToCompositor>) -> Portal {
        let (tx, rx) = mpsc::unbounded();
        let own = tx.clone();
        let spawned = std::thread::Builder::new().name("ri3-portal".into()).spawn(move || {
            if let Err(err) = zbus::block_on(run(to_compositor, own, rx)) {
                tracing::info!(%err, "screen cast portal not available");
            }
        });
        if let Err(err) = spawned {
            tracing::warn!(%err, "cannot start the screen cast portal thread");
        }
        Portal { tx }
    }

    pub fn session_closed(&self, session: &str) {
        let _ = self.tx.unbounded_send(ToPortal::SessionClosed(session.to_string()));
    }
}

async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> Option<T> {
    std::future::poll_fn(|cx| Pin::new(&mut *rx).poll_next(cx)).await
}

async fn run(
    to_compositor: Sender<ToCompositor>,
    to_self: mpsc::UnboundedSender<ToPortal>,
    mut rx: mpsc::UnboundedReceiver<ToPortal>,
) -> zbus::Result<()> {
    let sessions: Sessions = Arc::default();
    let screencast = ScreenCastPortal { to_compositor, to_self, sessions: sessions.clone() };
    let connection =
        zbus::connection::Builder::session().name(BUS_NAME).serve_at(OBJECT_PATH, screencast).build().await?;
    tracing::info!(name = BUS_NAME, "screen cast portal on the session bus");
    let server = connection.object_server();
    while let Some(message) = next(&mut rx).await {
        match message {
            ToPortal::SessionClosed(path) => {
                if let Ok(iface) = server.interface::<_, PortalSession>(path.as_str()).await {
                    let _ = PortalSession::closed(iface.signal_emitter()).await;
                }
                let _ = server.remove::<PortalSession, _>(path.as_str()).await;
                sessions.lock().unwrap().remove(&path);
            }
            ToPortal::RemoveSession(path) => {
                let _ = server.remove::<PortalSession, _>(path.as_str()).await;
                sessions.lock().unwrap().remove(&path);
            }
        }
    }
    Ok(())
}

/// What each session's `SelectSources` asked for, by session handle.
type Sessions = Arc<Mutex<HashMap<String, SourceOptions>>>;

type Vardict = HashMap<String, OwnedVariant>;

fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).expect("plain values convert")
}

struct ScreenCastPortal {
    to_compositor: Sender<ToCompositor>,
    to_self: mpsc::UnboundedSender<ToPortal>,
    sessions: Sessions,
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCastPortal {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Vardict,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> (u32, Vardict) {
        let path = session_handle.to_string();
        tracing::info!(session = %path, app = %app_id, "screen cast session");
        let session = PortalSession {
            path: path.clone(),
            to_compositor: self.to_compositor.clone(),
            to_self: self.to_self.clone(),
        };
        if let Err(err) = server.at(session_handle.as_ref(), session).await {
            tracing::warn!(%err, "cannot export the screen cast session");
            return (2, Vardict::new());
        }
        self.sessions.lock().unwrap().insert(path.clone(), SourceOptions::default());
        (0, HashMap::from([("session_id".to_string(), variant(path))]))
    }

    async fn select_sources(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Vardict,
    ) -> (u32, Vardict) {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(session) = sessions.get_mut(session_handle.as_str()) else { return (2, Vardict::new()) };
        *session = parse_source_options(&options);
        tracing::debug!(?session, "screen cast sources");
        (0, Vardict::new())
    }

    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Vardict,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> (u32, Vardict) {
        let session = session_handle.to_string();
        let Some(options) = self.sessions.lock().unwrap().get(&session).cloned() else {
            return (2, Vardict::new());
        };
        let (reply, outcome) = oneshot::channel();
        let request = PortalRequest { session: session.clone(), to_compositor: self.to_compositor.clone() };
        let exported = server.at(handle.as_ref(), request).await.is_ok();
        let sent = self.to_compositor.send(ToCompositor::Start { session: session.clone(), app_id, options, reply });
        let outcome = match sent {
            Ok(()) => outcome.await.unwrap_or(StartOutcome::Cancelled),
            Err(_) => StartOutcome::Failed("compositor gone".into()),
        };
        if exported {
            let _ = server.remove::<PortalRequest, _>(handle.as_ref()).await;
        }
        match outcome {
            StartOutcome::Started { streams, persist_mode, restore } => {
                let mut results = Vardict::new();
                let streams: Vec<(u32, HashMap<String, OwnedVariant>)> =
                    streams.into_iter().map(|s| (s.node_id, stream_properties(&s))).collect();
                results.insert("streams".into(), variant(streams));
                results.insert("persist_mode".into(), variant(persist_mode));
                if let Some(data) = restore.filter(|_| persist_mode != 0) {
                    results.insert("restore_data".into(), variant(("ri3", 1u32, Variant::from(data))));
                }
                (0, results)
            }
            StartOutcome::Cancelled => (1, Vardict::new()),
            StartOutcome::Failed(err) => {
                tracing::warn!(%err, "screen cast failed to start");
                (2, Vardict::new())
            }
        }
    }

    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        SOURCE_MONITOR | SOURCE_WINDOW
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        CURSOR_HIDDEN | CURSOR_EMBEDDED
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        5
    }
}

fn stream_properties(stream: &StreamInfo) -> HashMap<String, OwnedVariant> {
    let mut props = HashMap::from([
        ("id".to_string(), variant(stream.id.clone())),
        ("size".to_string(), variant(stream.size)),
        ("source_type".to_string(), variant(stream.source_type)),
        ("mapping_id".to_string(), variant(stream.id.clone())),
    ]);
    if let Some(position) = stream.position {
        props.insert("position".to_string(), variant(position));
    }
    props
}

/// `SelectSources` options; unknown or mistyped entries keep their defaults.
pub fn parse_source_options(options: &Vardict) -> SourceOptions {
    let mut out = SourceOptions::default();
    let u32_of = |key: &str| options.get(key).and_then(|v| u32::try_from(v).ok());
    if let Some(types) = u32_of("types") {
        out.types = types;
    }
    if let Some(multiple) = options.get("multiple").and_then(|v| bool::try_from(v).ok()) {
        out.multiple = multiple;
    }
    if let Some(mode) = u32_of("cursor_mode") {
        out.cursor_mode = mode;
    }
    if let Some(mode) = u32_of("persist_mode") {
        out.persist_mode = mode;
    }
    out.restore = options.get("restore_data").and_then(restore_payload);
    out
}

/// ri3's private data from `restore_data` (`(suv)`): vendor `ri3`, version 1, a string.
fn restore_payload(value: &OwnedVariant) -> Option<String> {
    let variant = Variant::try_from(value).ok()?;
    let (vendor, version, data): (String, u32, OwnedVariant) = variant.downcast().ok()?;
    if vendor != "ri3" || version != 1 {
        return None;
    }
    let mut data = Variant::try_from(&data).ok()?;
    while let Variant::Variant(inner) = data {
        data = *inner;
    }
    String::try_from(data).ok()
}

/// A screen cast session: closing it ends its streams.
struct PortalSession {
    path: String,
    to_compositor: Sender<ToCompositor>,
    to_self: mpsc::UnboundedSender<ToPortal>,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl PortalSession {
    async fn close(&self) {
        tracing::info!(session = %self.path, "screen cast session closed by the app");
        let _ = self.to_compositor.send(ToCompositor::CloseSession { session: self.path.clone() });
        let _ = self.to_self.unbounded_send(ToPortal::RemoveSession(self.path.clone()));
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

/// The pending `Start` call: closing it cancels the picker.
struct PortalRequest {
    session: String,
    to_compositor: Sender<ToCompositor>,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl PortalRequest {
    async fn close(&self) {
        let _ = self.to_compositor.send(ToCompositor::CancelStart { session: self.session.clone() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_options_with_restore_data() {
        let restore = variant(("ri3", 1u32, Variant::from("{\"kind\":\"output\"}")));
        assert_eq!(Variant::try_from(&restore).unwrap().value_signature().to_string(), "(suv)");
        let options = HashMap::from([
            ("types".to_string(), variant(3u32)),
            ("multiple".to_string(), variant(false)),
            ("cursor_mode".to_string(), variant(2u32)),
            ("persist_mode".to_string(), variant(2u32)),
            ("restore_data".to_string(), restore),
        ]);
        let parsed = parse_source_options(&options);
        assert_eq!(parsed.types, 3);
        assert_eq!(parsed.cursor_mode, CURSOR_EMBEDDED);
        assert_eq!(parsed.persist_mode, 2);
        assert_eq!(parsed.restore.as_deref(), Some("{\"kind\":\"output\"}"));
    }

    #[test]
    fn foreign_restore_data_is_ignored() {
        let restore = variant(("GNOME", 1u32, Variant::from("x")));
        let options = HashMap::from([("restore_data".to_string(), restore)]);
        assert_eq!(parse_source_options(&options), SourceOptions::default());
        assert_eq!(parse_source_options(&HashMap::new()).types, SOURCE_MONITOR);
    }
}
