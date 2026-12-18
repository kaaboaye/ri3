//! ri3 as a backend of xdg-desktop-portal: one connection to the session bus under
//! `org.freedesktop.impl.portal.desktop.ri3` with an interface for each thing ri3 does for apps. xdg-desktop-portal (the
//! frontend) forwards their requests here (see `contrib/ri3.portal` and `contrib/ri3-portals.conf`).
//!
//! - ScreenCast, in `screencast/portal.rs`
//! - Screenshot, in `screenshot/portal.rs`
//! - GlobalShortcuts, in `app_shortcuts/portal.rs`
//! - RemoteDesktop, in `remote_desktop/portal.rs`
//! - InputCapture, in `input_capture/portal.rs`
//!
//! The D-Bus side runs on a thread of its own and only translates: requests go to the compositor, which asks the user and
//! answers.
//!
//! The frontend knows a session by its path and talks to whoever has the bus name. It does not notice that ri3 was
//! replaced, so sessions ri3 can continue survive a restart: the next ri3 offers them at the same paths.

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use futures_channel::{mpsc, oneshot};
use futures_core::Stream;
use smithay::reexports::calloop::channel::{Channel, Event as ChannelEvent, Sender};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, ObjectServer, OwnedObjectPath, OwnedVariant, Variant, interface};

use crate::app_shortcuts::portal::{self as shortcuts, ShortcutsPortal, ShortcutsRequest};
use crate::input_capture::portal::{self as input_capture, InputCapturePortal, InputCaptureRequest};
use crate::remote_desktop::portal::{RemoteDesktopPortal, RemoteDesktopRequest};
use crate::screencast::portal::{ScreenCastPortal, StartRequest};
use crate::screenshot::portal::{ColorRequest, ScreenshotPortal, ShotRequest};
use crate::state::Ri3;

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.ri3";
pub const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
/// The frontend's name.
const FRONTEND: &str = "org.freedesktop.portal.Desktop";

/// How long ri3 waits at its end until the apps were told. Takes less than a millisecond if the bus is well.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(100);

/// What methods answer: 0 is success, 1 the user said no, 2 anything else that went wrong.
pub type Response = (u32, Vardict);
pub const SUCCESS: u32 = 0;
pub const CANCELLED: u32 = 1;
pub const FAILED: u32 = 2;

pub type Vardict = HashMap<String, OwnedVariant>;

pub fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    OwnedVariant::try_from(value.into()).expect("plain values convert")
}

/// Requests from the portal thread to the compositor.
pub enum ToCompositor {
    Cast(StartRequest),
    Screenshot(ShotRequest),
    Color(ColorRequest),
    Shortcuts(ShortcutsRequest),
    RemoteDesktop(RemoteDesktopRequest),
    InputCapture(InputCaptureRequest),
    /// The app (or the frontend) gave up waiting for the answer to this request.
    CancelRequest { handle: String },
    /// The app closed the session, or is gone.
    CloseSession { session: String },
    /// The frontend with this unique name is gone, and with it the sessions it made.
    FrontendGone { name: String },
    /// There is no portal (anymore).
    Unavailable,
}

/// Messages to the portal thread.
pub enum ToPortal {
    /// The compositor ended a session: tell the app.
    SessionClosed(String),
    /// Unexport a session object.
    RemoveSession(String),
    Shortcuts(shortcuts::Signal),
    InputCapture(input_capture::Signal),
    /// Everything before this was sent.
    Flush(std::sync::mpsc::Sender<()>),
}

/// A session of the ri3 before this one, which the frontend still knows.
pub struct RestoredSession {
    pub handle: String,
    /// The unique name of the frontend that made it.
    pub frontend: String,
}

/// The compositor's end of the portal thread.
pub struct Portal {
    tx: mpsc::UnboundedSender<ToPortal>,
}

impl Portal {
    /// Starts serving the portals on the session bus. Without one (tests, a bare console) the thread logs why and ends.
    fn spawn(to_compositor: Sender<ToCompositor>, restored: Vec<RestoredSession>) -> Portal {
        let (tx, rx) = mpsc::unbounded();
        let own = tx.clone();
        let spawned = std::thread::Builder::new().name("ri3-portal".into()).spawn(move || {
            if let Err(err) = zbus::block_on(run(to_compositor.clone(), own, rx, restored)) {
                tracing::info!(%err, "desktop portals not available");
            }
            let _ = to_compositor.send(ToCompositor::Unavailable);
        });
        if let Err(err) = spawned {
            tracing::warn!(%err, "cannot start the portal thread");
        }
        Portal { tx }
    }

    pub fn send(&self, message: ToPortal) {
        let _ = self.tx.unbounded_send(message);
    }

    /// Waits until everything sent so far is on the bus.
    fn flush(&self) {
        let (done, sent) = std::sync::mpsc::channel();
        self.send(ToPortal::Flush(done));
        let _ = sent.recv_timeout(FLUSH_TIMEOUT);
    }
}

impl Ri3 {
    /// Offers the portals on the session bus. The user's session only: an agent session has no screen to share with apps
    /// outside, and its apps no business with the user's keys.
    pub fn start_portals(&mut self) {
        if self.agent_name.is_some() {
            return;
        }
        let (tx, channel): (_, Channel<ToCompositor>) = smithay::reexports::calloop::channel::channel();
        let inserted = self.loop_handle.insert_source(channel, |event, _, state| {
            if let ChannelEvent::Msg(message) = event {
                state.portal_request(message);
            }
        });
        if let Err(err) = inserted {
            tracing::warn!(%err, "cannot listen to the portal thread");
            return;
        }
        self.portal = Some(Portal::spawn(tx, self.app_shortcuts.restored_sessions()));
        self.announce_restored_shortcuts();
    }

    fn portal_request(&mut self, message: ToCompositor) {
        match message {
            ToCompositor::Cast(request) => self.screencast_start(request),
            ToCompositor::Shortcuts(request) => self.shortcuts_request(request),
            ToCompositor::Screenshot(request) => self.screenshot_request(request),
            ToCompositor::Color(request) => self.color_request(request),
            ToCompositor::RemoteDesktop(request) => self.remote_desktop_request(request),
            ToCompositor::InputCapture(request) => self.input_capture_request(request),
            ToCompositor::CancelRequest { handle } => {
                self.cancel_waiting_screenshots(&handle);
                self.cancel_questions(|q| q.handle() == handle);
            }
            ToCompositor::CloseSession { session } => {
                self.cancel_questions(|q| q.session() == Some(&session));
                self.close_casts(&session);
                self.close_remote_desktop(&session);
                self.close_input_capture(&session);
                self.app_shortcuts.close_sessions(|s| s.handle == session);
            }
            ToCompositor::FrontendGone { name } => {
                tracing::info!("xdg-desktop-portal is gone");
                // Nobody waits for the answers anymore. Screen casts go on: their streams do not need it.
                self.cancel_questions(|_| true);
                self.end_all_remote_desktop("xdg-desktop-portal is gone", false);
                self.end_all_input_capture("xdg-desktop-portal is gone", false);
                self.app_shortcuts.close_sessions(|s| s.frontend == name);
            }
            ToCompositor::Unavailable => {
                self.end_all_remote_desktop("desktop portal unavailable", false);
                self.end_all_input_capture("desktop portal unavailable", false);
                self.app_shortcuts.close_sessions(|_| true);
            }
        }
    }

    pub fn tell_portal(&self, message: ToPortal) {
        if let Some(portal) = &self.portal {
            portal.send(message);
        }
    }

    /// ri3 ends. Apps whose sessions the next ri3 does not continue are told, so they can register again.
    pub fn end_portals(&mut self) {
        self.release_shortcuts();
        // RemoteDesktop and InputCapture hold EIS sockets and active input grabs that end with this process,
        // so always terminate them cleanly with `Closed` even across `./update` restarts.
        let reason = if self.restarting { "ri3 restarts" } else { "ri3 exits" };
        self.end_all_remote_desktop(reason, false);
        self.end_all_input_capture(reason, false);
        if !self.restarting {
            self.end_casts("ri3 exits");
            self.end_shortcut_sessions();
            self.delete_screenshots();
        }
        if let Some(portal) = &self.portal {
            portal.flush();
        }
    }
}

/// What the portal thread waits for.
enum Event {
    Message(ToPortal),
    /// This owner of the frontend's name is gone.
    FrontendGone(String),
    End,
}

async fn run(
    to_compositor: Sender<ToCompositor>,
    to_self: mpsc::UnboundedSender<ToPortal>,
    mut rx: mpsc::UnboundedReceiver<ToPortal>,
    restored: Vec<RestoredSession>,
) -> zbus::Result<()> {
    let sessions = Sessions {
        to_compositor: to_compositor.clone(),
        to_self,
        open: Arc::default(),
        frontend: Arc::default(),
        connection: Arc::new(OnceLock::new()),
    };
    let cast_sources = Arc::default();
    let mut builder = zbus::connection::Builder::session()
        .serve_at(OBJECT_PATH, ScreenCastPortal::new(sessions.clone(), Arc::clone(&cast_sources)))
        .serve_at(OBJECT_PATH, ScreenshotPortal::new(sessions.clone()))
        .serve_at(OBJECT_PATH, ShortcutsPortal::new(sessions.clone()))
        .serve_at(OBJECT_PATH, RemoteDesktopPortal::new(sessions.clone(), cast_sources))
        .serve_at(OBJECT_PATH, InputCapturePortal::new(sessions.clone()));
    for session in &restored {
        builder = builder.serve_at(session.handle.as_str(), sessions.object(&session.handle));
    }
    let connection = builder.name(BUS_NAME).build().await?;
    let _ = sessions.connection.set(connection.clone());
    tracing::info!(name = BUS_NAME, "desktop portals on the session bus");

    let bus = zbus::fdo::DBusProxy::new(&connection).await?;
    let mut owners = bus.receive_name_owner_changed_with_args(&[(0, FRONTEND)]).await?;
    if let Ok(name) = zbus::names::BusName::try_from(FRONTEND) {
        let current = bus.get_name_owner(name).await.ok().map(|owner| owner.to_string());
        sessions.set_frontend(current);
    }
    for session in &restored {
        // The frontend closes sessions of apps that are gone. It could not while no ri3 was there.
        if !is_connected(&bus, &session.frontend).await || !app_is_connected(&bus, &session.handle).await {
            let _ = to_compositor.send(ToCompositor::CloseSession { session: session.handle.clone() });
            sessions.remove(connection.object_server(), &session.handle).await;
        }
    }

    loop {
        let event = std::future::poll_fn(|cx| {
            if let Poll::Ready(message) = Pin::new(&mut rx).poll_next(cx) {
                return Poll::Ready(message.map_or(Event::End, Event::Message));
            }
            while let Poll::Ready(change) = Pin::new(&mut owners).poll_next(cx) {
                let Some(change) = change else { return Poll::Ready(Event::End) };
                if let Ok(args) = change.args() {
                    let current = args.new_owner().as_ref().map(|name| name.to_string());
                    sessions.set_frontend(current);
                    if let Some(gone) = args.old_owner().as_ref().map(|name| name.to_string()) {
                        return Poll::Ready(Event::FrontendGone(gone));
                    }
                }
            }
            Poll::Pending
        });
        let message = match event.await {
            Event::Message(message) => message,
            Event::FrontendGone(name) => {
                let _ = to_compositor.send(ToCompositor::FrontendGone { name });
                continue;
            }
            Event::End => return Ok(()),
        };
        match message {
            ToPortal::SessionClosed(path) => {
                if let Ok(iface) = connection.object_server().interface::<_, PortalSession>(path.as_str()).await {
                    let _ = PortalSession::closed(iface.signal_emitter()).await;
                }
                sessions.remove(connection.object_server(), &path).await;
            }
            ToPortal::RemoveSession(path) => sessions.remove(connection.object_server(), &path).await,
            ToPortal::Shortcuts(signal) => shortcuts::emit(&connection, signal).await,
            ToPortal::InputCapture(signal) => input_capture::emit(&connection, signal).await,
            ToPortal::Flush(done) => drop(done.send(())),
        }
    }
}

async fn is_connected(bus: &zbus::fdo::DBusProxy<'_>, name: &str) -> bool {
    let Ok(name) = zbus::names::BusName::try_from(name) else { return false };
    bus.name_has_owner(name).await.unwrap_or(false)
}

/// Whether the app a session belongs to is on the bus. The frontend puts the app's unique name into the path:
/// `/org/freedesktop/portal/desktop/session/1_42/token` is `:1.42`.
async fn app_is_connected(bus: &zbus::fdo::DBusProxy<'_>, handle: &str) -> bool {
    match app_of_session(handle) {
        Some(name) => is_connected(bus, &name).await,
        None => true,
    }
}

fn app_of_session(handle: &str) -> Option<String> {
    let app = handle.strip_prefix(OBJECT_PATH)?.strip_prefix("/session/")?.split('/').next()?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    app.split('_').all(digits).then(|| format!(":{}", app.replace('_', ".")))
}

/// Minimum interval between D-Bus `GetNameOwner` refreshes on a cache miss, so rogue callers cannot amplify D-Bus load.
const FRONTEND_REFRESH_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct FrontendOwner {
    owner: Option<String>,
    last_refresh: Option<Instant>,
}

/// The session objects, and the way to the compositor. Shared by the interfaces.
#[derive(Clone)]
pub struct Sessions {
    to_compositor: Sender<ToCompositor>,
    to_self: mpsc::UnboundedSender<ToPortal>,
    open: Arc<Mutex<HashSet<String>>>,
    frontend: Arc<Mutex<FrontendOwner>>,
    connection: Arc<OnceLock<Connection>>,
}

impl Sessions {
    fn set_frontend(&self, owner: Option<String>) {
        let mut state = self.frontend.lock().unwrap();
        state.owner = owner.filter(|s| !s.is_empty());
        state.last_refresh = Some(Instant::now());
    }

    fn matches_cached_frontend(&self, sender: Option<&str>) -> bool {
        let Some(sender) = sender else { return false };
        self.frontend.lock().unwrap().owner.as_deref() == Some(sender)
    }

    /// Rejects any `org.freedesktop.impl.portal.*` call not sent by the current owner of
    /// `org.freedesktop.portal.Desktop`. Without this check, any process on the session bus (e.g. a Flatpak with
    /// `--socket=session-bus`) could call backend methods directly, spoof `app_id`, or close/hijack sessions.
    pub async fn require_frontend(&self, header: &zbus::message::Header<'_>) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        if self.matches_cached_frontend(sender) {
            return Ok(());
        }
        // Handle the brief window where xdg-desktop-portal just claimed the name before NameOwnerChanged was read.
        let should_refresh = {
            let mut state = self.frontend.lock().unwrap();
            let due = state.owner.is_none()
                || state.last_refresh.is_none_or(|at| at.elapsed() >= FRONTEND_REFRESH_INTERVAL);
            if due {
                state.last_refresh = Some(Instant::now());
            }
            due
        };
        if should_refresh
            && let Some(conn) = self.connection.get()
            && let Ok(bus) = zbus::fdo::DBusProxy::new(conn).await
            && let Ok(name) = zbus::names::BusName::try_from(FRONTEND)
        {
            let owner = bus.get_name_owner(name).await.ok().map(|n| n.to_string());
            self.set_frontend(owner);
            if self.matches_cached_frontend(sender) {
                return Ok(());
            }
        }
        tracing::warn!(sender = sender.unwrap_or("<none>"), "rejected impl.portal call not from xdg-desktop-portal");
        Err(zbus::fdo::Error::AccessDenied("only org.freedesktop.portal.Desktop may call portal backends".into()))
    }

    fn object(&self, path: &str) -> PortalSession {
        self.open.lock().unwrap().insert(path.to_string());
        PortalSession { path: path.to_string(), sessions: self.clone() }
    }

    /// Exports a new session.
    pub async fn add(&self, server: &ObjectServer, path: &OwnedObjectPath) -> bool {
        match server.at(path.as_ref(), self.object(path.as_str())).await {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(%err, "cannot export a portal session");
                self.open.lock().unwrap().remove(path.as_str());
                false
            }
        }
    }

    pub async fn remove(&self, server: &ObjectServer, path: &str) {
        let _ = server.remove::<PortalSession, _>(path).await;
        self.open.lock().unwrap().remove(path);
    }

    pub fn is_open(&self, path: &str) -> bool {
        self.open.lock().unwrap().contains(path)
    }

    pub fn tell_compositor(&self, message: ToCompositor) {
        let _ = self.to_compositor.send(message);
    }

    /// Sends the compositor the request `make` builds around a place for the answer, and waits for that. Meanwhile the
    /// app can cancel it through the Request object at `handle`. `None` if it was dropped without an answer.
    pub async fn ask<T>(
        &self,
        server: &ObjectServer,
        handle: &OwnedObjectPath,
        make: impl FnOnce(oneshot::Sender<T>) -> ToCompositor,
    ) -> Option<T> {
        let request = PortalRequest { handle: handle.to_string(), sessions: self.clone() };
        let exported = server.at(handle.as_ref(), request).await.is_ok();
        let (reply, answer) = oneshot::channel();
        self.tell_compositor(make(reply));
        let answer = answer.await.ok();
        if exported {
            let _ = server.remove::<PortalRequest, _>(handle.as_ref()).await;
        }
        answer
    }
}

/// Something an app keeps open: a screen cast, its shortcuts.
struct PortalSession {
    path: String,
    sessions: Sessions,
}

#[interface(name = "org.freedesktop.impl.portal.Session")]
impl PortalSession {
    async fn close(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        tracing::info!(session = %self.path, "portal session closed by the app");
        self.sessions.tell_compositor(ToCompositor::CloseSession { session: self.path.clone() });
        let _ = self.sessions.to_self.unbounded_send(ToPortal::RemoveSession(self.path.clone()));
        Ok(())
    }

    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

/// A call that waits for the user: closing it takes the question off the screen.
struct PortalRequest {
    handle: String,
    sessions: Sessions,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl PortalRequest {
    async fn close(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> zbus::fdo::Result<()> {
        self.sessions.require_frontend(&header).await?;
        self.sessions.tell_compositor(ToCompositor::CancelRequest { handle: self.handle.clone() });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_behind_a_session() {
        let app = |path: &str| app_of_session(&format!("/org/freedesktop/portal/desktop/{path}"));
        assert_eq!(app("session/1_42/token"), Some(":1.42".into()));
        assert_eq!(app("session/1_42/token/t123"), Some(":1.42".into()));
        assert_eq!(app("session/one/token"), None);
        assert_eq!(app("request/1_42/token"), None);
    }

    #[test]
    fn frontend_owner_check_matches_only_current_owner() {
        let (tx, _rx) = smithay::reexports::calloop::channel::channel();
        let (to_self, _) = mpsc::unbounded();
        let sessions = Sessions {
            to_compositor: tx,
            to_self,
            open: Arc::default(),
            frontend: Arc::default(),
            connection: Arc::new(OnceLock::new()),
        };
        assert!(!sessions.matches_cached_frontend(Some(":1.10")));
        assert!(!sessions.matches_cached_frontend(None));

        sessions.set_frontend(Some(":1.10".into()));
        assert!(sessions.matches_cached_frontend(Some(":1.10")));
        assert!(!sessions.matches_cached_frontend(Some(":1.11")));

        sessions.set_frontend(Some(String::new()));
        assert!(!sessions.matches_cached_frontend(Some(":1.10")));

        sessions.set_frontend(Some(":1.20".into()));
        assert!(sessions.matches_cached_frontend(Some(":1.20")));
    }
}
