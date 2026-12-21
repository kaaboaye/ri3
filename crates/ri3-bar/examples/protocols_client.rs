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
//!     protocols_client cursor TITLE                a window that sets a cursor of its own when the pointer comes in, and
//!                                                  then asks that one for frame callbacks without drawing anything new,
//!                                                  as an animated cursor that stands still does; prints `cursor frame`
//!                                                  for each
//!     protocols_client fifo TITLE                  two commits after a pause, the second waits for the first
//!     protocols_client timed TITLE MS              a window whose second picture is for MS milliseconds later
//!                                                  (`commit-timing`); prints `shown after N ms` when it is drawn
//!     protocols_client damage TITLE scale|viewport a window drawn at twice its size (`buffer_scale` 2, or a viewport
//!                                                  to half the size) in three pictures, each a new buffer that is black
//!                                                  where it is not damaged: all red, then the left half green
//!                                                  (`damage_buffer`), then the bottom right quarter blue (`damage` in
//!                                                  the surface's coordinates); prints `drawn` and stays
//!     protocols_client reuse TITLE N               a window that draws N more pictures, each when the compositor
//!                                                  says it showed the last (`wl_surface.frame`, as GTK does), into
//!                                                  its last buffer if it got it back by then (`wl_buffer.release`):
//!                                                  prints `reused`, or `held` and takes a new one
//!     protocols_client video TITLE FPS N           a window that plays N pictures at FPS as mpv does with `wlshm`: each
//!                                                  a gradient that moves, in a free buffer of its own
//!                                                  (`wl_buffer.release`), all damaged, with a frame callback (the next
//!                                                  waits for it, and asks for the one after it at once, as mpv does)
//!                                                  and presentation feedback, and
//!                                                  says it shows video (`content-type`); prints `played N in MS ms`
//!     protocols_client small TITLE FPS N           a window that draws N small updates (a 16x16 cell) at FPS into a
//!                                                  reused `wl_shm` buffer, with its frame callback in the same commit
//!                                                  and no presentation feedback or video content-type; prints
//!                                                  `played N in MS ms`
//!     protocols_client gamma OUTPUT warm|linear|bad   takes the gamma control of an output (`wlr-gamma-control`),
//!                                                  prints `size N` and sets a warm, linear or wrongly sized table
//!                                                  (`set`), or prints `failed`; stays until killed
//!     protocols_client workspaces                  the workspaces (`ext-workspace`), one line at every `done`:
//!                                                  `OUTPUT: NAME[*!] …` per group (* active, ! urgent); on stdin
//!                                                  `activate NAME`, `assign NAME OUTPUT`, `create OUTPUT NAME`, each
//!                                                  with a commit
//!     protocols_client record TITLE N              N frames of a window (`ext-image-copy-capture` of a toplevel), each
//!                                                  as `frame WxH COLOR after MS ms`; one that fails as `failed REASON`
//!     protocols_client sandbox APP_ID SOCKET       makes a socket for apps in a sandbox, as Flatpak does
//!                                                  (`security-context`), prints `listening` and stays until stdin
//!                                                  closes; then the socket is closed too
//!     protocols_client fixes                       makes a registry and destroys it through `wl_fixes`, prints `fixed`
//!     protocols_client vpointer ACTION…            a virtual pointer (`wlr-virtual-pointer`) does each of: `abs X Y`
//!                                                  (on the whole layout), `abs-on OUTPUT X Y`, `rel DX DY`, `click`,
//!                                                  `hold MS` (the left button, for MS milliseconds), `scroll DY`,
//!                                                  `path DX DY STEPS MS` (the left button held along STEPS motions
//!                                                  of DX,DY in all, MS apart, as a hand drags); prints `done` or
//!                                                  `refused`
//!     protocols_client scale TITLE                 a window that prints the scale each of its surfaces is told
//!                                                  (`wp-fractional-scale`, in 120ths): `fraction window|subsurface N`;
//!                                                  on stdin `surface` makes the surface of a subsurface (on no window
//!                                                  yet) and `subsurface` makes it one, with a picture; prints `done`
//!                                                  after each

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
use smithay_client_toolkit::subcompositor::SubcompositorState;
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::{wl_fixes::WlFixes, wl_output, wl_pointer, wl_seat, wl_shm, wl_subsurface, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::commit_timing::v1::client::{
    wp_commit_timer_v1::WpCommitTimerV1, wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1,
};
use wayland_protocols::wp::fifo::v1::client::{wp_fifo_manager_v1::WpFifoManagerV1, wp_fifo_v1::WpFifoV1};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1::WpPointerWarpV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::security_context::v1::client::wp_security_context_manager_v1::WpSecurityContextManagerV1;
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};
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
    tablet_seat: Option<ZwpTabletSeatV2>,
    /// `cursor`: whether it sets a cursor of its own, and the surface of that one.
    own_cursor: bool,
    cursor: Option<wl_surface::WlSurface>,
    /// `timed`: the timer, how far ahead, and when the picture was sent.
    timer: Option<(WpCommitTimerV1, Duration)>,
    fifo: Option<WpFifoV1>,
    sent: Option<std::time::Instant>,
    drawn: bool,
    /// `damage`: whether through a viewport, the window's size, and the pictures drawn so far.
    damage: Option<(bool, (i32, i32), u32)>,
    /// `reuse`: pictures still to draw, their size, and the buffer of the last one.
    reuse_left: Option<u32>,
    viewport: Option<wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport>,
    reuse_size: (i32, i32),
    reuse_buffer: Option<smithay_client_toolkit::shm::slot::Buffer>,
    workspaces: Workspaces,
    record: Record,
    video: Option<Video>,
    scale: Option<Scale>,
}

/// What `scale` made: the surface of the subsurface, and the subsurface once it is one.
struct Scale {
    subcompositor: SubcompositorState,
    fractions: WpFractionalScaleManagerV1,
    surface: Option<wl_surface::WlSurface>,
    subsurface: Option<wl_subsurface::WlSubsurface>,
}

/// `scale`: which surface a `wp_fractional_scale_v1` is for.
struct Fraction(&'static str);

impl Dispatch2<WpFractionalScaleV1, App> for Fraction {
    fn event(&self, _: &mut App, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            say(&format!("fraction {} {scale}", self.0));
        }
    }
}

/// What `video` or `small` plays.
struct Video {
    presentation: Option<WpPresentation>,
    /// When true, only a 16x16 cell changes per frame and the frame callback goes in the same commit.
    small: bool,
    interval: Duration,
    left: u32,
    played: u32,
    size: (i32, i32),
    buffers: Vec<smithay_client_toolkit::shm::slot::Buffer>,
    /// A frame callback is outstanding; a picture that is due meanwhile waits for it.
    waiting: bool,
    /// The next frame callback was asked for already (with no commit yet), as mpv does as soon as it has the last.
    asked: bool,
    due: bool,
    began: Option<std::time::Instant>,
}

/// What `record` knows.
#[derive(Default)]
struct Record {
    toplevels: Vec<(ExtForeignToplevelHandleV1, String)>,
    session: Option<ExtImageCopyCaptureSessionV1>,
    size: (u32, u32),
    frames_left: u32,
    buffer: Option<smithay_client_toolkit::shm::slot::Buffer>,
    asked: Option<std::time::Instant>,
}

/// What `workspaces` heard.
#[derive(Default)]
struct Workspaces {
    manager: Option<ExtWorkspaceManagerV1>,
    /// Group, its outputs' names.
    groups: Vec<(ExtWorkspaceGroupHandleV1, Vec<String>)>,
    /// Workspace, name, state, coordinates, its group.
    workspaces: Vec<(ExtWorkspaceHandleV1, String, u32, u32, Option<ExtWorkspaceGroupHandleV1>)>,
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
        tablet_seat: None,
        own_cursor: false,
        cursor: None,
        fifo: None,
        timer: None,
        sent: None,
        drawn: false,
        damage: None,
        reuse_left: None,
        viewport: None,
        reuse_size: (0, 0),
        reuse_buffer: None,
        workspaces: Workspaces::default(),
        record: Record::default(),
        video: None,
        scale: None,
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
        Some("tablet") => {
            let manager: ZwpTabletManagerV2 = globals.bind(&qh, 1..=1, Noop).expect("zwp_tablet_manager_v2");
            let seat = app.seats.seats().next().expect("seat");
            app.tablet_seat = Some(manager.get_tablet_seat(&seat, &qh, Tablet));
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
        }
        Some("cursor") => {
            app.own_cursor = true;
            let window = app.new_window(&globals, &qh, &arg(1));
            app.show(window);
        }
        Some("fifo") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: WpFifoManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_fifo_manager_v1");
            app.fifo = Some(manager.get_fifo(window.wl_surface(), &qh, Noop));
            app.show(window);
        }
        Some("timed") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let manager: WpCommitTimingManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_commit_timing_manager_v1");
            let timer = manager.get_timer(window.wl_surface(), &qh, Noop);
            app.timer = Some((timer, Duration::from_millis(arg(2).parse().unwrap_or_else(|_| usage()))));
            app.show(window);
        }
        Some("damage") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let viewport = match arg(2).as_str() {
                "scale" => {
                    window.wl_surface().set_buffer_scale(2);
                    false
                }
                "viewport" => true,
                _ => usage(),
            };
            if viewport {
                let viewporter: wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter =
                    globals.bind(&qh, 1..=1, Noop).expect("wp_viewporter");
                app.viewport = Some(viewporter.get_viewport(window.wl_surface(), &qh, Noop));
            }
            app.damage = Some((viewport, (0, 0), 0));
            app.show(window);
        }
        Some("reuse") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let pictures = arg(2).parse().unwrap_or_else(|_| usage());
            app.reuse_left = Some(pictures);
            app.show(window);
        }
        Some("video") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let fps: f64 = arg(2).parse().unwrap_or_else(|_| usage());
            let pictures = arg(3).parse().unwrap_or_else(|_| usage());
            let manager: WpContentTypeManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_content_type_manager_v1");
            manager.get_surface_content_type(window.wl_surface(), &qh, Noop).set_content_type(wp_content_type_v1::Type::Video);
            app.video = Some(Video {
                presentation: Some(globals.bind(&qh, 1..=2, Noop).expect("wp_presentation")),
                small: false,
                interval: Duration::from_secs_f64(1.0 / fps),
                left: pictures,
                played: 0,
                size: (0, 0),
                buffers: Vec::new(),
                waiting: false,
                asked: false,
                due: false,
                began: None,
            });
            app.show(window);
        }
        Some("small") => {
            let window = app.new_window(&globals, &qh, &arg(1));
            let fps: f64 = arg(2).parse().unwrap_or_else(|_| usage());
            let pictures = arg(3).parse().unwrap_or_else(|_| usage());
            app.video = Some(Video {
                presentation: None,
                small: true,
                interval: Duration::from_secs_f64(1.0 / fps),
                left: pictures,
                played: 0,
                size: (0, 0),
                buffers: Vec::new(),
                waiting: false,
                asked: false,
                due: false,
                began: None,
            });
            app.show(window);
        }
        Some("gamma") => {
            let name = arg(1);
            let named = |o: &wl_output::WlOutput| app.outputs.info(o).is_some_and(|i| i.name.as_deref() == Some(&name));
            let output = app.outputs.outputs().find(named).expect("an output with that name");
            let manager: ZwlrGammaControlManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("zwlr_gamma_control_manager_v1");
            manager.get_gamma_control(&output, &qh, GammaTable(arg(2)));
        }
        Some("scale") => {
            let compositor = app.compositor.wl_compositor().clone();
            let subcompositor = SubcompositorState::bind(compositor, &globals, &qh).expect("wl_subcompositor");
            let fractions: WpFractionalScaleManagerV1 =
                globals.bind(&qh, 1..=1, Noop).expect("wp_fractional_scale_manager_v1");
            let window = app.new_window(&globals, &qh, &arg(1));
            fractions.get_fractional_scale(window.wl_surface(), &qh, Fraction("window"));
            app.scale = Some(Scale { subcompositor, fractions, surface: None, subsurface: None });
            app.show(window);
            let (sender, lines) = smithay_client_toolkit::reexports::calloop::channel::channel();
            std::thread::spawn(move || std::io::stdin().lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
            let handle = qh.clone();
            app.loop_handle
                .insert_source(lines, move |event, _, app| {
                    use smithay_client_toolkit::reexports::calloop::channel::Event;
                    let Event::Msg(line) = event else { return app.exit = true };
                    app.scale_action(&line, &handle);
                })
                .expect("stdin");
        }
        Some("workspaces") => {
            app.workspaces.manager = Some(globals.bind(&qh, 1..=1, WorkspaceEvents).expect("ext_workspace_manager_v1"));
            let (sender, lines) = smithay_client_toolkit::reexports::calloop::channel::channel();
            std::thread::spawn(move || std::io::stdin().lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
            app.loop_handle
                .insert_source(lines, |event, _, app| {
                    use smithay_client_toolkit::reexports::calloop::channel::Event;
                    let Event::Msg(line) = event else { return app.exit = true };
                    app.workspace_action(&line);
                })
                .expect("stdin");
        }
        Some("record") => {
            let _list: ExtForeignToplevelListV1 = globals.bind(&qh, 1..=1, Capture).expect("ext_foreign_toplevel_list_v1");
            let title = arg(1);
            let find = |app: &App| app.record.toplevels.iter().find(|(_, t)| *t == title).map(|(h, _)| h.clone());
            // Through the event loop, which reads what comes (a roundtrip would take it away from there).
            for _ in 0..50 {
                if find(&app).is_some() {
                    break;
                }
                event_loop.dispatch(Duration::from_millis(20), &mut app).expect("dispatch");
            }
            let handle = find(&app).expect("such a window");
            let sources: ExtForeignToplevelImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("toplevel sources");
            let source: ExtImageCaptureSourceV1 = sources.create_source(&handle, &qh, Noop);
            let manager: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("ext_image_copy_capture_manager_v1");
            app.record.frames_left = arg(2).parse().unwrap_or_else(|_| usage());
            app.record.session = Some(manager.create_session(&source, Options::empty(), &qh, Capture));
        }
        Some("sandbox") => {
            use std::os::fd::AsFd;
            let manager: WpSecurityContextManagerV1 = globals.bind(&qh, 1..=1, Noop).expect("wp_security_context_manager_v1");
            let path = arg(2);
            let _ = std::fs::remove_file(&path);
            let socket = std::os::unix::net::UnixListener::bind(&path).expect("a socket");
            let (closes, keep) = std::io::pipe().expect("a pipe");
            let context = manager.create_listener(socket.as_fd(), closes.as_fd(), &qh, Noop);
            context.set_sandbox_engine("org.flatpak".into());
            context.set_app_id(arg(1));
            context.set_instance_id("1".into());
            context.commit();
            conn.roundtrip().expect("roundtrip");
            // The compositor has them now.
            drop((socket, closes));
            say("listening");
            let _ = std::io::stdin().lines().count();
            drop(keep);
            let _ = std::fs::remove_file(&path);
            return;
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

    /// `scale`: `surface` makes the surface of a subsurface of the window, `subsurface` makes it one, with a picture.
    fn scale_action(&mut self, line: &str, qh: &QueueHandle<App>) {
        let Some(parent) = self.window.as_ref().map(|w| w.wl_surface().clone()) else { return };
        match line {
            "surface" => {
                let surface = self.compositor.create_surface_with_data(qh, Some(parent), 1, ());
                let Some(scale) = self.scale.as_mut() else { return };
                scale.fractions.get_fractional_scale(&surface, qh, Fraction("subsurface"));
                scale.surface = Some(surface);
            }
            "subsurface" => {
                let Some(scale) = self.scale.as_mut() else { return };
                let Some(surface) = scale.surface.clone() else { return };
                scale.subsurface = scale.subcompositor.subsurface_from_surface(&surface, qh);
                self.fill(&surface, 20, 20);
                parent.commit();
            }
            _ => return,
        }
        say("done");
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

    /// `damage`: the next of the three pictures, in a new buffer of twice the window's size.
    fn draw_damage(&mut self, qh: &QueueHandle<App>) {
        let (Some(window), Some((viewport, (w, h), step))) = (&self.window, self.damage) else { return };
        let surface = window.wl_surface().clone();
        let (bw, bh) = (w * 2, h * 2);
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((bw * bh * 4) as usize, &self.shm).expect("pool"));
        let (buffer, canvas) = pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888).expect("buffer");
        // Red everywhere, then black but for the left half in green, then black but for the bottom right quarter.
        let (color, area) = match step {
            0 => (0xff_ff_00_00u32, (0, 0, bw, bh)),
            1 => (0xff_00_ff_00, (0, 0, bw / 2, bh)),
            _ => (0xff_00_00_ff, (bw / 2, bh / 2, bw / 2, bh / 2)),
        };
        for (i, pixel) in canvas.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = ((i as i32) % bw, (i as i32) / bw);
            let inside = x >= area.0 && x < area.0 + area.2 && y >= area.1 && y < area.1 + area.3;
            pixel.copy_from_slice(&if inside { color } else { 0xff_00_00_00 }.to_le_bytes());
        }
        if let Some(viewport) = self.viewport.as_ref().filter(|_| viewport) {
            viewport.set_destination(w, h);
        }
        buffer.attach_to(&surface).expect("attach");
        match step {
            // In the buffer's coordinates, then in the surface's: half of them.
            0 | 1 => surface.damage_buffer(area.0, area.1, area.2, area.3),
            _ => surface.damage(area.0 / 2, area.1 / 2, area.2 / 2, area.3 / 2),
        }
        if step < 2 {
            surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        }
        surface.commit();
        self.damage = Some((viewport, (w, h), step + 1));
        if step == 2 {
            say("drawn");
        }
    }

    /// `reuse`: the next picture, into the buffer of the last one if the compositor gave that back, else into a new
    /// one, as GTK 3 does; with a frame callback for the one after it.
    fn draw_reusing(&mut self, qh: &QueueHandle<App>) {
        let Some(window) = &self.window else { return };
        let surface = window.wl_surface().clone();
        let (w, h) = self.reuse_size;
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let free = self.reuse_buffer.as_ref().is_some_and(|buffer| buffer.canvas(pool).is_some());
        if self.reuse_buffer.is_some() {
            say(if free { "reused" } else { "held" });
        }
        if !free {
            self.reuse_buffer = Some(pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888).expect("buffer").0);
        }
        // Another picture each time.
        self.color ^= 0x00_40_00_00;
        let buffer = self.reuse_buffer.as_ref().expect("a buffer");
        let canvas = buffer.canvas(pool).expect("a free buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&self.color.to_le_bytes());
        }
        buffer.attach_to(&surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
        surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        surface.commit();
    }

    /// `video`: the next picture, if its frame callback came, else once it comes.
    fn play(&mut self, qh: &QueueHandle<App>) {
        let (Some(window), Some(video)) = (&self.window, self.video.as_mut()) else { return };
        if video.waiting {
            video.due = true;
            return;
        }
        if video.left == 0 {
            let took = video.began.map_or(0, |began| began.elapsed().as_millis());
            say(&format!("played {} in {took} ms", video.played));
            self.exit = true;
            return;
        }
        let surface = window.wl_surface().clone();
        let (w, h) = video.size;
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4 * 2) as usize, &self.shm).expect("pool"));
        let index = match video.buffers.iter().position(|buffer| buffer.canvas(pool).is_some()) {
            Some(index) => index,
            None => {
                video.buffers.push(pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer").0);
                video.buffers.len() - 1
            }
        };
        // Every pixel a little different, as in a video: a gradient that moves.
        self.color = self.color.wrapping_add(0x00_03_05_07);
        let buffer = &video.buffers[index];
        let canvas = buffer.canvas(pool).expect("a free buffer");
        if video.small {
            let first = video.played == 0;
            if first {
                for pixel in canvas.as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&0xff_10_10_10u32.to_le_bytes());
                }
            }
            let (cw, ch) = (16.min(w), 16.min(h));
            let (cx, cy) = (16.min(w - cw), 16.min(h - ch));
            let cell = (self.color | 0xff_00_00_00).to_le_bytes();
            for y in cy..cy + ch {
                let row = &mut canvas[y as usize * w as usize * 4..(y as usize + 1) * w as usize * 4];
                for x in cx..cx + cw {
                    let i = x as usize * 4;
                    row[i..i + 4].copy_from_slice(&cell);
                }
            }
            buffer.attach_to(&surface).expect("attach");
            if first {
                surface.damage_buffer(0, 0, w, h);
            } else {
                surface.damage_buffer(cx, cy, cw, ch);
            }
        } else {
            for (y, row) in canvas.chunks_exact_mut(w as usize * 4).enumerate() {
                let shade = self.color.wrapping_add((y as u32) << 8);
                for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    pixel.copy_from_slice(&(shade.wrapping_add(x as u32 * 0x01_00_01) | 0xff_00_00_00).to_le_bytes());
                }
            }
            buffer.attach_to(&surface).expect("attach");
            surface.damage_buffer(0, 0, w, h);
        }
        if !std::mem::take(&mut video.asked) {
            surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
        }
        if let Some(presentation) = &video.presentation {
            presentation.feedback(&surface, qh, Noop);
        }
        surface.commit();
        video.waiting = true;
        video.due = false;
        video.left -= 1;
        video.played += 1;
        video.began.get_or_insert_with(std::time::Instant::now);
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

    fn workspace_action(&mut self, line: &str) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let w = &self.workspaces;
        let workspace = |name: &str| w.workspaces.iter().find(|ws| ws.1 == name).map(|ws| ws.0.clone());
        let group = |output: &str| w.groups.iter().find(|g| g.1.iter().any(|o| o == output)).map(|g| g.0.clone());
        match words[..] {
            ["activate", name] => workspace(name).expect("such a workspace").activate(),
            ["assign", name, output] => workspace(name).expect("such a workspace").assign(&group(output).expect("such a group")),
            ["create", output, name] => group(output).expect("such a group").create_workspace(name.to_string()),
            _ => usage(),
        }
        if let Some(manager) = &self.workspaces.manager {
            manager.commit();
        }
    }

    fn say_workspaces(&self) {
        let w = &self.workspaces;
        let groups: Vec<String> = w
            .groups
            .iter()
            .map(|(group, outputs)| {
                let mut members: Vec<_> = w.workspaces.iter().filter(|ws| ws.4.as_ref() == Some(group)).collect();
                members.sort_by_key(|ws| ws.3);
                let names: Vec<String> = members
                    .iter()
                    .map(|ws| format!("{}{}{}", ws.1, if ws.2 & 1 != 0 { "*" } else { "" }, if ws.2 & 2 != 0 { "!" } else { "" }))
                    .collect();
                format!("{}: {}", outputs.join(","), names.join(" "))
            })
            .collect();
        say(&groups.join(" | "));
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
                    // In thousandths of the area, to a thousandth of those.
                    pointer.motion_absolute(time, (x * 1000.0) as u32, (y * 1000.0) as u32, 1_000_000, 1_000_000);
                }
                "rel" => pointer.motion(time, number(actions.next()), number(actions.next())),
                "click" => {
                    pointer.button(time, 0x110, wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    pointer.button(time + 5, 0x110, wl_pointer::ButtonState::Released);
                }
                "hold" => {
                    let ms = number(actions.next());
                    pointer.button(time, 0x110, wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    conn.roundtrip().expect("roundtrip");
                    std::thread::sleep(Duration::from_millis(ms as u64));
                    pointer.button(time + ms as u32, 0x110, wl_pointer::ButtonState::Released);
                }
                "drag" => {
                    let (dx, dy) = (number(actions.next()), number(actions.next()));
                    pointer.button(time, 0x110, wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    pointer.motion(time + 5, dx, dy);
                    pointer.frame();
                    pointer.button(time + 10, 0x110, wl_pointer::ButtonState::Released);
                }
                "path" => {
                    let (dx, dy) = (number(actions.next()), number(actions.next()));
                    let (steps, ms) = (number(actions.next()).max(1.0), number(actions.next()));
                    pointer.button(time, 0x110, wl_pointer::ButtonState::Pressed);
                    pointer.frame();
                    conn.roundtrip().expect("roundtrip");
                    for step in 1..=steps as u32 {
                        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
                        pointer.motion(time + step * ms as u32, dx / steps, dy / steps);
                        pointer.frame();
                        conn.flush().expect("flush");
                    }
                    time += steps as u32 * ms as u32;
                    pointer.button(time + 1, 0x110, wl_pointer::ButtonState::Released);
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
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, pointer: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let (x, y) = event.position;
            if let PointerEventKind::Enter { serial } = &event.kind
                && self.own_cursor
            {
                let surface = self.cursor.get_or_insert_with(|| self.compositor.create_surface(qh)).clone();
                surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
                let color = std::mem::replace(&mut self.color, 0xff_ff_ff_00);
                self.fill(&surface, 16, 16);
                self.color = color;
                pointer.set_cursor(*serial, Some(&surface), 0, 0);
            }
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

struct Capture;

impl Dispatch2<ExtForeignToplevelListV1, App> for Capture {
    fn event(&self, app: &mut App, _: &ExtForeignToplevelListV1, event: ext_foreign_toplevel_list_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            app.record.toplevels.push((toplevel, String::new()));
        }
    }

    wayland_client::event_created_child!(App, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, Capture),
    ]);
}

impl Dispatch2<ExtForeignToplevelHandleV1, App> for Capture {
    fn event(&self, app: &mut App, handle: &ExtForeignToplevelHandleV1, event: ext_foreign_toplevel_handle_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        if let ext_foreign_toplevel_handle_v1::Event::Title { title } = event
            && let Some(t) = app.record.toplevels.iter_mut().find(|(h, _)| h == handle)
        {
            t.1 = title;
        }
    }
}

impl App {
    fn next_frame(&mut self, qh: &QueueHandle<App>) {
        if self.record.frames_left == 0 {
            self.exit = true;
            return;
        }
        self.record.frames_left -= 1;
        let (w, h) = self.record.size;
        let pool = self.pool.get_or_insert_with(|| SlotPool::new((w * h * 4) as usize, &self.shm).expect("pool"));
        let (buffer, _) = pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888).expect("buffer");
        let session = self.record.session.as_ref().expect("a session");
        let frame = session.create_frame(qh, Capture);
        frame.attach_buffer(buffer.wl_buffer());
        frame.damage_buffer(0, 0, w as i32, h as i32);
        frame.capture();
        self.record.buffer = Some(buffer);
        self.record.asked = Some(std::time::Instant::now());
    }
}

impl Dispatch2<ExtImageCopyCaptureSessionV1, App> for Capture {
    fn event(&self, app: &mut App, _: &ExtImageCopyCaptureSessionV1, event: ext_image_copy_capture_session_v1::Event, _: &Connection, qh: &QueueHandle<App>) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => app.record.size = (width, height),
            Event::Done if app.record.buffer.is_none() => app.next_frame(qh),
            Event::Stopped => {
                say("stopped");
                app.exit = true;
            }
            _ => {}
        }
    }
}

impl Dispatch2<ExtImageCopyCaptureFrameV1, App> for Capture {
    fn event(&self, app: &mut App, frame: &ExtImageCopyCaptureFrameV1, event: ext_image_copy_capture_frame_v1::Event, _: &Connection, qh: &QueueHandle<App>) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => {
                let after = app.record.asked.map_or(0, |a| a.elapsed().as_millis());
                let color = match (&app.record.buffer, &mut app.pool) {
                    (Some(buffer), Some(pool)) => buffer.canvas(pool).map(|c| format!("{:02x}{:02x}{:02x}", c[2], c[1], c[0])),
                    _ => None,
                };
                let (w, h) = app.record.size;
                say(&format!("frame {w}x{h} {} after {after} ms", color.unwrap_or_default()));
                frame.destroy();
                app.next_frame(qh);
            }
            Event::Failed { reason } => {
                say(&format!("failed {reason:?}"));
                frame.destroy();
                // The session told the new constraints before.
                match reason.into_result() {
                    Ok(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints) => {
                        app.pool = None;
                        app.next_frame(qh);
                    }
                    _ => app.exit = true,
                }
            }
            _ => {}
        }
    }
}

struct WorkspaceEvents;

impl Dispatch2<ExtWorkspaceManagerV1, App> for WorkspaceEvents {
    fn event(&self, app: &mut App, _: &ExtWorkspaceManagerV1, event: ext_workspace_manager_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                app.workspaces.groups.push((workspace_group, Vec::new()));
            }
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                app.workspaces.workspaces.push((workspace, String::new(), 0, 0, None));
            }
            ext_workspace_manager_v1::Event::Done => app.say_workspaces(),
            ext_workspace_manager_v1::Event::Finished => app.exit = true,
            _ => {}
        }
    }

    wayland_client::event_created_child!(App, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, WorkspaceEvents),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, WorkspaceEvents),
    ]);
}

impl Dispatch2<ExtWorkspaceGroupHandleV1, App> for WorkspaceEvents {
    fn event(&self, app: &mut App, group: &ExtWorkspaceGroupHandleV1, event: ext_workspace_group_handle_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use ext_workspace_group_handle_v1::Event;
        let name = |o: &wl_output::WlOutput| app.outputs.info(o).and_then(|i| i.name).unwrap_or_default();
        match event {
            Event::OutputEnter { output } => {
                let name = name(&output);
                if let Some(g) = app.workspaces.groups.iter_mut().find(|g| g.0 == *group) {
                    g.1.push(name);
                }
            }
            Event::WorkspaceEnter { workspace } => {
                if let Some(ws) = app.workspaces.workspaces.iter_mut().find(|w| w.0 == workspace) {
                    ws.4 = Some(group.clone());
                }
            }
            Event::WorkspaceLeave { workspace } => {
                if let Some(ws) = app.workspaces.workspaces.iter_mut().find(|w| w.0 == workspace) {
                    ws.4 = None;
                }
            }
            Event::Removed => app.workspaces.groups.retain(|g| g.0 != *group),
            _ => {}
        }
    }
}

impl Dispatch2<ExtWorkspaceHandleV1, App> for WorkspaceEvents {
    fn event(&self, app: &mut App, handle: &ExtWorkspaceHandleV1, event: ext_workspace_handle_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        use ext_workspace_handle_v1::Event;
        let Some(ws) = app.workspaces.workspaces.iter_mut().find(|w| w.0 == *handle) else { return };
        match event {
            Event::Name { name } => ws.1 = name,
            Event::State { state } => ws.2 = state.into(),
            Event::Coordinates { coordinates } => {
                ws.3 = coordinates.get(..4).map_or(0, |b| u32::from_ne_bytes(b.try_into().unwrap()));
            }
            Event::Removed => {
                handle.destroy();
                app.workspaces.workspaces.retain(|w| w.0 != *handle);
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

struct Tablet;

impl Dispatch2<ZwpTabletSeatV2, App> for Tablet {
    fn event(&self, _: &mut App, _: &ZwpTabletSeatV2, event: zwp_tablet_seat_v2::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_tablet_seat_v2::Event;
        match event {
            Event::TabletAdded { .. } => say("tablet added"),
            Event::ToolAdded { .. } => say("tool added"),
            _ => {}
        }
    }

    wayland_client::event_created_child!(App, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, Tablet),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, Tablet),
    ]);
}

impl Dispatch2<ZwpTabletV2, App> for Tablet {
    fn event(&self, _: &mut App, _: &ZwpTabletV2, event: zwp_tablet_v2::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_tablet_v2::Event;
        match event {
            Event::Name { name } => say(&format!("tablet name {name}")),
            Event::Done => say("tablet done"),
            Event::Removed => say("tablet removed"),
            _ => {}
        }
    }
}

impl Dispatch2<ZwpTabletToolV2, App> for Tablet {
    fn event(&self, _: &mut App, _: &ZwpTabletToolV2, event: zwp_tablet_tool_v2::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_tablet_tool_v2::Event;
        match event {
            Event::Type { tool_type } => say(&format!("tool type {tool_type:?}")),
            Event::ProximityIn { .. } => say("proximity_in"),
            Event::ProximityOut => say("proximity_out"),
            Event::Down { .. } => say("down"),
            Event::Up => say("up"),
            Event::Motion { x, y } => say(&format!("tablet_motion {:.0} {:.0}", x, y)),
            Event::Pressure { pressure } => say(&format!("pressure {pressure}")),
            Event::Tilt { tilt_x, tilt_y } => say(&format!("tilt {:.1} {:.1}", tilt_x, tilt_y)),
            Event::Button { button, state, .. } => say(&format!("button {button} {state:?}")),
            Event::Removed => say("tool removed"),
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
        if let Some((viewport, size, 0)) = self.damage {
            // Its first picture, then one at each frame callback.
            let size = if size == (0, 0) { (w as i32, h as i32) } else { size };
            self.damage = Some((viewport, size, 0));
            self.draw_damage(qh);
            return;
        }
        if self.damage.is_some() {
            return;
        }
        if let Some(video) = self.video.as_mut() {
            if video.size == (0, 0) {
                video.size = (w as i32, h as i32);
                let interval = video.interval;
                let ticks = Timer::from_duration(interval);
                let handle = qh.clone();
                self.loop_handle
                    .insert_source(ticks, move |_, _, app| {
                        app.play(&handle);
                        TimeoutAction::ToDuration(interval)
                    })
                    .expect("timer");
                self.play(qh);
            }
            return;
        }
        if self.reuse_left.is_some() {
            // Its first picture, then one at each frame callback.
            if self.reuse_buffer.is_none() {
                self.reuse_size = (w as i32, h as i32);
                self.draw_reusing(qh);
            }
            return;
        }
        let surface = window.wl_surface().clone();
        self.fill(&surface, w, h);
        if (self.timer.is_some() || self.fifo.is_some()) && !std::mem::replace(&mut self.drawn, true) {
            let qh = qh.clone();
            let settle = Timer::from_duration(Duration::from_millis(300));
            self.loop_handle.insert_source(settle, move |_, _, app| {
                if let Some(fifo) = &app.fifo {
                    // One flush, no round trip or other request to wake the compositor after it draws.
                    fifo.set_barrier();
                    surface.commit();
                    fifo.wait_barrier();
                    surface.frame(&qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
                    surface.commit();
                    app.sent = Some(std::time::Instant::now());
                } else {
                    app.send_timed(&qh);
                }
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
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if self.cursor.as_ref() == Some(surface) {
            say("cursor frame");
            surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
            surface.commit();
            return;
        }
        if let Some(sent) = self.sent.take() {
            say(&format!("shown after {} ms", sent.elapsed().as_millis()));
            self.exit = true;
        }
        if self.damage.is_some_and(|(_, _, step)| (1..3).contains(&step)) {
            self.draw_damage(qh);
            return;
        }
        if let Some(video) = self.video.as_mut() {
            video.waiting = false;
            if video.due {
                self.play(qh);
            } else if video.left > 0 && !video.small {
                // The next one at once, in a message of its own: mpv's wayland code does so.
                surface.frame(qh, smithay_client_toolkit::compositor::FrameCallbackData(surface.clone()));
                video.asked = true;
            }
            return;
        }
        if let Some(left) = self.reuse_left.as_mut() {
            if *left == 0 {
                self.exit = true;
                return;
            }
            *left -= 1;
            self.draw_reusing(qh);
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
