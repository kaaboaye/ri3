//! An app with several windows, each with an icon, like Chromium: it answers every size at once and draws it. For
//! `tests/e2e/restart-windows.sh`, which restarts ri3 under `ri3-session` while it runs.
//!
//!     restart_client TITLE...     one window per title; `hidden:TITLE` hides itself after its first picture
//!
//! Prints `ready` once every window drew (and the hidden ones hid), and `disconnected: <why>` if the compositor ends
//! the connection, for example over an answer to a size it does not know (`wrong configure serial`).

use std::time::Duration;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::EventLoop;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;

fn say(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct Shown {
    window: Window,
    hides: bool,
    drew: bool,
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: Option<SlotPool>,
    windows: Vec<Shown>,
    ready: bool,
}

fn main() {
    let titles: Vec<String> = std::env::args().skip(1).collect();
    if titles.is_empty() {
        eprintln!("usage: restart_client TITLE... (hidden:TITLE hides itself after its first picture)");
        std::process::exit(2);
    }
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).expect("wayland source");
    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).expect("wl_compositor"),
        shm: Shm::bind(&globals, &qh).expect("wl_shm"),
        pool: None,
        windows: Vec::new(),
        ready: false,
    };
    // Bound at the start, before any window, like Chromium does.
    let icons: XdgToplevelIconManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("xdg-toplevel-icon");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg shell");
    for title in titles {
        let (title, hides) = title.strip_prefix("hidden:").map_or((title.as_str(), false), |t| (t, true));
        let window = xdg.create_window(app.compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
        window.set_title(title);
        window.set_app_id("restart_client");
        let icon = icons.create_icon(&qh, Noop);
        icon.set_name(format!("restart-client-{title}"));
        icons.set_icon(window.xdg_toplevel(), Some(&icon));
        icon.destroy();
        window.commit();
        app.windows.push(Shown { window, hides, drew: false });
    }
    loop {
        if let Err(err) = event_loop.dispatch(Duration::from_millis(100), &mut app) {
            say(&format!("disconnected: {err}"));
            std::process::exit(1);
        }
        if let Some(err) = conn.protocol_error() {
            say(&format!("disconnected: {err}"));
            std::process::exit(1);
        }
    }
}

impl App {
    fn draw(&mut self, surface: &wl_surface::WlSurface, width: u32, height: u32) {
        let (w, h) = (width.max(1) as i32, height.max(1) as i32);
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let (buffer, canvas) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888).expect("buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&0xff_80_40_c0u32.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {}

    /// smithay-client-toolkit has answered the size already, like Chromium does at once.
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let Some(i) = self.windows.iter().position(|w| w.window == *window) else { return };
        let surface = window.wl_surface().clone();
        if self.windows[i].hides && self.windows[i].drew {
            return;
        }
        let (w, h) = (configure.new_size.0.map_or(200, |w| w.get()), configure.new_size.1.map_or(150, |h| h.get()));
        self.draw(&surface, w, h);
        if std::mem::replace(&mut self.windows[i].drew, true) {
            return;
        }
        if self.windows[i].hides {
            surface.attach(None, 0, 0);
            surface.commit();
        }
        if !self.ready && self.windows.iter().all(|w| w.drew) {
            self.ready = true;
            say("ready");
        }
    }
}

struct Noop;

impl<I: wayland_client::Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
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

smithay_client_toolkit::delegate_dispatch2!(App);
delegate_registry!(App);
