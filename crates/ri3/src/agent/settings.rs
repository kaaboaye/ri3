//! The user's look inside a session: light or dark, accent color, fonts.
//!
//! Apps ask the portal for these, and which backend knows them is the user's choice (darkman, for example, which also runs
//! the user's scripts when it starts). So the session's portal gets a backend that asks the user's portal. This lives in
//! the session's first process: it alone has the address of the user's bus.

use std::collections::HashMap;
use std::pin::Pin;
use std::time::Duration;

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
    let builder = zbus::connection::Builder::address(sessions_bus);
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

/// Serves the settings of the portal on one bus to the portal on the other, on a thread of its own. Returns whether it
/// can, once apps may ask.
pub fn share(users_bus: String, sessions_bus: String) -> bool {
    let (ready, is_ready) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        zbus::block_on(async {
            let connected = connect(&users_bus, &sessions_bus).await;
            let _ = ready.send(connected.is_ok());
            match connected {
                Ok((session, users)) => {
                    if let Err(err) = follow(&session, &users).await {
                        tracing::info!(%err, "agent session: changes of the user's settings do not arrive");
                    }
                    std::future::pending::<()>().await
                }
                Err(err) => tracing::info!(%err, "agent session without the user's portal settings"),
            }
        });
    });
    is_ready.recv_timeout(PATIENCE).unwrap_or(false)
}
