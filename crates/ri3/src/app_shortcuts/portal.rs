//! The GlobalShortcuts interface of ri3's portal backend (see [`crate::portal`]), version 2.

use std::collections::HashMap;

use futures_channel::oneshot;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectPath, ObjectServer, OwnedObjectPath, OwnedVariant, Variant, interface};

use crate::portal::{CANCELLED, FAILED, OBJECT_PATH, Response, SUCCESS, Sessions, ToCompositor, Vardict, variant};

/// A shortcut as an app asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub id: String,
    pub description: String,
    /// The keys the app proposes, as it wrote them.
    pub preferred: Option<String>,
}

/// A shortcut as the app is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub id: String,
    pub description: String,
    /// What to press, for people. Empty if there is nothing.
    pub trigger: String,
}

pub enum ShortcutsRequest {
    /// A new session of an app, made by the frontend with this unique name.
    Create { session: String, app_id: String, frontend: String },
    Bind(BindRequest),
    List { session: String, reply: oneshot::Sender<Vec<Bound>> },
    /// The app wants the user to see and change the keys.
    Configure { session: String },
}

/// A `BindShortcuts` call, which may wait for the user.
pub struct BindRequest {
    /// The request object, by which the app can cancel it.
    pub handle: String,
    pub session: String,
    pub shortcuts: Vec<Wanted>,
    /// Dropped without an answer if the user says no.
    pub reply: oneshot::Sender<Vec<Bound>>,
}

/// What an app hears of its session.
pub enum Signal {
    Activated { session: String, id: String, time: u64, activation_token: String },
    Deactivated { session: String, id: String, time: u64 },
    Changed { session: String, shortcuts: Vec<Bound> },
}

pub struct ShortcutsPortal {
    sessions: Sessions,
}

impl ShortcutsPortal {
    pub fn new(sessions: Sessions) -> ShortcutsPortal {
        ShortcutsPortal { sessions }
    }
}

type ShortcutList = Vec<(String, HashMap<String, OwnedVariant>)>;

#[interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
impl ShortcutsPortal {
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
        tracing::info!(session = %session_handle, app = %app_id, "shortcuts session");
        if !self.sessions.add(server, &session_handle).await {
            return Ok((FAILED, Vardict::new()));
        }
        let frontend = header.sender().map(|name| name.to_string()).unwrap_or_default();
        let session = session_handle.to_string();
        self.sessions.tell_compositor(ToCompositor::Shortcuts(ShortcutsRequest::Create { session, app_id, frontend }));
        Ok((SUCCESS, Vardict::new()))
    }

    #[allow(clippy::too_many_arguments, reason = "D-Bus signature of GlobalShortcuts.BindShortcuts")]
    async fn bind_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: ShortcutList,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        if !self.sessions.is_open(session_handle.as_str()) {
            return Ok((FAILED, Vardict::new()));
        }
        let shortcuts = wanted(shortcuts);
        let bind = |reply| {
            let (handle, session) = (handle.to_string(), session_handle.to_string());
            ToCompositor::Shortcuts(ShortcutsRequest::Bind(BindRequest { handle, session, shortcuts, reply }))
        };
        Ok(match self.sessions.ask(server, &handle, bind).await {
            Some(bound) => (SUCCESS, results(bound)),
            None => (CANCELLED, Vardict::new()),
        })
    }

    async fn list_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        if !self.sessions.is_open(session_handle.as_str()) {
            return Ok((FAILED, Vardict::new()));
        }
        let list = |reply| ToCompositor::Shortcuts(ShortcutsRequest::List { session: session_handle.to_string(), reply });
        Ok(match self.sessions.ask(server, &handle, list).await {
            Some(bound) => (SUCCESS, results(bound)),
            None => (FAILED, Vardict::new()),
        })
    }

    async fn configure_shortcuts(
        &self,
        session_handle: OwnedObjectPath,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        let session = session_handle.to_string();
        self.sessions.tell_compositor(ToCompositor::Shortcuts(ShortcutsRequest::Configure { session }));
        Ok(())
    }

    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<&str, Variant<'_>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn shortcuts_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: ObjectPath<'_>,
        shortcuts: ShortcutList,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

fn wanted(shortcuts: ShortcutList) -> Vec<Wanted> {
    let text = |properties: &HashMap<String, OwnedVariant>, name: &str| {
        properties.get(name).and_then(|v| <&str>::try_from(v).ok()).filter(|s| !s.is_empty()).map(str::to_string)
    };
    let wanted = shortcuts.into_iter().map(|(id, properties)| Wanted {
        description: text(&properties, "description").unwrap_or_else(|| id.clone()),
        preferred: text(&properties, "preferred_trigger"),
        id,
    });
    wanted.collect()
}

fn list(shortcuts: Vec<Bound>) -> ShortcutList {
    let properties = |s: &Bound| {
        HashMap::from([
            ("description".to_string(), variant(s.description.as_str())),
            ("trigger_description".to_string(), variant(s.trigger.as_str())),
        ])
    };
    shortcuts.into_iter().map(|s| (s.id.clone(), properties(&s))).collect()
}

fn results(shortcuts: Vec<Bound>) -> Vardict {
    HashMap::from([("shortcuts".to_string(), variant(list(shortcuts)))])
}

/// Sends a signal of this interface.
pub async fn emit(connection: &Connection, signal: Signal) {
    let emitter = SignalEmitter::new(connection, OBJECT_PATH).expect("a valid path");
    let path = |session: String| ObjectPath::try_from(session).expect("it came as a path");
    let result = match signal {
        Signal::Activated { session, id, time, activation_token } => {
            let options = HashMap::from([("activation_token", Variant::from(activation_token))]);
            ShortcutsPortal::activated(&emitter, path(session), &id, time, options).await
        }
        Signal::Deactivated { session, id, time } => {
            ShortcutsPortal::deactivated(&emitter, path(session), &id, time, HashMap::new()).await
        }
        Signal::Changed { session, shortcuts } => {
            ShortcutsPortal::shortcuts_changed(&emitter, path(session), list(shortcuts)).await
        }
    };
    if let Err(err) = result {
        tracing::warn!(%err, "cannot tell an app about its shortcut");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_apps_ask_for() {
        let shortcuts = vec![
            (
                "talk".to_string(),
                HashMap::from([
                    ("description".to_string(), variant("Talk while held")),
                    ("preferred_trigger".to_string(), variant("Scroll_Lock")),
                ]),
            ),
            ("plain".to_string(), HashMap::new()),
        ];
        let shortcuts = wanted(shortcuts);
        assert_eq!(shortcuts[0].description, "Talk while held");
        assert_eq!(shortcuts[0].preferred.as_deref(), Some("Scroll_Lock"));
        assert_eq!(shortcuts[1], Wanted { id: "plain".into(), description: "plain".into(), preferred: None });
    }

    #[test]
    fn answers_have_the_signature_of_the_interface() {
        let bound = Bound { id: "talk".into(), description: "Talk".into(), trigger: "Scroll Lock".into() };
        let results = results(vec![bound]);
        let shortcuts = Variant::try_from(&results["shortcuts"]).unwrap();
        assert_eq!(shortcuts.value_signature().to_string(), "a(sa{sv})");
    }
}
