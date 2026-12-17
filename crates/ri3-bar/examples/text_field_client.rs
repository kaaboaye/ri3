//! A window with two text fields, each a `text-input-v3` object of its own, for the `input-method` scenario.
//!
//!     text_field_client TITLE
//!
//! Reads `on N`, `off N` (N is 1 or 2) and `cursor X Y` from its input, and prints what the fields hear: `N enter`,
//! `N leave`, `N text 'TEXT'`, `N preedit 'TEXT'`, `N delete BEFORE AFTER` and, if it does not count the same commits as
//! ri3, `N stale`. Field 1 starts switched on whenever the window gets the focus.

use std::io::{BufRead, Write};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::{EventLoop, channel};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    pool: SlotPool,
    _window: Window,
    /// The text fields with the number of their commits.
    fields: Vec<(ZwpTextInputV3, u32)>,
    cursor: (i32, i32),
    exit: bool,
}

fn main() {
    let title = std::env::args().nth(1).expect("TITLE");
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).expect("wayland source");
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg shell");
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=1, Noop).expect("wl_seat");
    let manager: ZwpTextInputManagerV3 = globals.bind(&qh, 1..=1, Noop).expect("text-input-v3");
    let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
    window.set_title(&title);
    window.set_app_id("text_field_client");
    window.commit();
    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        shm,
        _window: window,
        fields: [1, 2].map(|n| (manager.get_text_input(&seat, &qh, Field(n)), 0)).into(),
        cursor: (100, 100),
        exit: false,
    };
    let (sender, commands) = channel::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = sender.send(line);
        }
    });
    let handle = |event: channel::Event<String>, _: &mut _, app: &mut App| {
        if let channel::Event::Msg(line) = event {
            app.run(&line);
        }
    };
    event_loop.handle().insert_source(commands, handle).expect("channel");
    while !app.exit && event_loop.dispatch(None, &mut app).is_ok() {}
}

impl App {
    fn run(&mut self, line: &str) {
        let words: Vec<&str> = line.split(' ').collect();
        let number = |i: usize| words.get(i).and_then(|w| w.parse::<i32>().ok()).unwrap_or(0);
        match words[0] {
            "on" => self.switch_on(number(1) as usize),
            "off" => {
                self.fields[number(1) as usize - 1].0.disable();
                self.commit(number(1) as usize);
            }
            "cursor" => {
                self.cursor = (number(1), number(2));
                self.fields[0].0.set_cursor_rectangle(self.cursor.0, self.cursor.1, 2, 20);
                self.commit(1);
            }
            _ => say(&format!("what is '{line}'?")),
        }
    }

    fn switch_on(&mut self, n: usize) {
        let field = &self.fields[n - 1].0;
        field.enable();
        field.set_content_type(ContentHint::Spellcheck, ContentPurpose::Normal);
        field.set_surrounding_text(format!("field {n}"), 7, 7);
        field.set_cursor_rectangle(self.cursor.0, self.cursor.1, 2, 20);
        self.commit(n);
    }

    fn commit(&mut self, n: usize) {
        let (field, commits) = &mut self.fields[n - 1];
        field.commit();
        *commits += 1;
    }
}

struct Field(usize);

impl Dispatch2<ZwpTextInputV3, App> for Field {
    fn event(&self, app: &mut App, _: &ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_text_input_v3::Event;
        let n = self.0;
        match event {
            Event::Enter { .. } => {
                say(&format!("{n} enter"));
                if n == 1 {
                    app.switch_on(1);
                }
            }
            Event::Leave { .. } => say(&format!("{n} leave")),
            Event::CommitString { text } => say(&format!("{n} text '{}'", text.unwrap_or_default())),
            Event::PreeditString { text, .. } => say(&format!("{n} preedit '{}'", text.unwrap_or_default())),
            Event::DeleteSurroundingText { before_length, after_length } => say(&format!("{n} delete {before_length} {after_length}")),
            Event::Done { serial } if serial != app.fields[n - 1].1 => say(&format!("{n} stale")),
            _ => {}
        }
    }
}

struct Noop;

impl<I: Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let (w, h) = (configure.new_size.0.map_or(200, |w| w.get() as i32), configure.new_size.1.map_or(150, |h| h.get() as i32));
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer");
        canvas.fill(0x30);
        buffer.attach_to(window.wl_surface()).expect("attach");
        window.wl_surface().damage_buffer(0, 0, w, h);
        window.commit();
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
