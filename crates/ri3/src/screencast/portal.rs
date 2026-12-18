//! The ScreenCast interface of ri3's portal backend (see [`crate::portal`]): `Start` goes to the compositor, which
//! asks the user (or restores an earlier choice), starts the PipeWire streams and answers with their nodes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use zbus::{ObjectServer, OwnedObjectPath, OwnedVariant, Variant, interface};

use crate::portal::{CANCELLED, FAILED, Response, SUCCESS, Sessions, ToCompositor, Vardict, variant};
use crate::portal_grants::MAX_RESTORE_DATA;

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

/// A `Start` call waiting for the user's choice.
pub struct StartRequest {
    /// The request object, by which the app can cancel it.
    pub handle: String,
    pub session: String,
    pub app_id: String,
    pub options: SourceOptions,
    pub reply: oneshot::Sender<StartOutcome>,
}

pub struct ScreenCastPortal {
    sessions: Sessions,
    /// What each session's `SelectSources` asked for, by session handle (shared with RemoteDesktop).
    sources: Arc<Mutex<HashMap<String, SourceOptions>>>,
}

impl ScreenCastPortal {
    pub fn new(sessions: Sessions, sources: Arc<Mutex<HashMap<String, SourceOptions>>>) -> ScreenCastPortal {
        ScreenCastPortal { sessions, sources }
    }
}

#[interface(name = "org.freedesktop.impl.portal.ScreenCast")]
impl ScreenCastPortal {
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
        tracing::info!(session = %path, app = %app_id, "screen cast session");
        if !self.sessions.add(server, &session_handle).await {
            return Ok((FAILED, Vardict::new()));
        }
        let mut sources = self.sources.lock().unwrap();
        sources.retain(|session, _| self.sessions.is_open(session));
        sources.insert(path.clone(), SourceOptions::default());
        Ok((SUCCESS, HashMap::from([("session_id".to_string(), variant(path))])))
    }

    async fn select_sources(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let path = session_handle.to_string();
        if !self.sessions.is_open(&path) {
            return Ok((FAILED, Vardict::new()));
        }
        let mut sources = self.sources.lock().unwrap();
        sources.retain(|session, _| self.sessions.is_open(session));
        let parsed = parse_source_options(&options);
        tracing::debug!(session = %path, ?parsed, "screen cast sources");
        sources.insert(path, parsed);
        Ok((SUCCESS, Vardict::new()))
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of ScreenCast.Start")]
    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        let options = self.sources.lock().unwrap().get(&session).cloned();
        let Some(options) = options.filter(|_| self.sessions.is_open(&session)) else { return Ok((FAILED, Vardict::new())) };
        let start = |reply| {
            ToCompositor::Cast(StartRequest { handle: handle.to_string(), session, app_id, options, reply })
        };
        Ok(match self.sessions.ask(server, &handle, start).await.unwrap_or(StartOutcome::Cancelled) {
            StartOutcome::Started { streams, persist_mode, restore } => {
                let mut results = Vardict::new();
                let streams: Vec<(u32, HashMap<String, OwnedVariant>)> =
                    streams.into_iter().map(|s| (s.node_id, stream_properties(&s))).collect();
                results.insert("streams".into(), variant(streams));
                results.insert("persist_mode".into(), variant(persist_mode));
                if let Some(data) = restore.filter(|_| persist_mode != 0) {
                    results.insert("restore_data".into(), variant(("ri3", 1u32, Variant::from(data))));
                }
                (SUCCESS, results)
            }
            StartOutcome::Cancelled => (CANCELLED, Vardict::new()),
            StartOutcome::Failed(err) => {
                tracing::warn!(%err, "screen cast failed to start");
                (FAILED, Vardict::new())
            }
        })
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

pub fn stream_properties(stream: &StreamInfo) -> HashMap<String, OwnedVariant> {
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

/// ri3's private data from `restore_data` (`(suv)`): vendor `ri3`, version 1, a string of at most
/// [`MAX_RESTORE_DATA`] bytes.
pub fn restore_payload(value: &OwnedVariant) -> Option<String> {
    let variant = Variant::try_from(value).ok()?;
    let (vendor, version, data): (String, u32, OwnedVariant) = variant.downcast().ok()?;
    if vendor != "ri3" || version != 1 {
        return None;
    }
    let mut data = Variant::try_from(&data).ok()?;
    while let Variant::Variant(inner) = data {
        data = *inner;
    }
    String::try_from(data).ok().filter(|data| data.len() <= MAX_RESTORE_DATA)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_data_too_long_is_not_read() {
        let restore = |data: String| variant(("ri3", 1u32, Variant::from(data)));
        assert!(restore_payload(&restore("x".repeat(MAX_RESTORE_DATA))).is_some());
        assert!(restore_payload(&restore("x".repeat(MAX_RESTORE_DATA + 1))).is_none());
    }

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
