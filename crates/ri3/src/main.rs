//! ri3: an i3-compatible tiling Wayland compositor.

mod above;
mod agent;
mod app_shortcuts;
mod backend;
mod bars;
mod bindings;
mod closing;
mod config;
mod crash;
mod desktop;
mod drag;
mod eis;
mod environment;
mod ewmh;
mod ext_workspace;
mod fences;
mod focus;
mod gamma;
mod foreign_toplevel;
mod frames;
mod guide;
mod handlers;
mod handover;
mod input;
mod input_capture;
mod input_config;
mod input_method;
mod icons;
mod ipc;
mod layer_shell;
mod layout;
mod lock;
mod mouse;
mod nagbar;
mod output_management;
mod output_power;
mod pacing;
mod outputs;
mod pointer_focus;
mod popups;
mod portal;
mod portal_grants;
mod prepare;
mod prompt;
mod protocols;
mod remote_desktop;
mod render;
mod restart;
mod screencast;
mod screencopy;
mod screenshot;
mod session_management;
mod shortcuts;
mod stall;
mod stand_ins;
mod state;
mod tablet;
mod text;
mod tearing_control;
mod text_input;
mod timer;
mod timings;
mod toplevel_drag;
mod security;
mod virtual_keyboard;
mod virtual_pointer;
mod watchdog;
mod windows;
mod x11_keymap;
mod xwayland;

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use crate::backend::Backend;
use crate::state::Ri3;

#[derive(Debug)]
pub struct Options {
    pub backend: BackendKind,
    /// Output sizes for the headless backend, e.g. `1920x1080,1280x720`.
    pub headless_outputs: Vec<(i32, i32)>,
    pub config: Option<PathBuf>,
    /// Only check the config and exit.
    pub check_config: bool,
    /// Command to start once the compositor is up (handy for tests).
    pub startup_command: Option<String>,
    /// Run as the agent session with this name (implies the nested backend unless another is given).
    pub agent: Option<String>,
    /// The process that looks after this agent session, if it was started by one.
    pub supervisor: Option<i32>,
    /// Be that process for the agent session with this name (see `agent::supervisor`).
    pub agent_session: Option<String>,
    /// Where to create the IPC socket instead of the default per-process path.
    pub ipc_socket: Option<PathBuf>,
    /// Start Xwayland for X11 apps (on by default).
    pub xwayland: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Headless,
    /// Headless, drawn by a GPU's render node.
    HeadlessGpu,
    Nested,
    Winit,
    /// Real hardware: DRM/KMS, libinput, a libseat session.
    Udev,
}

const USAGE: &str = "\
usage: ri3 [--backend udev|headless|headless-gpu|nested|winit] [--headless-outputs WxH[,WxH…]] [-c CONFIG] [--exec COMMAND]
           [--agent NAME] [--ipc-socket PATH] [--no-xwayland]
       ri3 [-c CONFIG] -C    check the config
       ri3 --guide           how to work in a ri3 session, for AI agents and scripts";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn parse_size(s: &str) -> Option<(i32, i32)> {
    let (w, h) = s.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// Whether ri3 was started on a virtual terminal (from a text console or a display manager), where it should
/// take over the seat.
fn on_vt() -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").ok();
    let stdin = std::fs::read_link("/proc/self/fd/0").ok();
    is_vt_session(session_type.as_deref(), std::env::var_os("XDG_VTNR").is_some(), stdin.as_deref())
}

/// A logind session on a VT (SSH logins are tty sessions too, but only VT sessions get `XDG_VTNR`), or a
/// console login whose stdin is `/dev/ttyN`.
fn is_vt_session(session_type: Option<&str>, has_vtnr: bool, stdin: Option<&std::path::Path>) -> bool {
    let vt_session = matches!(session_type, Some("tty" | "wayland")) && has_vtnr;
    let vt_stdin = stdin
        .and_then(|p| p.to_str())
        .and_then(|p| p.strip_prefix("/dev/tty"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    vt_session || vt_stdin
}

/// The backend when none is given: a window inside a running session, the hardware on a VT, else headless.
fn default_backend() -> BackendKind {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        BackendKind::Winit
    } else if on_vt() {
        BackendKind::Udev
    } else {
        BackendKind::Headless
    }
}

fn parse_options() -> Options {
    let mut options = Options {
        backend: default_backend(),
        headless_outputs: vec![(1920, 1080)],
        config: None,
        check_config: false,
        startup_command: None,
        agent: None,
        supervisor: None,
        agent_session: None,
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
                    Some("headless-gpu") => BackendKind::HeadlessGpu,
                    Some("nested") => BackendKind::Nested,
                    Some("winit") => BackendKind::Winit,
                    Some("udev") => BackendKind::Udev,
                    _ => usage(),
                }
            }
            "--agent" => options.agent = Some(args.next().unwrap_or_else(|| usage())),
            "--supervisor" => options.supervisor = args.next().and_then(|pid| pid.parse().ok()),
            "--agent-session" => options.agent_session = Some(args.next().unwrap_or_else(|| usage())),
            "--ipc-socket" => options.ipc_socket = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--no-xwayland" => options.xwayland = false,
            "--headless-outputs" => {
                let spec = args.next().unwrap_or_else(|| usage());
                options.headless_outputs = spec.split(',').map(|s| parse_size(s).unwrap_or_else(|| usage())).collect();
            }
            "-c" | "--config" => options.config = Some(args.next().unwrap_or_else(|| usage()).into()),
            "-C" => options.check_config = true,
            "--exec" => options.startup_command = Some(args.next().unwrap_or_else(|| usage())),
            "-v" | "--version" => {
                println!("ri3 version {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--guide" => {
                print!("{}", guide::TEXT);
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("ri3 is a Wayland compositor that works like i3.\n\n{USAGE}{}", ri3_ipc::guide_hint());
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

/// The file ri3 was started from. After an update that is the new version.
pub fn program() -> std::io::Result<PathBuf> {
    let path = std::env::current_exe()?;
    // What Linux says about a file that was replaced.
    let replaced = path.to_str().and_then(|p| p.strip_suffix(" (deleted)")).map(PathBuf::from);
    Ok(replaced.unwrap_or(path))
}

fn main() -> ExitCode {
    // ri3-session may start it under another name.
    let _ = smithay::reexports::rustix::thread::set_name(c"ri3");
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let colors = std::io::stderr().is_terminal();
    // Never waits for whoever reads the log, see `ri3_keeper::log`.
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(ri3_keeper::log::stderr).with_ansi(colors).init();
    std::panic::set_hook(Box::new(|panic| {
        let thread = std::thread::current();
        let mut text = format!("thread '{}' {panic}\n", thread.name().unwrap_or("?"));
        let backtrace = std::backtrace::Backtrace::capture();
        if backtrace.status() == std::backtrace::BacktraceStatus::Captured {
            text += &format!("{backtrace}\n");
        }
        ri3_keeper::log::stderr().line(text.as_bytes());
    }));

    let options = parse_options();
    if options.check_config {
        return if config::check(options.config.as_deref()) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    let result = match (&options.agent_session, &options.ipc_socket) {
        (Some(name), Some(socket)) => agent::supervisor::run(name, socket, options.xwayland).map_err(Into::into),
        (Some(_), None) => usage(),
        _ => run(&options),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // Everything (including the seat session, which gives the VT back) is dropped by now.
        Err(err) => {
            tracing::error!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run(options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    ri3_keeper::x11::on_slow_wait(stall::slow_x11_wait);
    let keeper = restart::Keeper::from_environment();
    if keeper.is_some() {
        crash::end_quickly();
    }
    let waits = keeper.as_ref().is_some_and(|k| k.waits);
    let prepared = prepare::Prepared::new(options, waits);
    let mut event_loop: EventLoop<Ri3> = EventLoop::try_new()?;
    let display: Display<Ri3> = Display::new()?;
    let globals = state::Globals::new(&display, &event_loop.handle(), options, keeper.as_ref(), &prepared.config.config)?;
    if let Some(keeper) = keeper.as_ref().filter(|_| waits) {
        keeper.wait_for_turn()?;
    }
    let mut steps = Steps::new();
    let xwayland = options.xwayland;
    let mut state = Ri3::new(&mut event_loop, display, globals, options, keeper, prepared)?;
    let restored = state.restore();
    state.apply_input_config();
    steps.done("state");
    state.wait_for_session(&mut event_loop)?;
    steps.done("session");
    state.start_backend()?;
    state.configure_outputs();
    steps.done("monitors");
    // In a thread of its own, while ri3 gets ready and the apps come back.
    state.start_input()?;
    if !restored {
        state.tree.focus_initial_output(&ri3_tree::Owner::User);
    }
    // After a restart once the programs are back, see `crate::gamma`.
    if state.handover.is_none() {
        state.reset_unclaimed_gamma();
    }
    if xwayland || state.keeper.is_some() {
        state.watchdog = watchdog::Watchdog::start(state.keeper.as_ref());
        if let Some(watchdog) = &state.watchdog {
            event_loop.handle().insert_source(watchdog.heartbeat(), |_, _, _| ())?;
        }
    }
    if xwayland {
        state.start_xwayland();
    }
    state.export_session_env();
    state.clean_up_sessions();

    state.apply_layout();
    if state.handover.is_some() {
        state.load_title_icons();
    }
    steps.done("layout");
    // Before the config's commands, which may start the portal service: it asks ri3 only once what it can do.
    state.start_portals();
    state.run_startup_execs(!restored);
    steps.done("execs");
    state.start_bars();
    state.show_config_errors();
    state.show_notice();
    if let Some(command) = options.startup_command.as_ref().filter(|_| !restored) {
        state.spawn(command);
    }
    steps.done("bars");
    // ri3-session gives the apps back once ri3 says it is ready, and waits a second for their windows' sizes. So ri3 says
    // so only right before its event loop answers them: once 0.8 to 1.3 s passed in between on the developer's desktop,
    // and a window whose size did not come in time was shown without it. A panel that drew meanwhile was ended for that
    // (ri3-bar on 2026-12-20, see `ri3_keeper::connection`).
    state.listen_to_keeper()?;
    steps.done("ready");
    if state.keeper.is_some() {
        steps.log_if_slow();
    }
    state.start_handover();

    event_loop.run(None, &mut state, |state| state.after_dispatch())?;
    state.sync_xdg_sessions();
    state.session_management.save_if_dirty();
    state.end_portals();
    state.stop_nagbars();
    if state.restarting {
        state.stop_foreign_bars();
        // Closing everything in order would take the picture off the monitors.
        if let Backend::Udev(udev) = &mut state.backend {
            udev.leave_pictures();
            std::mem::forget(state);
        }
    } else {
        state.stop_bars();
        // Nothing that ri3 started is left to use it.
        if let Some(dir) = &state.stand_ins {
            let _ = std::fs::remove_dir_all(dir);
        }
        guide::remove(&state.ipc_socket);
        environment::restore_session_env(std::mem::take(&mut state.env_before), &state.socket_name);
    }
    Ok(())
}

/// How long each step of a start took. After a restart nothing answers meanwhile: on the developer's desktop a second
/// passed before the event loop, every time, and the log did not say where.
struct Steps {
    since: std::time::Instant,
    steps: Vec<(&'static str, std::time::Duration)>,
}

impl Steps {
    fn new() -> Steps {
        Steps { since: std::time::Instant::now(), steps: Vec::new() }
    }

    fn done(&mut self, step: &'static str) {
        let elapsed = self.since.elapsed();
        self.steps.push((step, elapsed));
    }

    /// Writes them to the log if all of them took more than 200 ms.
    fn log_if_slow(&self) {
        let Some(&(_, total)) = self.steps.last().filter(|(_, total)| total.as_millis() > 200) else { return };
        let mut before = std::time::Duration::ZERO;
        let took: Vec<String> = self
            .steps
            .iter()
            .map(|&(step, at)| {
                let took = format!("{step} {:.1?}", at - before);
                before = at;
                took
            })
            .collect();
        tracing::info!(?total, steps = %took.join(", "), "ri3 took long to get ready");
    }
}

#[cfg(test)]
mod tests {
    use super::is_vt_session;
    use std::path::Path;

    #[test]
    fn vt_detection() {
        assert!(is_vt_session(Some("tty"), true, None), "console login");
        assert!(is_vt_session(Some("wayland"), true, None), "display manager");
        assert!(!is_vt_session(Some("tty"), false, Some(Path::new("/dev/pts/3"))), "ssh");
        assert!(is_vt_session(None, false, Some(Path::new("/dev/tty2"))), "plain console");
        assert!(!is_vt_session(None, false, Some(Path::new("/dev/tty"))));
        assert!(!is_vt_session(None, false, Some(Path::new("/dev/ttyS0"))), "serial console");
        assert!(!is_vt_session(Some("x11"), true, None));
        assert!(!is_vt_session(None, false, None), "container / CI");
    }
}
