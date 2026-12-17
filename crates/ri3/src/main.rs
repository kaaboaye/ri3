//! ri3: an i3-compatible tiling Wayland compositor.

mod agent;
mod backend;
mod bars;
mod bindings;
mod config;
mod focus;
mod handlers;
mod input;
mod ipc;
mod layer_shell;
mod render;
mod state;
mod text;
mod windows;
mod xwayland;

use std::path::PathBuf;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::state::Ri3;

#[derive(Debug)]
pub struct Options {
    pub backend: BackendKind,
    /// Output sizes for the headless backend, e.g. `1920x1080,1280x720`.
    pub headless_outputs: Vec<(i32, i32)>,
    pub config: Option<PathBuf>,
    /// Command to start once the compositor is up (handy for tests).
    pub startup_command: Option<String>,
    /// Run as the agent session with this name (implies the nested backend unless another is given).
    pub agent: Option<String>,
    /// Where to create the IPC socket instead of the default per-process path.
    pub ipc_socket: Option<PathBuf>,
    /// Start Xwayland for X11 apps (on by default).
    pub xwayland: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Headless,
    Nested,
    Winit,
}

fn usage() -> ! {
    eprintln!(
        "usage: ri3 [--backend headless|nested|winit] [--headless-outputs WxH[,WxH…]] [-c CONFIG] [--exec COMMAND]\n\
         \x20          [--agent NAME] [--ipc-socket PATH] [--no-xwayland]"
    );
    std::process::exit(2);
}

fn parse_size(s: &str) -> Option<(i32, i32)> {
    let (w, h) = s.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

fn parse_options() -> Options {
    let mut options = Options {
        backend: if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
            BackendKind::Winit
        } else {
            BackendKind::Headless
        },
        headless_outputs: vec![(1920, 1080)],
        config: None,
        startup_command: None,
        agent: None,
        ipc_socket: None,
        xwayland: true,
    };
    let mut backend_given = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                backend_given = true;
                options.backend = match args.next().as_deref() {
                    Some("headless") => BackendKind::Headless,
                    Some("nested") => BackendKind::Nested,
                    Some("winit") => BackendKind::Winit,
                    _ => usage(),
                }
            }
            "--agent" => options.agent = Some(args.next().unwrap_or_else(|| usage())),
            "--ipc-socket" => options.ipc_socket = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--no-xwayland" => options.xwayland = false,
            "--headless-outputs" => {
                let spec = args.next().unwrap_or_else(|| usage());
                options.headless_outputs = spec.split(',').map(|s| parse_size(s).unwrap_or_else(|| usage())).collect();
            }
            "-c" | "--config" => options.config = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--exec" => options.startup_command = Some(args.next().unwrap_or_else(|| usage())),
            "-v" | "--version" => {
                println!("ri3 version {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => usage(),
        }
    }
    if options.agent.is_some() && !backend_given {
        options.backend = BackendKind::Nested;
    }
    options
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let options = parse_options();
    let mut event_loop: EventLoop<Ri3> = EventLoop::try_new()?;
    let display: Display<Ri3> = Display::new()?;
    let mut state = Ri3::new(&mut event_loop, display, &options)?;
    if options.xwayland {
        state.start_xwayland();
    }

    state.apply_layout();
    state.run_startup_execs(true);
    state.start_bars();
    if let Some(command) = &options.startup_command {
        state.spawn(command);
    }

    event_loop.run(None, &mut state, |state| state.after_dispatch())?;
    state.stop_bars();
    Ok(())
}
