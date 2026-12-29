//! Small Wayland clients for the compositor's end-to-end tests (`tests/e2e/`), one per subcommand. Each prints
//! one line per interesting event so scripts can check them.
//!
//!     test_client lock UNLOCK_FILE   lock the session with a magenta lock surface on every output, print
//!                                    `locked` and every key (`key <text>`); once UNLOCK_FILE exists, unlock
//!                                    through the protocol, print `unlocked` and exit
//!     test_client power on|off|get   set (or show) every output's power mode, print `power <output> on|off`
//!     test_client keys TITLE [MS]    a window that prints what its keyboard does: `focus` with the keys held then,
//!                                    `key <keysym>`, `up <keysym>` and `leave`; with MS it draws its first picture that
//!                                    late and prints `drawn`
//!     test_client pointer TITLE      a window that prints when the pointer enters it (`enter`) and leaves (`leave`)
//!     test_client inhibit TITLE      a window with an idle inhibitor, until killed
//!     test_client fixed TITLE        a window of one size only, which it names with its first picture (GTK 4 does)
//!     test_client shortcuts TITLE    a window that wants all keys (keyboard-shortcuts-inhibit), prints `active`,
//!                                    `inactive` and every key
//!     test_client activate TITLE     a window that asks to be activated (xdg-activation) after a second
//!     test_client fullscreen TITLE   a window that enters and leaves fullscreen as told on stdin (`enter`,
//!                                    `enter OUTPUT`, `leave`) and prints every size it is given, `<w>x<h>` and
//!                                    `fullscreen`
//!     test_client shadow TITLE [MS]  a window with a margin of 10 px around its geometry, as Chromium has for its
//!                                    shadow, in opaque magenta so that a picture shows where it is drawn (no margin
//!                                    while it is told it is fullscreen, as Chromium); prints every size like
//!                                    `fullscreen` and `enter OUTPUT` and `leave OUTPUT` of its surface, obeys
//!                                    `fullscreen`'s lines and `slow MS`: from then on it draws each answer MS ms after
//!                                    the configure, as Chromium does on a busy desktop; with MS it is that slow from
//!                                    the start, also with its first picture (Chromium as it starts); `draw WxH` draws
//!                                    a picture of that size of its own, as a window that fits itself to its contents
//!     test_client activated TITLE    a window that prints `activated` or `inactive` on every configure
//!     test_client spin TITLE         a window that commits again, with nothing new, at every frame callback and prints
//!                                    `frame` for each, like a toolkit that keeps its own pace with them
//!     test_client wlr-shot N         N frames of the first output through wlr-screencopy (`copy_with_damage`
//!                                    after the first), printing size, format, top-left pixel and frame times

use std::time::Duration;

use smithay_client_toolkit::activation::{ActivationHandler, ActivationState, RequestData};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::session_lock::{
    SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure,
};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::{XdgShell, XdgSurface};
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, ZwlrOutputPowerV1},
};

fn say(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// `Scroll_Lock`, `a`.
fn key_name(key: Keysym) -> String {
    key.name().unwrap_or("?").trim_start_matches("XK_").to_string()
}

fn usage() -> ! {
    eprintln!("usage: test_client lock UNLOCK_FILE | power on|off|get | keys TITLE | inhibit TITLE | shortcuts TITLE | activate TITLE | fullscreen TITLE | shadow TITLE [MS] | activated TITLE | spin TITLE | wlr-shot N");
    std::process::exit(2);
}

struct App {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: Option<SlotPool>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// Bound only by `pointer`, which prints its crossings.
    pointer: Option<wl_pointer::WlPointer>,
    says_pointer: bool,
    loop_handle: LoopHandle<'static, App>,
    exit: bool,
    // lock
    lock_state: Option<SessionLockState>,
    lock: Option<SessionLock>,
    lock_surfaces: Vec<SessionLockSurface>,
    // window
    window: Option<Window>,
    says_keys: bool,
    /// How late the first picture is drawn (`keys`).
    first_draw: Option<Duration>,
    activation: Option<ActivationState>,
    says_sizes: bool,
    says_activated: bool,
    /// Commits again at every frame callback.
    spins: bool,
    /// The one size it can have, told with its first picture like GTK 4 does.
    fixed: Option<(u32, u32)>,
    /// `shadow`: the margin around its geometry, how late it answers, and the configure it has not drawn yet.
    shadow: Option<Shadow>,
    // power
    power: Vec<(ZwlrOutputPowerV1, String)>,
    // wlr-shot
    shot: Option<Shot>,
}

/// What `shadow` draws: Chromium's 10 px around its geometry.
#[derive(Default)]
struct Shadow {
    slow: Duration,
    /// Width, height and whether it is told it is fullscreen.
    pending: Option<(u32, u32, bool)>,
}

/// The margin Chromium leaves around its window for its shadow, also when it is tiled.
const SHADOW: u32 = 10;

struct Shot {
    manager: ZwlrScreencopyManagerV1,
    output: wl_output::WlOutput,
    frames_left: u32,
    /// Format and size offered for shm buffers.
    format: Option<(wl_shm::Format, u32, u32, u32)>,
    buffer: Option<(smithay_client_toolkit::shm::slot::Buffer, u32)>,
    started: std::time::Instant,
    first: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new().expect("event loop");
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle()).expect("wayland source");

    let mut app = App {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh).expect("wl_compositor"),
        shm: Shm::bind(&globals, &qh).expect("wl_shm"),
        pool: None,
        keyboard: None,
        pointer: None,
        says_pointer: false,
        loop_handle: event_loop.handle(),
        exit: false,
        lock_state: None,
        lock: None,
        lock_surfaces: Vec::new(),
        window: None,
        says_keys: false,
        first_draw: None,
        activation: None,
        says_sizes: false,
        says_activated: false,
        spins: false,
        fixed: None,
        shadow: None,
        power: Vec::new(),
        shot: None,
    };
    // Output names arrive with the first events.
    // ri3 may be on its way out when a scenario starts this at its very end: leave quietly then, like the main loop does.
    let gone = |what: &str, err: &dyn std::fmt::Debug| -> ! {
        eprintln!("test_client: ri3 went away during {what}: {err:?}");
        std::process::exit(0)
    };
    if let Err(err) = event_loop.dispatch(Duration::from_millis(200), &mut app) {
        gone("the first dispatch", &err);
    }
    if let Err(err) = conn.roundtrip() {
        gone("the first roundtrip", &err);
    }
    if let Err(err) = event_loop.dispatch(Duration::from_millis(50), &mut app) {
        gone("the second dispatch", &err);
    }

    match (args.first().map(String::as_str), args.get(1)) {
        (Some("lock"), Some(file)) => app.start_lock(&globals, &qh, file.clone()),
        (Some("power"), Some(mode)) => app.start_power(&globals, &qh, mode),
        (Some("wlr-shot"), Some(n)) => {
            let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, Noop).expect("wlr screencopy manager");
            let output = app.outputs.outputs().next().expect("an output");
            let frames = n.parse().unwrap_or_else(|_| usage());
            app.shot = Some(Shot { manager, output, frames_left: frames, format: None, buffer: None, started: std::time::Instant::now(), first: true });
            app.next_shot(&qh);
        }
        (Some("keys"), Some(title)) => {
            app.says_keys = true;
            app.first_draw = args.get(2).map(|ms| Duration::from_millis(ms.parse().unwrap_or_else(|_| usage())));
            app.start_window(&globals, &qh, title);
        }
        (Some("pointer"), Some(title)) => {
            app.says_pointer = true;
            if let Some(seat) = app.seats.seats().next() {
                app.pointer = app.seats.get_pointer(&qh, &seat).ok();
            }
            app.start_window(&globals, &qh, title);
        }
        (Some("fixed"), Some(title)) => {
            app.fixed = Some((620, 240));
            app.start_window(&globals, &qh, title);
        }
        (Some("inhibit"), Some(title)) => {
            app.start_window(&globals, &qh, title);
            let manager: ZwpIdleInhibitManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("idle inhibit manager");
            let surface = app.window.as_ref().unwrap().wl_surface().clone();
            let _inhibitor: ZwpIdleInhibitorV1 = manager.create_inhibitor(&surface, &qh, Noop);
            say("inhibiting");
            std::mem::forget(_inhibitor);
        }
        (Some("shortcuts"), Some(title)) => {
            app.start_window(&globals, &qh, title);
            let manager: ZwpKeyboardShortcutsInhibitManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("shortcuts inhibit manager");
            let seat = app.seats.seats().next().expect("a seat");
            let surface = app.window.as_ref().unwrap().wl_surface().clone();
            manager.inhibit_shortcuts(&surface, &seat, &qh, InhibitorData);
        }
        (Some("activate"), Some(title)) => {
            app.activation = ActivationState::bind(&globals, &qh).ok();
            app.start_window(&globals, &qh, title);
            let qh = qh.clone();
            app.loop_handle
                .insert_source(Timer::from_duration(Duration::from_secs(1)), move |_, _, app| {
                    if let (Some(activation), Some(window)) = (&app.activation, &app.window) {
                        let data = RequestData {
                            app_id: Some("test_client".into()),
                            seat_and_serial: None,
                            surface: Some(window.wl_surface().clone()),
                            udata: (),
                        };
                        activation.request_token(&qh, data);
                    }
                    TimeoutAction::Drop
                })
                .expect("timer");
        }
        (Some("fullscreen"), Some(title)) => {
            app.says_sizes = true;
            app.start_window(&globals, &qh, title);
            app.obey_stdin();
        }
        (Some("shadow"), Some(title)) => {
            app.says_sizes = true;
            let slow = args.get(2).map(|ms| Duration::from_millis(ms.parse().unwrap_or_else(|_| usage())));
            app.shadow = Some(Shadow { slow: slow.unwrap_or_default(), ..Shadow::default() });
            app.start_window(&globals, &qh, title);
            app.obey_stdin();
        }
        (Some("activated"), Some(title)) => {
            app.says_activated = true;
            app.start_window(&globals, &qh, title);
        }
        (Some("spin"), Some(title)) => {
            app.spins = true;
            app.start_window(&globals, &qh, title);
        }
        _ => usage(),
    }
    while !app.exit {
        // The compositor going away ends the client quietly.
        if event_loop.dispatch(Duration::from_millis(100), &mut app).is_err() {
            break;
        }
    }
    let _ = conn.roundtrip();
}

impl App {
    fn start_lock(&mut self, globals: &GlobalList, qh: &QueueHandle<App>, unlock_file: String) {
        let state = SessionLockState::new(globals, qh);
        self.lock = Some(state.lock(qh).expect("ext-session-lock"));
        self.lock_state = Some(state);
        for output in self.outputs.outputs() {
            self.add_lock_surface(qh, &output);
        }
        self.loop_handle
            .insert_source(Timer::from_duration(Duration::from_millis(100)), move |_, _, app| {
                if std::path::Path::new(&unlock_file).exists() {
                    if let Some(lock) = app.lock.take() {
                        lock.unlock();
                        say("unlocked");
                    }
                    app.exit = true;
                    return TimeoutAction::Drop;
                }
                TimeoutAction::ToDuration(Duration::from_millis(100))
            })
            .expect("timer");
    }

    fn add_lock_surface(&mut self, qh: &QueueHandle<App>, output: &wl_output::WlOutput) {
        let Some(lock) = &self.lock else { return };
        let surface = self.compositor.create_surface(qh);
        self.lock_surfaces.push(lock.create_lock_surface(surface, output, qh));
    }

    fn start_power(&mut self, globals: &GlobalList, qh: &QueueHandle<App>, mode: &str) {
        let manager: ZwlrOutputPowerManagerV1 = globals.bind(qh, 1..=1, Noop).expect("output power manager");
        let wanted = match mode {
            "on" => Some(zwlr_output_power_v1::Mode::On),
            "off" => Some(zwlr_output_power_v1::Mode::Off),
            "get" => None,
            _ => usage(),
        };
        for output in self.outputs.outputs() {
            let name = self.outputs.info(&output).and_then(|i| i.name).unwrap_or_default();
            let power = manager.get_output_power(&output, qh, PowerData);
            if let Some(mode) = wanted {
                power.set_mode(mode);
            }
            self.power.push((power, name));
        }
        self.loop_handle
            .insert_source(Timer::from_duration(Duration::from_millis(300)), |_, _, app| {
                app.exit = true;
                TimeoutAction::Drop
            })
            .expect("timer");
    }

    fn start_window(&mut self, globals: &GlobalList, qh: &QueueHandle<App>, title: &str) {
        let xdg = XdgShell::bind(globals, qh).expect("xdg shell");
        let surface = self.compositor.create_surface(qh);
        let window = xdg.create_window(surface, WindowDecorations::RequestServer, qh);
        window.set_title(title);
        window.set_app_id("test_client");
        window.commit();
        self.window = Some(window);
        std::mem::forget(xdg);
    }

    /// Enters and leaves fullscreen as the lines on stdin say.
    fn obey_stdin(&mut self) {
        let (sender, lines) = channel::channel();
        std::thread::spawn(move || std::io::stdin().lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
        let obey = |event: channel::Event<String>, _: &mut (), app: &mut App| {
            let (channel::Event::Msg(line), Some(window)) = (event, &app.window) else { return };
            match line.split_once(' ').unwrap_or((&line, "")) {
                ("enter", "") => window.set_fullscreen(None),
                ("enter", name) => {
                    let named = |o: &wl_output::WlOutput| app.outputs.info(o).is_some_and(|i| i.name.as_deref() == Some(name));
                    window.set_fullscreen(Some(&app.outputs.outputs().find(named).expect("an output with that name")));
                }
                ("leave", "") => window.unset_fullscreen(),
                ("slow", ms) if app.shadow.is_some() => {
                    let ms = ms.parse().unwrap_or_else(|_| panic!("cannot {line}"));
                    app.shadow.as_mut().unwrap().slow = Duration::from_millis(ms);
                }
                ("draw", size) if app.shadow.is_some() => {
                    let size = size.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                    let (w, h) = size.unwrap_or_else(|| panic!("cannot {line}"));
                    app.shadow.as_mut().unwrap().pending = Some((w, h, false));
                    app.draw_shadowed();
                }
                _ => panic!("cannot {line}"),
            }
        };
        self.loop_handle.insert_source(lines, obey).expect("stdin");
    }

    /// Fills `surface` with one ARGB color.
    fn fill(&mut self, surface: &wl_surface::WlSurface, width: u32, height: u32, argb: u32) {
        self.fill_framed(surface, (width, height), 0, argb, argb);
    }

    /// Fills `surface` with `argb`, and a frame of `margin` pixels around it with `margin_argb`.
    fn fill_framed(&mut self, surface: &wl_surface::WlSurface, size: (u32, u32), margin: u32, argb: u32, margin_argb: u32) {
        let (w, h) = (size.0.max(1) as i32, size.1.max(1) as i32);
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let (buffer, canvas) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888).expect("buffer");
        let m = margin as i32;
        for (i, pixel) in canvas.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as i32 % w, i as i32 / w);
            let inside = x >= m && y >= m && x < w - m && y < h - m;
            pixel.copy_from_slice(&if inside { argb } else { margin_argb }.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
    }

    /// `shadow` draws the configure it has not drawn yet, with its margin unless it is fullscreen.
    fn draw_shadowed(&mut self) {
        let pending = self.shadow.as_mut().and_then(|s| s.pending.take());
        let (Some((w, h, fullscreen)), Some(window)) = (pending, self.window.clone()) else { return };
        let margin = if fullscreen { 0 } else { SHADOW };
        window.set_window_geometry(margin, margin, w, h);
        self.fill_framed(window.wl_surface(), (w + 2 * margin, h + 2 * margin), margin, 0xff_20_80_20, 0xff_ff_00_ff);
    }
}

impl App {
    fn next_shot(&mut self, qh: &QueueHandle<App>) {
        let Some(shot) = self.shot.as_mut() else { return };
        if shot.frames_left == 0 {
            self.exit = true;
            return;
        }
        shot.frames_left -= 1;
        shot.format = None;
        shot.manager.capture_output(0, &shot.output, qh, ShotData);
    }
}

struct ShotData;

impl Dispatch2<ZwlrScreencopyFrameV1, App> for ShotData {
    fn event(&self, app: &mut App, frame: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &Connection, qh: &QueueHandle<App>) {
        use zwlr_screencopy_frame_v1::Event;
        let Some(shot) = app.shot.as_mut() else { return };
        match event {
            Event::Buffer { format, width, height, stride } => {
                if let (Ok(format), None) = (format.into_result(), shot.format) {
                    shot.format = Some((format, width, height, stride));
                }
            }
            Event::BufferDone => {
                let (format, w, h, stride) = shot.format.expect("a buffer format");
                let pool = app.pool.get_or_insert_with(|| SlotPool::new((stride * h) as usize, &app.shm).expect("pool"));
                let (buffer, _) = pool.create_buffer(w as i32, h as i32, stride as i32, format).expect("buffer");
                if shot.first {
                    frame.copy(buffer.wl_buffer());
                } else {
                    frame.copy_with_damage(buffer.wl_buffer());
                }
                shot.buffer = Some((buffer, w));
            }
            Event::Ready { .. } => {
                let (format, w, h, _) = shot.format.unwrap();
                let pixel = match (&shot.buffer, &mut app.pool) {
                    (Some((buffer, _)), Some(pool)) => buffer.canvas(pool).map(|c| format!("{:02x}{:02x}{:02x}", c[2], c[1], c[0])),
                    _ => None,
                };
                say(&format!(
                    "frame {}x{} {:?} top-left {} after {} ms",
                    w,
                    h,
                    format,
                    pixel.unwrap_or_default(),
                    shot.started.elapsed().as_millis()
                ));
                shot.first = false;
                shot.buffer = None;
                frame.destroy();
                app.next_shot(qh);
            }
            Event::Failed => {
                say("frame failed");
                app.exit = true;
            }
            _ => {}
        }
    }
}

impl SessionLockHandler for App {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        say("locked");
    }

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        say("finished");
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: SessionLockSurface,
        configure: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        let (w, h) = configure.new_size;
        self.fill(surface.wl_surface(), w, h, 0xff_ff_00_ff);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let (mut w, mut h) = (configure.new_size.0.map_or(200, |w| w.get()), configure.new_size.1.map_or(150, |h| h.get()));
        if let Some(size) = self.fixed {
            window.set_min_size(Some(size));
            window.set_max_size(Some(size));
            (w, h) = size;
        }
        if self.says_sizes {
            say(&format!("{w}x{h}{}", if configure.is_fullscreen() { " fullscreen" } else { "" }));
        }
        if self.says_activated {
            say(if configure.is_activated() { "activated" } else { "inactive" });
        }
        if let Some(shadow) = &mut self.shadow {
            shadow.pending = Some((w, h, configure.is_fullscreen()));
            if shadow.slow.is_zero() {
                self.draw_shadowed();
            } else {
                let late = Timer::from_duration(shadow.slow);
                self.loop_handle
                    .insert_source(late, |_, _, app| {
                        app.draw_shadowed();
                        TimeoutAction::Drop
                    })
                    .expect("timer");
            }
            return;
        }
        let surface = window.wl_surface().clone();
        if let Some(late) = self.first_draw.take() {
            self.loop_handle
                .insert_source(Timer::from_duration(late), move |_, _, app| {
                    say("drawn");
                    app.fill(&surface, w, h, 0xff_20_80_20);
                    TimeoutAction::Drop
                })
                .expect("timer");
            return;
        }
        if self.spins {
            surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        }
        self.fill(&surface, w, h, 0xff_20_80_20);
    }
}

impl ActivationHandler for App {
    type RequestUdata = ();

    fn new_token(&mut self, token: String, _: &RequestData<()>) {
        if let (Some(activation), Some(window)) = (&self.activation, &self.window) {
            activation.activate::<App>(window.wl_surface(), token);
            say("activation requested");
        }
    }
}

/// User data of protocol objects whose events the test clients ignore.
struct Noop;

impl<I: wayland_client::Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

struct InhibitorData;

impl Dispatch2<ZwpKeyboardShortcutsInhibitorV1, App> for InhibitorData {
    fn event(
        &self,
        _: &mut App,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        let active = matches!(event, zwp_keyboard_shortcuts_inhibitor_v1::Event::Active);
        say(if active { "active" } else { "inactive" });
    }
}

struct PowerData;

impl Dispatch2<ZwlrOutputPowerV1, App> for PowerData {
    fn event(&self, app: &mut App, power: &ZwlrOutputPowerV1, event: zwlr_output_power_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        let name = app.power.iter().find(|(p, _)| p == power).map(|(_, n)| n.clone()).unwrap_or_default();
        match event {
            zwlr_output_power_v1::Event::Mode { mode } => {
                let mode = if matches!(mode.into_result(), Ok(zwlr_output_power_v1::Mode::On)) { "on" } else { "off" };
                say(&format!("power {name} {mode}"));
            }
            zwlr_output_power_v1::Event::Failed => say(&format!("power {name} failed")),
            _ => {}
        }
    }
}


impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        held: &[Keysym],
    ) {
        match self.says_keys {
            true => say(&held.iter().fold("focus".to_string(), |line, key| format!("{line} {}", key_name(*key)))),
            false => say("focus"),
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        if self.says_keys {
            say("leave");
        }
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        match self.says_keys {
            true => say(&format!("key {}", key_name(event.keysym))),
            false => say(&format!("key {}", event.utf8.unwrap_or_else(|| format!("{:?}", event.keysym)))),
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.says_keys {
            say(&format!("up {}", key_name(event.keysym)));
        }
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } => say("enter"),
                PointerEventKind::Leave { .. } => say("leave"),
                _ => {}
            }
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.says_pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if self.spins {
            say("frame");
            surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
            surface.commit();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        self.say_output("enter", output);
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        self.say_output("leave", output);
    }
}

impl App {
    /// `shadow` prints which outputs its surface enters and leaves.
    fn say_output(&self, what: &str, output: &wl_output::WlOutput) {
        if self.shadow.is_some() {
            let name = self.outputs.info(output).and_then(|i| i.name).unwrap_or_default();
            say(&format!("{what} {name}"));
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        // Outputs plugged in while locked need a lock surface too.
        if self.lock.is_some() {
            self.add_lock_surface(qh, &output);
        }
    }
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
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
