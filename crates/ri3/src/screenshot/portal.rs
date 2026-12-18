//! The Screenshot interface of ri3's portal backend (see [`crate::portal`]), version 2: pictures and colors of the screen.
//! (Version 3 lets apps say whether they want the screen, a window or an area. GTK 3 and 4 pick colors with version 2
//! only, and with them Firefox and everything else that uses their color chooser.)
//!
//! Who agrees to a picture: for an app that wants the whole screen right away, the frontend has asked the user, once per
//! app, and says so (`permission_store_checked`). In all other cases the user chooses on the screen what the app gets.

use std::collections::HashMap;

use futures_channel::oneshot;
use zbus::{ObjectServer, OwnedObjectPath, OwnedVariant, interface};

use crate::portal::{CANCELLED, FAILED, Response, SUCCESS, Sessions, ToCompositor, Vardict, variant};

/// A `Screenshot` call.
pub struct ShotRequest {
    /// The request object, by which the app can cancel it.
    pub handle: String,
    pub app_id: String,
    /// The user has not agreed yet, or is to choose.
    pub ask: bool,
    pub reply: oneshot::Sender<Outcome<String>>,
}

/// A `PickColor` call.
pub struct ColorRequest {
    pub handle: String,
    pub app_id: String,
    pub reply: oneshot::Sender<Outcome<[u8; 3]>>,
}

#[derive(Debug)]
pub enum Outcome<T> {
    Done(T),
    /// The user said no.
    Cancelled,
    Failed(String),
}

pub struct ScreenshotPortal {
    sessions: Sessions,
}

impl ScreenshotPortal {
    pub fn new(sessions: Sessions) -> ScreenshotPortal {
        ScreenshotPortal { sessions }
    }
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl ScreenshotPortal {
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let ask = has_to_ask(&options);
        let request = |reply| ToCompositor::Screenshot(ShotRequest { handle: handle.to_string(), app_id, ask, reply });
        let outcome = self.sessions.ask(server, &handle, request).await;
        Ok(answer(outcome, |uri| ("uri", variant(uri))))
    }

    async fn pick_color(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: Vardict,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> zbus::fdo::Result<Response> {
        self.sessions.require_frontend(&header).await?;
        let request = |reply| ToCompositor::Color(ColorRequest { handle: handle.to_string(), app_id, reply });
        let outcome = self.sessions.ask(server, &handle, request).await;
        Ok(answer(outcome, |[r, g, b]| ("color", variant((f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0)))))
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

/// Whether the user is still to be asked.
fn has_to_ask(options: &Vardict) -> bool {
    let on = |name: &str| options.get(name).and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
    on("interactive") || !on("permission_store_checked")
}

fn answer<T>(outcome: Option<Outcome<T>>, result: impl FnOnce(T) -> (&'static str, OwnedVariant)) -> Response {
    match outcome {
        Some(Outcome::Done(value)) => {
            let (name, value) = result(value);
            (SUCCESS, HashMap::from([(name.to_string(), value)]))
        }
        Some(Outcome::Cancelled) | None => (CANCELLED, Vardict::new()),
        Some(Outcome::Failed(err)) => {
            tracing::warn!(%err, "no screenshot");
            (FAILED, Vardict::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_unless_the_user_agreed_before() {
        let asks = |names: &[&str]| has_to_ask(&names.iter().map(|name| (name.to_string(), variant(true))).collect());
        assert!(asks(&[]), "a frontend that does not say it asked");
        assert!(!asks(&["permission_store_checked"]));
        // The frontend says it checked for interactive requests too, but leaves the question to ri3.
        assert!(asks(&["permission_store_checked", "interactive"]));
    }

    #[test]
    fn colors_are_three_doubles() {
        let (code, results) = answer(Some(Outcome::Done([255u8, 0, 51])), |[r, g, b]| {
            ("color", variant((f64::from(r) / 255.0, f64::from(g) / 255.0, f64::from(b) / 255.0)))
        });
        assert_eq!(code, SUCCESS);
        let color = zbus::Variant::try_from(&results["color"]).unwrap();
        assert_eq!(color.value_signature().to_string(), "(ddd)");
    }
}
