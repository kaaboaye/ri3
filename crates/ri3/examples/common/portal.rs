//! Talking to xdg-desktop-portal like an app does, for the examples that are clients of it.

use std::collections::HashMap;
use std::pin::Pin;

use futures_core::Stream;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

pub const DEST: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";

pub type Vardict = HashMap<String, OwnedVariant>;

pub async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

/// Tells the portal which app this is. `APP_ID.desktop` has to exist. Not for programs in a sandbox: the portal knows them.
#[allow(dead_code, reason = "not every client needs a name")]
pub async fn register(conn: &Connection, app_id: &str) -> zbus::Result<()> {
    let registry = Some("org.freedesktop.host.portal.Registry");
    conn.call_method(Some(DEST), PATH, registry, "Register", &(app_id, HashMap::<&str, Variant>::new())).await?;
    Ok(())
}

/// Calls a portal method that answers through a Request object's `Response` signal. `token` has to be the `handle_token`
/// in the method's options.
pub async fn request(
    conn: &Connection,
    interface: &str,
    method: &str,
    token: &str,
    body: impl serde::Serialize + zbus::DynamicType,
) -> zbus::Result<(u32, Vardict)> {
    let sender = conn.unique_name().unwrap().trim_start_matches(':').replace('.', "_");
    let path = format!("{PATH}/request/{sender}/{token}");
    let proxy = zbus::Proxy::new(conn, DEST, path.as_str(), "org.freedesktop.portal.Request").await?;
    let mut responses = proxy.receive_signal("Response").await?;
    let _: OwnedObjectPath = conn.call_method(Some(DEST), PATH, Some(interface), method, &body).await?.body().deserialize()?;
    let message = next(&mut responses).await.ok_or_else(|| zbus::Error::Failure("no response".into()))?;
    message.body().deserialize()
}
