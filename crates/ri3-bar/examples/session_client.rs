//! Wayland client for testing `xdg-session-management-v1`.
//!
//!     session_client open REASON SESSION_ID|new ACTION NAME TITLE
//!       REASON: launch | recover | session_restore
//!       ACTION: add | restore
//!       Prints `created ID` or `restored`, `toplevel_restored before_configure|after_configure`,
//!       `configure WxH`, `replaced`. Reads optional stdin commands: `rename NEW`, `remove_toplevel NAME`,
//!       `remove_session`, `hide`, `show`, `slow MS` (answers every configure that much later, like an app on a busy
//!       machine, and says `drew WxH` once it did), `quit`.
//!
//!     session_client error in_use|already_mapped|already_added|name_in_use

use std::io::{BufRead, Write};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::backend::WaylandError;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

mod xdg_session_management {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::xdg::shell::client::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/xdg-session-management-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("../../protocols/xdg-session-management-v1.xml");
}

use xdg_session_management::{
    xdg_session_manager_v1::{self, Reason, XdgSessionManagerV1},
    xdg_session_v1::{self, XdgSessionV1},
    xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
};

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    xdg: XdgShell,
    window: Option<Window>,
    session: Option<XdgSessionV1>,
    toplevel_session: Option<XdgToplevelSessionV1>,
    session_id: Option<String>,
    title: String,
    configured: bool,
    /// How late it answers configures (`slow MS`).
    slow: Option<std::time::Duration>,
    exit: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg shell");
    let manager: XdgSessionManagerV1 = globals.bind(&qh, 1..=1, NoEvents).expect("xdg_session_manager_v1");

    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        compositor,
        shm,
        xdg,
        window: None,
        session: None,
        toplevel_session: None,
        session_id: None,
        title: String::new(),
        configured: false,
        slow: None,
        exit: false,
    };

    match args.first().map(String::as_str) {
        Some("error") => {
            let kind = args.get(1).map(String::as_str).unwrap_or("");
            run_error(&conn, &mut queue, &qh, &manager, &mut app, kind);
        }
        Some("open") => {
            let reason = match args.get(1).map(String::as_str) {
                Some("launch") => Reason::Launch,
                Some("recover") => Reason::Recover,
                Some("session_restore") => Reason::SessionRestore,
                _ => panic!("invalid reason"),
            };
            let sid = args.get(2).map(String::as_str).filter(|s| *s != "new").map(str::to_string);
            let action = args.get(3).map(String::as_str).expect("action");
            let name = args.get(4).cloned().expect("name");
            let title = args.get(5).cloned().expect("title");
            app.title = title.clone();

            let session = manager.get_session(reason, sid, &qh, SessionEvents);
            let window = app.xdg.create_window(app.compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
            window.set_title(&title);
            window.set_app_id("session_client");
            let ts = match action {
                "add" => session.add_toplevel(window.xdg_toplevel(), name, &qh, ToplevelEvents),
                "restore" => session.restore_toplevel(window.xdg_toplevel(), name, &qh, ToplevelEvents),
                _ => panic!("invalid action"),
            };
            window.commit();
            app.session = Some(session);
            app.toplevel_session = Some(ts);
            app.window = Some(window);

            let (tx, rx) = channel::channel::<String>();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });

            let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
            let flush_conn = conn.clone();
            WaylandSource::new(conn, queue).insert(event_loop.handle()).expect("wayland source");
            event_loop
                .handle()
                .insert_source(rx, move |event, _, app| {
                    let channel::Event::Msg(line) = event else { return };
                    let mut parts = line.split_whitespace();
                    match parts.next() {
                        Some("hide") => {
                            if let Some(w) = &app.window {
                                w.wl_surface().attach(None, 0, 0);
                                w.wl_surface().commit();
                                say("hidden");
                            }
                        }
                        Some("show") => {
                            if let Some(w) = &app.window {
                                w.set_title(&app.title);
                                w.set_app_id("session_client");
                                w.commit();
                                say("shown");
                            }
                        }
                        Some("rename") => {
                            if let (Some(ts), Some(new_name)) = (&app.toplevel_session, parts.next()) {
                                ts.rename(new_name.into());
                                say(&format!("renamed {new_name}"));
                            }
                        }
                        Some("remove_toplevel") => {
                            if let (Some(s), Some(n)) = (&app.session, parts.next()) {
                                s.remove_toplevel(n.into());
                                say(&format!("removed_toplevel {n}"));
                            }
                        }
                        Some("remove_session") => {
                            if let Some(s) = app.session.take() {
                                s.remove();
                                say("removed_session");
                            }
                        }
                        Some("slow") => {
                            let ms = parts.next().and_then(|ms| ms.parse().ok()).unwrap_or(0);
                            app.slow = (ms > 0).then(|| std::time::Duration::from_millis(ms));
                            say(&format!("slow {ms}"));
                        }
                        Some("quit") => app.exit = true,
                        _ => {}
                    }
                    let _ = flush_conn.flush();
                })
                .expect("stdin channel");

            while !app.exit && event_loop.dispatch(None, &mut app).is_ok() {}
        }
        _ => {
            eprintln!("usage: session_client open REASON ID|new add|restore NAME TITLE | error KIND");
            std::process::exit(2);
        }
    }
}

fn run_error(
    conn: &Connection,
    queue: &mut wayland_client::EventQueue<App>,
    qh: &QueueHandle<App>,
    manager: &XdgSessionManagerV1,
    app: &mut App,
    kind: &str,
) {
    let expected = match kind {
        "in_use" => {
            let _s1 = manager.get_session(Reason::Launch, None, qh, SessionEvents);
            queue.roundtrip(app).expect("roundtrip 1");
            let sid = app.session_id.clone().expect("session_id");
            let _s2 = manager.get_session(Reason::Launch, Some(sid), qh, SessionEvents);
            xdg_session_manager_v1::Error::InUse as u32
        }
        "already_mapped" => {
            let s = manager.get_session(Reason::Launch, None, qh, SessionEvents);
            let w = app.xdg.create_window(app.compositor.create_surface(qh), WindowDecorations::RequestServer, qh);
            w.commit();
            queue.roundtrip(app).expect("roundtrip commit");
            let _ts = s.restore_toplevel(w.xdg_toplevel(), "main".into(), qh, ToplevelEvents);
            xdg_session_v1::Error::AlreadyMapped as u32
        }
        "already_added" => {
            let s = manager.get_session(Reason::Launch, None, qh, SessionEvents);
            let w = app.xdg.create_window(app.compositor.create_surface(qh), WindowDecorations::RequestServer, qh);
            let _ts1 = s.add_toplevel(w.xdg_toplevel(), "a".into(), qh, ToplevelEvents);
            let _ts2 = s.add_toplevel(w.xdg_toplevel(), "b".into(), qh, ToplevelEvents);
            xdg_session_v1::Error::AlreadyAdded as u32
        }
        "name_in_use" => {
            let s = manager.get_session(Reason::Launch, None, qh, SessionEvents);
            let w1 = app.xdg.create_window(app.compositor.create_surface(qh), WindowDecorations::RequestServer, qh);
            let w2 = app.xdg.create_window(app.compositor.create_surface(qh), WindowDecorations::RequestServer, qh);
            let _ts1 = s.add_toplevel(w1.xdg_toplevel(), "dup".into(), qh, ToplevelEvents);
            let _ts2 = s.add_toplevel(w2.xdg_toplevel(), "dup".into(), qh, ToplevelEvents);
            xdg_session_v1::Error::NameInUse as u32
        }
        _ => panic!("unknown error kind {kind}"),
    };
    let _ = conn.flush();
    match queue.roundtrip(app) {
        Err(wayland_client::DispatchError::Backend(WaylandError::Protocol(err))) if err.code == expected => {
            say(&format!("error {kind} ok"));
        }
        other => {
            say(&format!("error {kind} unexpected: {other:?}"));
            std::process::exit(1);
        }
    }
}

impl App {
    fn fill(&mut self, surface: &wl_surface::WlSurface, w: i32, h: i32) {
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&0xff_30_60_90u32.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
    }
}

struct NoEvents;
struct SessionEvents;
struct ToplevelEvents;

impl<I: Proxy + 'static> Dispatch2<I, App> for NoEvents {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl Dispatch2<XdgSessionV1, App> for SessionEvents {
    fn event(&self, app: &mut App, _: &XdgSessionV1, event: xdg_session_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            xdg_session_v1::Event::Created { session_id } => {
                app.session_id = Some(session_id.clone());
                say(&format!("created {session_id}"));
            }
            xdg_session_v1::Event::Restored => say("restored"),
            xdg_session_v1::Event::Replaced => say("replaced"),
        }
    }
}

impl Dispatch2<XdgToplevelSessionV1, App> for ToplevelEvents {
    fn event(
        &self,
        app: &mut App,
        _: &XdgToplevelSessionV1,
        event: xdg_toplevel_session_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        let xdg_toplevel_session_v1::Event::Restored = event;
        let when = if app.configured { "after_configure" } else { "before_configure" };
        say(&format!("toplevel_restored {when}"));
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let w = configure.new_size.0.map_or(300, |v| v.get() as i32);
        let h = configure.new_size.1.map_or(200, |v| v.get() as i32);
        if !self.configured {
            self.configured = true;
            say(&format!("configure {w}x{h}"));
        }
        if let Some(late) = self.slow {
            std::thread::sleep(late);
        }
        let surface = window.wl_surface().clone();
        self.fill(&surface, w, h);
        surface.commit();
        if self.slow.is_some() {
            say(&format!("drew {w}x{h}"));
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
