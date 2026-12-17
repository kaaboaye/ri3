//! An app with global shortcuts for end-to-end tests, and an example of what a push-to-talk program does: it talks to the
//! *frontend* portal (`org.freedesktop.portal.GlobalShortcuts` on `org.freedesktop.portal.Desktop`) only.
//!
//!     shortcuts_client APP_ID [--list] [--configure] [ID=DESCRIPTION[=KEYS]]…
//!
//! APP_ID.desktop has to exist: that is how the portal knows apps that do not run in a sandbox. Prints one line for
//! everything that happens: `bound ID [KEYS] DESCRIPTION` for each shortcut, `ready`, then `pressed ID TIME` (with
//! `token` if it may raise a window), `released ID TIME`, `changed ID [KEYS]`, `closed`. `--list` asks what it has
//! instead of binding anything, `--configure` asks for the window to change the keys. Runs until its standard input
//! ends. Exits with 1 if the portal refused, saying `refused CODE`.

use std::collections::HashMap;
use std::io::Read;
use std::pin::Pin;
use std::task::Poll;

use futures_core::Stream;
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";

type Vardict = HashMap<String, OwnedVariant>;
type ShortcutList = Vec<(String, Vardict)>;

fn say(line: String) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

async fn next<S: Stream + Unpin>(stream: &mut S) -> Option<S::Item> {
    std::future::poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

/// Calls a portal method that answers through a Request object's `Response` signal.
async fn request(conn: &Connection, method: &str, token: &str, body: impl serde::Serialize + zbus::DynamicType) -> zbus::Result<(u32, Vardict)> {
    let sender = conn.unique_name().unwrap().trim_start_matches(':').replace('.', "_");
    let path = format!("{PATH}/request/{sender}/{token}");
    let proxy = zbus::Proxy::new(conn, DEST, path.as_str(), "org.freedesktop.portal.Request").await?;
    let mut responses = proxy.receive_signal("Response").await?;
    let _: OwnedObjectPath = conn.call_method(Some(DEST), PATH, Some(SHORTCUTS), method, &body).await?.body().deserialize()?;
    let message = next(&mut responses).await.ok_or_else(|| zbus::Error::Failure("no response".into()))?;
    message.body().deserialize()
}

fn text(properties: &Vardict, name: &str) -> String {
    properties.get(name).and_then(|v| <&str>::try_from(v).ok()).unwrap_or_default().to_string()
}

fn list(results: &Vardict) -> ShortcutList {
    results.get("shortcuts").and_then(|v| v.try_clone().ok()?.try_into().ok()).unwrap_or_default()
}

async fn run() -> zbus::Result<i32> {
    let mut args = std::env::args().skip(1);
    let app_id = args.next().expect("APP_ID");
    let (options, shortcuts): (Vec<String>, Vec<String>) = args.partition(|a| a.starts_with("--"));
    let option = |name: &str| options.iter().any(|o| o == name);

    let conn = Connection::session().await?;
    let registry = Some("org.freedesktop.host.portal.Registry");
    conn.call_method(Some(DEST), PATH, registry, "Register", &(&app_id, HashMap::<&str, Variant>::new())).await?;

    let portal = zbus::Proxy::new(&conn, DEST, PATH, SHORTCUTS).await?;
    let mut signals = portal.receive_all_signals().await?;
    let session = HashMap::from([("handle_token", Variant::from("create")), ("session_handle_token", Variant::from("shortcuts"))]);
    let (code, results) = request(&conn, "CreateSession", "create", (session,)).await?;
    if code != 0 {
        say(format!("refused {code}"));
        return Ok(1);
    }
    let session = OwnedObjectPath::try_from(text(&results, "session_handle")).expect("a path");
    let watched = zbus::Proxy::new(&conn, DEST, session.as_str(), "org.freedesktop.portal.Session").await?;
    let mut closed = watched.receive_signal("Closed").await?;

    let token = HashMap::from([("handle_token", Variant::from("bind"))]);
    let (code, results) = if option("--list") {
        request(&conn, "ListShortcuts", "bind", (&session, token)).await?
    } else {
        let wanted: Vec<(&str, HashMap<&str, Variant>)> = shortcuts
            .iter()
            .map(|shortcut| {
                let mut parts = shortcut.splitn(3, '=');
                let id = parts.next().expect("ID");
                let description = parts.next().map(|d| ("description", Variant::from(d)));
                let keys = parts.next().map(|k| ("preferred_trigger", Variant::from(k)));
                (id, description.into_iter().chain(keys).collect())
            })
            .collect();
        request(&conn, "BindShortcuts", "bind", (&session, wanted, "", token)).await?
    };
    if code != 0 {
        say(format!("refused {code}"));
    }
    for (id, properties) in list(&results) {
        say(format!("bound {id} [{}] {}", text(&properties, "trigger_description"), text(&properties, "description")));
    }
    if option("--configure") {
        let options = HashMap::<&str, Variant>::new();
        conn.call_method(Some(DEST), PATH, Some(SHORTCUTS), "ConfigureShortcuts", &(&session, "", options)).await?;
    }
    say("ready".into());

    loop {
        let message = std::future::poll_fn(|cx| {
            if let Poll::Ready(Some(_)) = Pin::new(&mut closed).poll_next(cx) {
                return Poll::Ready(None);
            }
            Pin::new(&mut signals).poll_next(cx)
        });
        let Some(message) = message.await else {
            say("closed".into());
            return Ok(0);
        };
        let signal = message.header().member().map(|m| m.to_string()).unwrap_or_default();
        match signal.as_str() {
            "Activated" | "Deactivated" => {
                let (from, id, time, options): (OwnedObjectPath, String, u64, Vardict) = message.body().deserialize()?;
                let what = if signal == "Activated" { "pressed" } else { "released" };
                let token = if text(&options, "activation_token").is_empty() { "" } else { " token" };
                let other = if from == session { "" } else { " of another session" };
                say(format!("{what} {id} {time}{token}{other}"));
            }
            "ShortcutsChanged" => {
                let (_, shortcuts): (OwnedObjectPath, ShortcutList) = message.body().deserialize()?;
                let shown: Vec<String> =
                    shortcuts.iter().map(|(id, p)| format!("{id} [{}]", text(p, "trigger_description"))).collect();
                say(format!("changed {}", shown.join(", ")));
            }
            _ => {}
        }
    }
}

fn main() {
    // Like an app whose connection goes away with it.
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    match zbus::block_on(run()) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            say(format!("error {err}"));
            std::process::exit(1);
        }
    }
}
