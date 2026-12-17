//! Wayland clients of the smaller protocols for the compositor's end-to-end tests (`tests/e2e/protocols.sh`), one per
//! subcommand. Each prints one line per interesting event.
//!
//!     protocols_client dialog TITLE dialog|modal   a window that says it is a dialog (`xdg-dialog`), modal or not
//!     protocols_client bell TITLE SECONDS          a window that rings the bell after a while (`xdg-system-bell`)
//!     protocols_client alpha TITLE PERCENT         a red window the compositor draws with that opacity (`alpha-modifier`)
//!     protocols_client content TITLE TYPE          a window that shows `video`, `game`, `photo` or `none`
//!     protocols_client pointer TITLE               a window that prints what its pointer does: `enter x y`, `motion x y`,
//!                                                  `button N pressed|released`, `axis vertical|horizontal VALUE`, `leave`
//!     protocols_client warp TITLE X Y              the same, and moves the pointer to X,Y in it when it comes in
//!                                                  (`pointer-warp`)
//!     protocols_client gestures TITLE              the same, and prints touchpad gestures (`pointer-gestures`):
//!                                                  `swipe begin N`, `swipe update DX DY`, `swipe end`, `pinch …`, `hold …`
//!     protocols_client timed TITLE MS              a window whose second picture is for MS milliseconds later
//!                                                  (`commit-timing`); prints `shown after N ms` when it is drawn
//!     protocols_client gamma OUTPUT warm|linear|bad   takes the gamma control of an output (`wlr-gamma-control`),
//!                                                  prints `size N` and sets a warm, linear or wrongly sized table
//!                                                  (`set`), or prints `failed`; stays until killed
//!     protocols_client fixes                       makes a registry and destroys it through `wl_fixes`, prints `fixed`
//!     protocols_client vpointer ACTION…            a virtual pointer (`wlr-virtual-pointer`) does each of: `abs X Y`
//!                                                  (on the whole layout), `abs-on OUTPUT X Y`, `rel DX DY`, `click`,
//!                                                  `scroll DY`; prints `done` or `refused`

use std::time::Duration;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{EventLoop, LoopHandle};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_fixes::WlFixes, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::commit_timing::v1::client::{
    wp_commit_timer_v1::WpCommitTimerV1, wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1,
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::xdg::dialog::v1::client::xdg_wm_dialog_v1::XdgWmDialogV1;
use wayland_protocols::xdg::system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1;
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;

fn say(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn usage() -> ! {
    eprintln!("usage: see the top of crates/ri3-bar/examples/protocols_client.rs");
    std::process::exit(2);
}

struct App {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: Option<SlotPool>,
    loop_handle: LoopHandle<'static, App>,
    exit: bool,
    window: Option<Window>,
    color: u32,
    /// Prints pointer events.
    says_pointer: bool,
    pointer: Option<wl_pointer::WlPointer>,
    warp: Option<(WpPointerWarpV1, f64, f64)>,
    gestures: Option<ZwpPointerGesturesV1>,
    /// `timed`: the timer, how far ahead, and when the picture was sent.
    timer: Option<(WpCommitTimerV1, Duration)>,
    sent: Option<std::time::Instant>,
    drawn: bool,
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
        loop_handle: event_loop.handle(),
        exit: false,
        window: None,
        color: 0xff_20_80_20,
        says_pointer: false,
        pointer: None,
        warp: None,
        gestures: None,
        timer: None,
        sent: None,
        drawn: false,
    };
    event_loop.dispatch(Duration::from_millis(200), &mut app).expect("dispatch");
    conn.roundtrip().expect("roundtrip");
    event_loop.dispatch(Duration::from_millis(50), &mut app).expect("dispatch");

    let arg = |i: usize| args.get(i).cloned().unwrap_or_else(|| usage());
    match args.first().map(String::as_str) {
        Some("dialog") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: XdgWmDialogV1 = globals.bind(&qh, 1..=1, Noop).expect("xdg_wm_dialog_v1");
            let dialog = manager.get_xdg_dialog(window.xdg_toplevel(), &qh, Noop);
            if arg(2) == "modal" {
                dialog.set_modal();
            }
            app.show(window);
        }
        Some("bell") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
            let bell: XdgSystemBellV1 = globals.bind(&qh, 1..=1, Noop).expect("xdg_system_bell_v1");
            let after = Duration::from_secs_f64(arg(2).parse().unwrap_or_else(|_| usage()));
            app.loop_handle
                .insert_source(Timer::from_duration(after), move |_, _, app| {
                    bell.ring(app.window.as_ref().map(|w| w.wl_surface()));
                    say("rang");
                    TimeoutAction::Drop
                })
                .expect("timer");
        }
        Some("alpha") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: WpAlphaModifierV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_alpha_modifier_v1");
            let percent: f64 = arg(2).parse().unwrap_or_else(|_| usage());
            let modifier = manager.get_surface(window.wl_surface(), &qh, Noop);
            modifier.set_multiplier((u32::MAX as f64 * percent / 100.0) as u32);
            app.color = 0xff_ff_00_00;
            app.show(window);
        }
        Some("content") => {
            use wp_content_type_v1::Type;
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: WpContentTypeManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_content_type_manager_v1");
            let kind = match arg(2).as_str() {
                "video" => Type::Video,
                "game" => Type::Game,
                "photo" => Type::Photo,
                "none" => Type::None,
                _ => usage(),
            };
            manager.get_surface_content_type(window.wl_surface(), &qh, Noop).set_content_type(kind);
            app.show(window);
        }
        Some("pointer") => {
            app.says_pointer = true;
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
        }
        Some("warp") => {
            app.says_pointer = true;
            let warp: WpPointerWarpV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_pointer_warp_v1");
            app.warp = Some((warp, arg(2).parse().unwrap_or_else(|_| usage()), arg(3).parse().unwrap_or_else(|_| usage())));
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
        }
        Some("gestures") => {
            app.says_pointer = true;
            app.gestures = Some(globals.bind(&qh, 1..=3, Noop).expect("zwp_pointer_gestures_v1"));
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
            if let Some(pointer) = app.pointer.clone() {
                app.follow_gestures(&qh, &pointer);
            }
        }
        Some("timed") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: WpCommitTimingManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_commit_timing_manager_v1");
            let timer = manager.get_timer(window.wl_surface(), &qh, Noop);
            app.timer = Some((timer, Duration::from_millis(arg(2).parse().unwrap_or_else(|_| usage()))));
            app.show(window);
        }
        Some("gamma") => {
            let name = arg(1);
            let named = |o: &wl_output::WlOutput| app.outputs.info(o).is_some_and(|i| i.name.as_deref() == Some(&name));
            let output = app.outputs.outputs().find(named).expect("an output with that name");
            let manager: ZwlrGammaControlManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("zwlr_gamma_control_manager_v1");
            manager.get_gamma_control(&output, &qh, GammaTable(arg(2)));
        }
        Some("fixes") => {
            let fixes: WlFixes = globals.bind(&qh, 1..=1, Noop).expect("wl_fixes");
            let registry = conn.display().get_registry(&qh, Noop);
            conn.roundtrip().expect("roundtrip");
            fixes.destroy_registry(&registry);
            conn.roundtrip().expect("roundtrip");
            say("fixed");
            return;
        }
        Some("vpointer") => {
            app.virtual_pointer(&globals, &qh, &conn, &args[1..]);
            return;
        }
        _ => usage(),
    }
    while !app.exit {
        if event_loop.dispatch(Duration::from_millis(100), &mut app).is_err() {
            break;
        }
    }
    let _ = conn.roundtrip();
}

impl App {
    fn new_window(&mut self, globals: &GlobalList, qh: &QueueHandle<App>, title: &str) -> Window {
        let xdg = XdgShell::bind(globals, qh).expect("xdg shell");
        let surface = self.compositor.create_surface(qh);
        let window = xdg.create_window(surface, WindowDecorations::RequestServer, qh);
        window.set_title(title);
        window.set_app_id("protocols_client");
        std::mem::forget(xdg);
        window
    }

    fn show(&mut self, window: Window) {
        window.commit();
        self.window = Some(window);
    }

    fn fill(&mut self, surface: &wl_surface::WlSurface, width: u32, height: u32) {
        let (w, h) = (width.max(1) as i32, height.max(1) as i32);
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let (buffer, canvas) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888).expect("buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&self.color.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
    }

    /// `timed`: the second picture, for a moment later, with a frame callback that tells when it was drawn.
    fn send_timed(&mut self, qh: &QueueHandle<App>) {
        let (Some(window), Some((timer, ahead))) = (&self.window, &self.timer) else { return };
        let surface = window.wl_surface().clone();
        let mut now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let at = Duration::new(now.tv_sec as u64, now.tv_nsec as u32) + *ahead;
        now.tv_sec = at.as_secs() as i64;
        timer.set_timestamp((now.tv_sec >> 32) as u32, now.tv_sec as u32, at.subsec_nanos());
        surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        self.color = 0xff_80_20_20;
        self.sent = Some(std::time::Instant::now());
        self.fill(&surface, 300, 200);
    }

    fn follow_gestures(&mut self, qh: &QueueHandle<App>, pointer: &wl_pointer::WlPointer) {
        let Some(gestures) = &self.gestures else { return };
        gestures.get_swipe_gesture(pointer, qh, Gesture);
        gestures.get_pinch_gesture(pointer, qh, Gesture);
        if gestures.version() >= 3 {
            gestures.get_hold_gesture(pointer, qh, Gesture);
        }
    }

    fn virtual_pointer(&mut self, globals: &GlobalList, qh: &QueueHandle<App>, conn: &Connection, actions: &[String]) {
        let Ok(manager) = globals.bind::<ZwlrVirtualPointerManagerV1, _, _>(qh, 1..=2, Noop) else {
            return say("refused");
        };
        let seat = self.seats.seats().next();
        let mut actions = actions.iter().map(String::as_str);
        let number = |a: Option<&str>| a.and_then(|v| v.parse::<f64>().ok()).unwrap_or_else(|| usage());
        let mut time = 0;
        while let Some(action) = actions.next() {
            time += 10;
            let pointer = match action {
                "abs-on" => {
                    let name = actions.next().unwrap_or_else(|| usage());
                    let named = |o: &wl_output::WlOutput| self.outputs.info(o).is_some_and(|i| i.name.as_deref() == Some(name));
                    let output = self.outputs.outputs().find(named).expect("an output with that name");
                    manager.create_virtual_pointer_with_output(seat.as_ref(), Some(&output), qh, Noop)
                }
                _ => manager.create_virtual_pointer(seat.as_ref(), qh, Noop),
            };
            match action {
                "abs" | "abs-on" => {
                    let (x, y) = (number(actions.next()), number(actions.next()));
                    // In thousandths of the area.
                    pointer.motion_absolute(time, x as u32, y as u32, 1000, 1000);
                }
                "rel" => pointer.motion(time, number(actions.next()), number(actions.next())),
                "click" => {
                    pointer.button(time, 0x110, wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    pointer.button(time + 5, 0x110, wl_pointer::ButtonState::Released);
                }
                "scroll" => {
                    pointer.axis_source(wl_pointer::AxisSource::Wheel);
                    let clicks = number(actions.next());
                    pointer.axis_discrete(time, wl_pointer::Axis::VerticalScroll, 15.0 * clicks, clicks as i32);
                }
                _ => usage(),
            }
            pointer.frame();
            pointer.destroy();
            conn.roundtrip().expect("roundtrip");
            std::thread::sleep(Duration::from_millis(100));
        }
        say("done");
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, pointer: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let (x, y) = event.position;
            match &event.kind {
                PointerEventKind::Enter { serial } => {
                    say(&format!("enter {x:.0} {y:.0}"));
                    if let Some((warp, to_x, to_y)) = &self.warp {
                        warp.warp_pointer(&event.surface, pointer, *to_x, *to_y, *serial);
                        say("warp asked");
                    }
                }
                PointerEventKind::Leave { .. } => say("leave"),
                PointerEventKind::Motion { .. } => say(&format!("motion {x:.0} {y:.0}")),
                PointerEventKind::Press { button, .. } => say(&format!("button {button} pressed")),
                PointerEventKind::Release { button, .. } => say(&format!("button {button} released")),
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    if vertical.absolute != 0.0 {
                        say(&format!("axis vertical {}", vertical.absolute));
                    }
                    if horizontal.absolute != 0.0 {
                        say(&format!("axis horizontal {}", horizontal.absolute));
                    }
                }
            }
        }
    }
}

/// What to set as the gamma table: `warm`, `linear` or `bad`.
struct GammaTable(String);

impl Dispatch2<ZwlrGammaControlV1, App> for GammaTable {
    fn event(&self, app: &mut App, control: &ZwlrGammaControlV1, event: zwlr_gamma_control_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            zwlr_gamma_control_v1::Event::GammaSize { size } => {
                say(&format!("size {size}"));
                let ramp = |scale: f64| (0..size).map(move |i| ((i as f64 / (size - 1).max(1) as f64) * 65535.0 * scale) as u16);
                let mut table: Vec<u16> = match self.0.as_str() {
                    "warm" => ramp(1.0).chain(ramp(0.8)).chain(ramp(0.6)).collect(),
                    _ => ramp(1.0).chain(ramp(1.0)).chain(ramp(1.0)).collect(),
                };
                if self.0 == "bad" {
                    table.pop();
                }
                let fd = rustix::fs::memfd_create("gamma", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
                let bytes: Vec<u8> = table.iter().flat_map(|v| v.to_ne_bytes()).collect();
                rustix::io::write(&fd, &bytes).expect("write");
                rustix::fs::seek(&fd, rustix::fs::SeekFrom::Start(0)).expect("seek");
                control.set_gamma(std::os::fd::AsFd::as_fd(&fd));
                say("set");
            }
            zwlr_gamma_control_v1::Event::Failed => {
                say("failed");
                app.exit = true;
            }
            _ => {}
        }
    }
}

struct Gesture;

impl Dispatch2<ZwpPointerGestureSwipeV1, App> for Gesture {
    fn event(&self, _: &mut App, _: &ZwpPointerGestureSwipeV1, event: zwp_pointer_gesture_swipe_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_pointer_gesture_swipe_v1::Event;
        match event {
            Event::Begin { fingers, .. } => say(&format!("swipe begin {fingers}")),
            Event::Update { dx, dy, .. } => say(&format!("swipe update {dx:.0} {dy:.0}")),
            Event::End { cancelled, .. } => say(&format!("swipe end{}", if cancelled != 0 { " cancelled" } else { "" })),
            _ => {}
        }
    }
}

impl Dispatch2<ZwpPointerGesturePinchV1, App> for Gesture {
    fn event(&self, _: &mut App, _: &ZwpPointerGesturePinchV1, event: zwp_pointer_gesture_pinch_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_pointer_gesture_pinch_v1::Event;
        match event {
            Event::Begin { fingers, .. } => say(&format!("pinch begin {fingers}")),
            Event::Update { scale, .. } => say(&format!("pinch update {scale:.2}")),
            Event::End { cancelled, .. } => say(&format!("pinch end{}", if cancelled != 0 { " cancelled" } else { "" })),
            _ => {}
        }
    }
}

impl Dispatch2<ZwpPointerGestureHoldV1, App> for Gesture {
    fn event(&self, _: &mut App, _: &ZwpPointerGestureHoldV1, event: zwp_pointer_gesture_hold_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_pointer_gesture_hold_v1::Event;
        match event {
            Event::Begin { fingers, .. } => say(&format!("hold begin {fingers}")),
            Event::End { cancelled, .. } => say(&format!("hold end{}", if cancelled != 0 { " cancelled" } else { "" })),
            _ => {}
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, qh: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let (w, h) = (configure.new_size.0.map_or(300, |w| w.get()), configure.new_size.1.map_or(200, |h| h.get()));
        let surface = window.wl_surface().clone();
        self.fill(&surface, w, h);
        if self.timer.is_some() && !std::mem::replace(&mut self.drawn, true) {
            let qh = qh.clone();
            let settle = Timer::from_duration(Duration::from_millis(300));
            self.loop_handle.insert_source(settle, move |_, _, app| {
                app.send_timed(&qh);
                TimeoutAction::Drop
            })
            .expect("timer");
        }
    }
}

struct Noop;

impl<I: wayland_client::Proxy> Dispatch2<I, App> for Noop {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
            if let Some(pointer) = self.pointer.clone() {
                self.follow_gestures(qh, &pointer);
            }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        if let Some(sent) = self.sent.take() {
            say(&format!("shown after {} ms", sent.elapsed().as_millis()));
            self.exit = true;
        }
    }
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
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
