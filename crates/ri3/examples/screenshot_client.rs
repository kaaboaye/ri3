//! An app that wants pictures and colors of the screen, for end-to-end tests. It asks the *frontend* portal
//! (`org.freedesktop.portal.Screenshot`), like any app.
//!
//!     screenshot_client [--app ID] shot [--interactive] [--copy FILE]
//!     screenshot_client [--app ID] color
//!     screenshot_client version
//!
//! Prints `uri URI`, `color RRGGBB`, `refused CODE` or `error TEXT`. `--copy` copies the picture, reading it the way the
//! app has to: through the address it got. `--app` tells the portal which app this is (ID.desktop has to exist); in a
//! sandbox it knows.

#[path = "common/portal.rs"]
mod portal;

use std::collections::HashMap;

use zbus::{Connection, Variant};

use portal::{DEST, PATH, register, request};

const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";

/// The path of a `file://` address.
fn path(uri: &str) -> std::path::PathBuf {
    let text = uri.strip_prefix("file://").expect("a file").as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%' {
            bytes.push(u8::from_str_radix(std::str::from_utf8(&text[i + 1..i + 3]).unwrap(), 16).expect("two digits"));
            i += 3;
        } else {
            bytes.push(text[i]);
            i += 1;
        }
    }
    <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes).into()
}

async fn run() -> zbus::Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut command, mut app, mut copy) = (String::new(), None, None);
    let mut options = HashMap::from([("handle_token", Variant::from("shot"))]);
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("a value");
        match arg.as_str() {
            "--app" => app = Some(value()),
            "--interactive" => drop(options.insert("interactive", Variant::from(true))),
            "--copy" => copy = Some(value()),
            _ => command = arg,
        }
    }
    let conn = Connection::session().await?;
    if let Some(app) = app {
        register(&conn, &app).await?;
    }
    let method = match command.as_str() {
        "shot" => "Screenshot",
        "color" => "PickColor",
        "version" => {
            let proxy = zbus::Proxy::new(&conn, DEST, PATH, SCREENSHOT).await?;
            let version: u32 = proxy.get_property("version").await?;
            println!("version {version}");
            return Ok(());
        }
        _ => panic!("shot, color or version"),
    };
    let (code, results) = request(&conn, SCREENSHOT, method, "shot", ("", options)).await?;
    if code != 0 {
        println!("refused {code}");
        return Ok(());
    }
    if let Some(uri) = results.get("uri").and_then(|v| <&str>::try_from(v).ok()) {
        println!("uri {uri}");
        if let Some(copy) = copy {
            std::fs::copy(path(uri), copy).expect("the picture can be read");
        }
    }
    if let Some(color) = results.get("color").and_then(|v| v.try_clone().ok()) {
        let (r, g, b): (f64, f64, f64) = color.try_into()?;
        let byte = |v: f64| (v * 255.0).round() as u8;
        println!("color {:02x}{:02x}{:02x}", byte(r), byte(g), byte(b));
    }
    Ok(())
}

fn main() {
    if let Err(err) = zbus::block_on(run()) {
        println!("error {err}");
    }
}
