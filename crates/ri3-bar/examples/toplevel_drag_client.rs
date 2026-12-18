//! Wayland client for testing `xdg-toplevel-drag-v1` (tab detaching, dragging, reattaching, cancelling and errors).
//!
//!     toplevel_drag_client main TITLE [COLOR]
//!
//! The top 60 px of the window act as a tab bar. Pressing the left button there starts a drag with
//! `xdg_toplevel_drag_v1`. Moving out of the tab bar (into y >= 60 or off the window) detaches a second toplevel
//! (`detached-tab`) and attaches it at offset (40, 20). Dropping over the tab bar reattaches and closes `detached-tab`;
//! dropping outside keeps `detached-tab` open; cancelling (Escape) reverts and closes `detached-tab`.
//!
//!     toplevel_drag_client error invalid_source|toplevel_attached|ongoing_drag
//!
//! Triggers one protocol error and prints whether the compositor raised the expected error code.

use std::io::Write;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowConfigure, WindowDecorations, WindowHandler};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::backend::WaylandError;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
    xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
};

const TAB_MIME: &str = "application/x-ri3-tab";
const TAB_BAR_HEIGHT: f64 = 60.0;
const ATTACH_OFFSET: (i32, i32) = (40, 20);
const DETACHED_SIZE: (i32, i32) = (300, 200);

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct ActiveDrag {
    _source: DragSource,
    toplevel_drag: XdgToplevelDragV1,
    dropped: bool,
    detached: bool,
}

struct App {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    xdg: XdgShell,
    data: DataDeviceManagerState,
    drag_manager: XdgToplevelDragManagerV1,
    device: Option<DataDevice>,
    pointer: Option<wl_pointer::WlPointer>,
    window: Window,
    detached_window: Option<Window>,
    color: u32,
    active_drag: Option<ActiveDrag>,
    last_main_size: Option<(i32, i32)>,
    drag_self: bool,
    error_mode: Option<String>,
    exit: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (title, color, drag_self, error_mode) = match args.first().map(String::as_str) {
        Some("main") => {
            let title = args.get(1).cloned().unwrap_or_else(|| "browser".into());
            let color = args.get(2).map_or(0x20_50_80, |c| u32::from_str_radix(c, 16).expect("RRGGBB"));
            (title, color, false, None)
        }
        Some("drag-self") => {
            let title = args.get(1).cloned().unwrap_or_else(|| "self-win".into());
            let color = args.get(2).map_or(0x40_70_40, |c| u32::from_str_radix(c, 16).expect("RRGGBB"));
            (title, color, true, None)
        }
        Some("error") => {
            let mode = args.get(1).cloned().expect("error kind");
            ("err-win".into(), 0x40_40_40, false, Some(mode))
        }
        _ => {
            eprintln!("usage: toplevel_drag_client main|drag-self TITLE [COLOR] | error invalid_source|toplevel_attached|ongoing_drag");
            std::process::exit(2);
        }
    };

    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg shell");
    let data = DataDeviceManagerState::bind(&globals, &qh).expect("data device manager");
    let drag_manager: XdgToplevelDragManagerV1 = globals.bind(&qh, 1..=1, NoEvents).expect("xdg_toplevel_drag_manager_v1");

    if error_mode.as_deref() == Some("invalid_source") {
        let source = data.create_drag_and_drop_source(&qh, [TAB_MIME], DndAction::Move);
        let _a = drag_manager.get_xdg_toplevel_drag(source.inner(), &qh, NoEvents);
        let _b = drag_manager.get_xdg_toplevel_drag(source.inner(), &qh, NoEvents);
        let _ = conn.flush();
        match queue.roundtrip(&mut dummy_app(&globals, &qh, compositor, shm, xdg, data, drag_manager, &title, color)) {
            Err(wayland_client::DispatchError::Backend(WaylandError::Protocol(err)))
                if err.code == xdg_toplevel_drag_manager_v1::Error::InvalidSource as u32 =>
            {
                say("error invalid_source ok");
                return;
            }
            other => {
                say(&format!("error invalid_source unexpected: {other:?}"));
                std::process::exit(1);
            }
        }
    }

    if error_mode.as_deref() == Some("toplevel_attached") {
        let source = data.create_drag_and_drop_source(&qh, [TAB_MIME], DndAction::Move);
        let td = drag_manager.get_xdg_toplevel_drag(source.inner(), &qh, NoEvents);
        let w1 = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
        let w2 = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
        td.attach(w1.xdg_toplevel(), 10, 10);
        td.attach(w2.xdg_toplevel(), 10, 10);
        let _ = conn.flush();
        match queue.roundtrip(&mut dummy_app(&globals, &qh, compositor, shm, xdg, data, drag_manager, &title, color)) {
            Err(wayland_client::DispatchError::Backend(WaylandError::Protocol(err)))
                if err.code == xdg_toplevel_drag_v1::Error::ToplevelAttached as u32 =>
            {
                say("error toplevel_attached ok");
                return;
            }
            other => {
                say(&format!("error toplevel_attached unexpected: {other:?}"));
                std::process::exit(1);
            }
        }
    }

    let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
    window.set_title(&title);
    window.set_app_id("toplevel_drag_client");
    window.commit();

    let mut app = App {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        compositor,
        shm,
        xdg,
        data,
        drag_manager,
        device: None,
        pointer: None,
        window,
        detached_window: None,
        color,
        active_drag: None,
        last_main_size: None,
        drag_self,
        error_mode,
        exit: false,
    };

    while !app.exit {
        match queue.blocking_dispatch(&mut app) {
            Ok(_) => {}
            Err(wayland_client::DispatchError::Backend(WaylandError::Protocol(err)))
                if app.error_mode.as_deref() == Some("ongoing_drag")
                    && err.code == xdg_toplevel_drag_v1::Error::OngoingDrag as u32 =>
            {
                say("error ongoing_drag ok");
                return;
            }
            Err(err) => {
                if app.error_mode.is_some() {
                    say(&format!("error unexpected: {err:?}"));
                    std::process::exit(1);
                }
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dummy_app(
    globals: &wayland_client::globals::GlobalList,
    qh: &QueueHandle<App>,
    compositor: CompositorState,
    shm: Shm,
    xdg: XdgShell,
    data: DataDeviceManagerState,
    drag_manager: XdgToplevelDragManagerV1,
    title: &str,
    color: u32,
) -> App {
    let window = xdg.create_window(compositor.create_surface(qh), WindowDecorations::RequestServer, qh);
    window.set_title(title);
    App {
        registry: RegistryState::new(globals),
        seats: SeatState::new(globals, qh),
        outputs: OutputState::new(globals, qh),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        compositor,
        shm,
        xdg,
        data,
        drag_manager,
        device: None,
        pointer: None,
        window,
        detached_window: None,
        color,
        active_drag: None,
        last_main_size: None,
        drag_self: false,
        error_mode: None,
        exit: false,
    }
}

impl App {
    fn fill(&mut self, surface: &wl_surface::WlSurface, (w, h): (i32, i32), rgb: u32) {
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer");
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel.copy_from_slice(&rgb.to_le_bytes());
        }
        buffer.attach_to(surface).expect("attach");
        surface.damage_buffer(0, 0, w, h);
    }

    fn start_drag(&mut self, qh: &QueueHandle<App>, serial: u32) {
        let Some(device) = &self.device else { return };
        let source = self.data.create_drag_and_drop_source(qh, [TAB_MIME], DndAction::Move);
        let toplevel_drag = self.drag_manager.get_xdg_toplevel_drag(source.inner(), qh, NoEvents);
        source.start_drag(device, self.window.wl_surface(), None, serial);
        if self.error_mode.as_deref() == Some("ongoing_drag") {
            toplevel_drag.destroy();
            return;
        }
        if self.drag_self {
            toplevel_drag.attach(self.window.xdg_toplevel(), ATTACH_OFFSET.0, ATTACH_OFFSET.1);
        }
        self.active_drag = Some(ActiveDrag {
            _source: source,
            toplevel_drag,
            dropped: false,
            detached: self.drag_self,
        });
        say("drag started");
    }

    fn detach_tab(&mut self, qh: &QueueHandle<App>) {
        let Some(drag) = self.active_drag.as_mut() else { return };
        if drag.detached {
            return;
        }
        drag.detached = true;
        let surface = self.compositor.create_surface(qh);
        let win = self.xdg.create_window(surface, WindowDecorations::RequestServer, qh);
        win.set_title("detached-tab");
        win.set_app_id("toplevel_drag_client");
        drag.toplevel_drag.attach(win.xdg_toplevel(), ATTACH_OFFSET.0, ATTACH_OFFSET.1);
        win.commit();
        self.detached_window = Some(win);
        say("detached");
    }

    fn offer(&self) -> Option<DragOffer> {
        self.device.as_ref()?.data().drag_offer()
    }

    fn update_offer_for_y(&mut self, qh: &QueueHandle<App>, y: f64) {
        let in_tab_bar = y < TAB_BAR_HEIGHT;
        if let Some(offer) = self.offer() {
            if in_tab_bar {
                offer.accept_mime_type(offer.serial, Some(TAB_MIME.into()));
                offer.set_actions(DndAction::Move, DndAction::Move);
            } else {
                offer.accept_mime_type(offer.serial, None);
                offer.set_actions(DndAction::None, DndAction::None);
            }
        }
        if !in_tab_bar {
            self.detach_tab(qh);
        }
    }
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64, _: &wl_surface::WlSurface) {
        say(&format!("enter {},{}", x.round() as i32, y.round() as i32));
        self.update_offer_for_y(qh, y);
    }

    fn leave(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &WlDataDevice) {
        say("leave");
        self.detach_tab(qh);
    }

    fn motion(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &WlDataDevice, _x: f64, y: f64) {
        self.update_offer_for_y(qh, y);
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        say("target drop");
        if let Some(win) = self.detached_window.take() {
            drop(win);
            say("reattached");
        }
        if let Some(offer) = self.offer() {
            offer.finish();
            offer.destroy();
        }
    }
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: String, _: WritePipe) {}

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        if let Some(drag) = self.active_drag.take() {
            drag.toplevel_drag.destroy();
            if drag.dropped {
                say("kept detached");
            } else {
                self.detached_window = None;
                say("cancelled reverted");
            }
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        if let Some(drag) = self.active_drag.as_mut() {
            drag.dropped = true;
        }
        say("dnd_drop_performed");
    }

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        if let Some(drag) = self.active_drag.take() {
            drag.toplevel_drag.destroy();
        }
        say("dnd_finished");
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            if let PointerEventKind::Press { button: 0x110, serial, .. } = event.kind
                && event.position.1 < TAB_BAR_HEIGHT
            {
                self.start_drag(qh, serial);
            }
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.detached_window.as_ref().is_some_and(|w| w.wl_surface() == window.wl_surface()) {
            self.detached_window = None;
        } else {
            self.exit = true;
        }
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let is_detached = self.detached_window.as_ref().is_some_and(|w| w.wl_surface() == window.wl_surface());
        let fallback = if is_detached { DETACHED_SIZE } else { (400, 300) };
        let size = (
            configure.new_size.0.map_or(fallback.0, |w| w.get() as i32),
            configure.new_size.1.map_or(fallback.1, |h| h.get() as i32),
        );
        let color = if is_detached { 0x80_30_20 } else { self.color };
        if !is_detached && self.error_mode.is_none() && self.last_main_size != Some(size) {
            self.last_main_size = Some(size);
            say(&format!("main_resize {}x{}", size.0, size.1));
        }
        let surface = window.wl_surface().clone();
        self.fill(&surface, size, color);
        surface.commit();
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
            self.device = Some(self.data.get_data_device(qh, &seat));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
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

struct NoEvents;

impl<I: Proxy + 'static> Dispatch2<I, App> for NoEvents {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
