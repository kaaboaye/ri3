//! ri3-bar: i3bar for ri3, a wlr-layer-shell panel speaking the i3 IPC and i3bar protocols.
//!
//! Started by ri3 (or anything i3-compatible with layer shell) as `ri3-bar --bar_id=<id> --socket=<path>`, it reads
//! its `bar {}` block over IPC, shows workspace buttons, the binding mode and the `status_command`'s output on
//! each configured output, and turns clicks into IPC commands or click events for the status command. The tray
//! shows StatusNotifierItem icons, what tray icons are on Wayland. It takes i3bar's command line, so
//! `i3bar_command` setups keep working.

mod app;
mod config;
mod draw;
mod ipc;
mod layout;
mod menu;
mod menu_draw;
mod popup;
mod protocol;
mod status;
mod tray;
mod tray_icons;
mod wayland;

use std::path::PathBuf;

use ri3_ipc::MessageType;
use ri3_ipc::reply::BarConfig;
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use wayland_client::Connection;
use wayland_client::globals::registry_queue_init;

use crate::app::App;
use crate::ipc::{Events, Ipc};

struct Args {
    bar_id: Option<String>,
    socket: Option<PathBuf>,
    transparency: bool,
}

fn usage(code: i32) -> ! {
    eprintln!("usage: ri3-bar [-b|--bar_id <id>] [-s|--socket <path>] [-t|--transparency] [-V|--verbose] [-h] [-v]");
    std::process::exit(code);
}

/// i3bar's options (getopt style: `--bar_id=x`, `--bar_id x`, `-b x`, `-bx`).
fn parse_args() -> Args {
    let mut args = Args { bar_id: None, socket: None, transparency: false };
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ if arg.len() > 2 && arg.starts_with('-') && !arg.starts_with("--") => (arg[..2].to_string(), Some(arg[2..].to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = || inline.clone().or_else(|| argv.next()).unwrap_or_else(|| usage(1));
        match flag.as_str() {
            "-b" | "--bar_id" => args.bar_id = Some(value()),
            "-s" | "--socket" => args.socket = Some(value().into()),
            "-t" | "--transparency" => args.transparency = true,
            "-V" | "--verbose" => {}
            "-v" | "--version" => {
                println!("ri3-bar version {} (i3bar 4.25 compatible)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => usage(0),
            _ => usage(1),
        }
    }
    args
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("ri3-bar: {message}");
    std::process::exit(1);
}

fn main() {
    let args = parse_args();
    // i3status picks its output format by its parent's process name; answer as i3bar.
    let _ = std::fs::write("/proc/self/comm", "i3bar");

    let socket = args
        .socket
        .or_else(|| std::env::var_os(ri3_ipc::SOCKET_ENV).map(PathBuf::from))
        .or_else(|| std::env::var_os(ri3_ipc::RI3_SOCKET_ENV).map(PathBuf::from))
        .unwrap_or_else(|| fail("no IPC socket: pass --socket or set I3SOCK"));
    let mut ipc = Ipc::connect(&socket).unwrap_or_else(|e| fail(format!("cannot connect to {}: {e}", socket.display())));

    // Without an id, like i3bar, take the first bar.
    let bar_id = match args.bar_id {
        Some(id) => id,
        None => {
            let ids: Vec<String> = ipc.request_json(MessageType::GetBarConfig, b"").unwrap_or_default();
            ids.into_iter().next().unwrap_or_else(|| fail("no bar configured"))
        }
    };
    let reply: serde_json::Value = ipc
        .request_json(MessageType::GetBarConfig, bar_id.as_bytes())
        .unwrap_or_else(|e| fail(format!("GET_BAR_CONFIG failed: {e}")));
    if reply["id"].is_null() {
        fail(format!("no bar with id {bar_id:?}"));
    }
    let config: BarConfig = serde_json::from_value(reply).unwrap_or_else(|e| fail(format!("bad bar config: {e}")));
    let outputs = ipc.request_json(MessageType::GetOutputs, b"").unwrap_or_default();
    let workspaces = ipc.request_json(MessageType::GetWorkspaces, b"").unwrap_or_default();
    let binding_mode: ri3_ipc::reply::BindingState =
        ipc.request_json(MessageType::GetBindingState, b"").unwrap_or_default();
    let mut events = Events::connect(&socket).unwrap_or_else(|e| fail(format!("cannot subscribe to events: {e}")));

    let conn = Connection::connect_to_env().unwrap_or_else(|e| fail(format!("cannot connect to Wayland: {e}")));
    let (globals, mut queue) = registry_queue_init::<App>(&conn).unwrap_or_else(|e| fail(e));
    let qh = queue.handle();
    let wl = wayland::Wl::new(&globals, &qh).unwrap_or_else(|e| fail(e));
    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new().unwrap_or_else(|e| fail(e));
    let mut app =
        App::new(event_loop.handle(), conn.clone(), ipc, config.clone(), args.transparency, wl, outputs, workspaces);
    if binding_mode.name != "default" && !binding_mode.name.is_empty() {
        app.binding_mode = Some((binding_mode.name, false));
    }
    // Learn the outputs' names before placing bars on them.
    for _ in 0..2 {
        queue.roundtrip(&mut app).unwrap_or_else(|e| fail(e));
    }
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).unwrap_or_else(|e| fail(e.error));

    let stream = events.stream.try_clone().unwrap_or_else(|e| fail(e));
    event_loop
        .handle()
        .insert_source(Generic::new(stream, Interest::READ, Mode::Level), move |_, _, app| {
            match events.read() {
                Some(messages) => {
                    for (event_type, payload) in messages {
                        app.event(event_type, &payload);
                    }
                }
                // i3 exited or restarted.
                None => app.exit = true,
            }
            Ok(PostAction::Continue)
        })
        .unwrap_or_else(|e| fail(e));

    app.apply_config(config);
    let signal = event_loop.get_signal();
    event_loop
        .run(None, &mut app, |app| {
            let _ = app.conn.flush();
            if app.exit {
                signal.stop();
            }
        })
        .unwrap_or_else(|e| fail(e));
    app.shutdown();
}
