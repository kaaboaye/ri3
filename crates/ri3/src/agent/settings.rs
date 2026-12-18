//! The user's look inside a session: light or dark, accent color, fonts.
//!
//! Apps ask the portal for these, and which backend knows them is the user's choice (darkman, for example, which also runs
//! the user's scripts when it starts). So the session's portal gets a backend that asks the user's portal. This lives in
//! the session's first process: it alone has the address of the user's bus.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use futures_channel::oneshot;
use futures_core::Stream;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, OwnedVariant, Proxy, Variant, interface};

pub const BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.ri3session";
const OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const INTERFACE: &str = "org.freedesktop.portal.Settings";

/// The user's portal may have to start first, but the session's does not wait for long.
const PATIENCE: Duration = Duration::from_secs(3);

struct Settings {
    users: Proxy<'static>,
}

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    /// The settings in `namespaces`; nothing if the user has no portal.
    async fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedVariant>> {
        self.users.call("ReadAll", &(namespaces,)).await.unwrap_or_default()
    }

    async fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedVariant> {
        let mut all = self.read_all(vec![namespace.clone()]).await;
        let value = all.get_mut(&namespace).and_then(|settings| settings.remove(&key));
        value.ok_or_else(|| zbus::fdo::Error::Failed("Requested setting not found".into()))
    }

    #[zbus(signal)]
    async fn setting_changed(emitter: &SignalEmitter<'_>, namespace: &str, key: &str, value: Variant<'_>) -> zbus::Result<()>;

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

async fn connect(users_bus: &str, sessions_bus: &str) -> zbus::Result<(Connection, Proxy<'static>)> {
    let users = zbus::connection::Builder::address(users_bus).method_timeout(PATIENCE).build().await?;
    let users = Proxy::new(&users, PORTAL, OBJECT_PATH, INTERFACE).await?;
    let settings = Settings { users: users.clone() };
    let builder = zbus::connection::Builder::address(sessions_bus).method_timeout(PATIENCE);
    Ok((builder.name(BUS_NAME).serve_at(OBJECT_PATH, settings).build().await?, users))
}

/// Passes on what changes.
async fn follow(session: &Connection, users: &Proxy<'static>) -> zbus::Result<()> {
    let settings = session.object_server().interface::<_, Settings>(OBJECT_PATH).await?;
    let mut changes = users.receive_signal("SettingChanged").await?;
    while let Some(change) = std::future::poll_fn(|cx| Pin::new(&mut changes).poll_next(cx)).await {
        let body = change.body();
        if let Ok((namespace, key, value)) = body.deserialize::<(String, String, Variant)>() {
            let _ = Settings::setting_changed(settings.signal_emitter(), &namespace, &key, value).await;
        }
    }
    Ok(())
}

/// Resolves `fut` unless `stop` fires first.
async fn until_stopped<T>(fut: impl Future<Output = T>, stop: &mut oneshot::Receiver<()>) -> Option<T> {
    let mut fut = std::pin::pin!(fut);
    std::future::poll_fn(|cx| {
        if Pin::new(&mut *stop).poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        fut.as_mut().poll(cx).map(Some)
    })
    .await
}

/// The running settings bridge. Dropping it releases the bus name and closes its connections before the session's bus
/// is stopped.
pub struct Bridge {
    stop: Option<oneshot::Sender<()>>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Bridge {
    /// Stops the bridge and waits until its connections are closed.
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(done) = self.done.take()
            && done.recv_timeout(PATIENCE).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Serves the settings of the portal on one bus to the portal on the other, on a thread of its own. Waits until apps
/// may ask (or gives up); drop the returned [`Bridge`] before stopping `sessions_bus`.
pub fn share(users_bus: String, sessions_bus: String) -> Bridge {
    let (ready, is_ready) = std::sync::mpsc::channel();
    let (stop_tx, mut stop_rx) = oneshot::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        zbus::block_on(async {
            let connected = until_stopped(connect(&users_bus, &sessions_bus), &mut stop_rx).await;
            let _ = ready.send(matches!(connected, Some(Ok(_))));
            match connected {
                Some(Ok((session, users))) => {
                    if let Some(result) = until_stopped(follow(&session, &users), &mut stop_rx).await {
                        if let Err(err) = result {
                            tracing::info!(%err, "agent session: changes of the user's settings do not arrive");
                        }
                        let _ = (&mut stop_rx).await;
                    }
                    let _ = session.release_name(BUS_NAME).await;
                    let _ = session.close().await;
                    let _ = users.connection().clone().close().await;
                }
                Some(Err(err)) => tracing::info!(%err, "agent session without the user's portal settings"),
                None => {}
            }
        });
        let _ = done_tx.send(());
    });
    let _ = is_ready.recv_timeout(PATIENCE);
    Bridge { stop: Some(stop_tx), done: Some(done_rx), thread: Some(thread) }
}
