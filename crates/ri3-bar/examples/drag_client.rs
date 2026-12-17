//! A window to drag from and drop on, for the `drag` end-to-end scenario.
//!
//!     drag_client TITLE [COLOR]   a window of one color (RRGGBB)
//!
//! A press of the left button in it drags the text `from TITLE` under a red picture of 40x30, which starts 20 to the
//! left of and 10 above the pointer. It prints what happens, one line each: `drag`, `cancelled`, `finished`, the
//! outputs, scale and frames of the picture, and as the receiver `enter`, `leave`, `drop` and the text it got.

use std::io::{Read, Write};

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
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
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

const ICON: (i32, i32) = (40, 30);
const ICON_OFFSET: (i32, i32) = (-20, -10);
const TEXT: &str = "text/plain;charset=utf-8";

fn say(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

struct App {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    data: DataDeviceManagerState,
    device: Option<DataDevice>,
    pointer: Option<wl_pointer::WlPointer>,
    window: Window,
    title: String,
    color: u32,
    /// What is being dragged and its picture, with the frames that had.
    drag: Option<(DragSource, wl_surface::WlSurface, u32)>,
    exit: bool,
}

fn main() {
    let title = std::env::args().nth(1).expect("TITLE");
    let color = std::env::args().nth(2).map_or(0x20_80_20, |c| u32::from_str_radix(&c, 16).expect("RRGGBB"));
    let conn = Connection::connect_to_env().expect("Wayland");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh: QueueHandle<App> = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg shell");
    let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
    window.set_title(&title);
    window.set_app_id("drag_client");
    window.commit();
    let mut app = App {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new(4096, &shm).expect("pool"),
        compositor,
        shm,
        data: DataDeviceManagerState::bind(&globals, &qh).expect("data device manager"),
        device: None,
        pointer: None,
        window,
        title,
        color,
        drag: None,
        exit: false,
    };
    while !app.exit && queue.blocking_dispatch(&mut app).is_ok() {}
}

impl App {
    /// Fills `surface` with one color.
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
        let source = self.data.create_drag_and_drop_source(qh, [TEXT], DndAction::Copy);
        let icon = self.compositor.create_surface(qh);
        source.start_drag(device, self.window.wl_surface(), Some(&icon), serial);
        self.fill(&icon, ICON, 0xff_00_00);
        icon.offset(ICON_OFFSET.0, ICON_OFFSET.1);
        icon.frame(qh, FrameCallbackData(icon.clone()));
        icon.commit();
        self.drag = Some((source, icon, 0));
        say("drag");
    }

    fn end_drag(&mut self, how: &str) {
        if let Some((_, icon, _)) = self.drag.take() {
            icon.destroy();
            say(how);
        }
    }

    fn is_icon(&self, surface: &wl_surface::WlSurface) -> bool {
        self.drag.as_ref().is_some_and(|(_, icon, _)| icon == surface)
    }

    fn output(&self, output: &wl_output::WlOutput) -> String {
        self.outputs.info(output).and_then(|i| i.name).unwrap_or_default()
    }

    fn offer(&self) -> Option<DragOffer> {
        self.device.as_ref()?.data().drag_offer()
    }
}

impl DataDeviceHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64, _: &wl_surface::WlSurface) {
        say(&format!("enter {x},{y}"));
        if let Some(offer) = self.offer() {
            offer.accept_mime_type(offer.serial, offer.with_mime_types(|types| types.iter().find(|t| *t == TEXT).cloned()));
            offer.set_actions(DndAction::Copy, DndAction::Copy);
        }
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        say("leave");
    }
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}
    fn drop_performed(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        say("drop");
        let Some(offer) = self.offer() else { return };
        let Ok(mut pipe) = offer.receive(TEXT.into()) else { return };
        let conn = conn.clone();
        let _ = conn.flush();
        // Not here: the text may come from this very client.
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            say(&format!("got '{text}'"));
            offer.finish();
            offer.destroy();
            let _ = conn.flush();
        });
    }
}

impl DataOfferHandler for App {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

impl DataSourceHandler for App {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: Option<String>) {}
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: String, mut pipe: WritePipe) {
        let _ = pipe.write_all(format!("from {}", self.title).as_bytes());
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        self.end_drag("cancelled");
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {
        self.end_drag("finished");
    }
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            match event.kind {
                PointerEventKind::Press { button: 0x110, serial, .. } => self.start_drag(qh, serial),
                PointerEventKind::Release { .. } => say("release"),
                _ => {}
            }
        }
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let size = (configure.new_size.0.map_or(200, |w| w.get() as i32), configure.new_size.1.map_or(150, |h| h.get() as i32));
        let surface = window.wl_surface().clone();
        self.fill(&surface, size, self.color);
        surface.commit();
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, scale: i32) {
        if self.is_icon(surface) {
            say(&format!("icon scale {scale}"));
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some((_, icon, frames)) = self.drag.as_mut().filter(|(_, icon, _)| icon == surface) {
            *frames += 1;
            if *frames == 10 {
                say("icon drew 10 frames");
            }
            icon.damage_buffer(0, 0, 1, 1);
            icon.frame(qh, FrameCallbackData(icon.clone()));
            icon.commit();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if self.is_icon(surface) {
            say(&format!("icon on {}", self.output(output)));
        }
    }
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, output: &wl_output::WlOutput) {
        if self.is_icon(surface) {
            say(&format!("icon off {}", self.output(output)));
        }
    }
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

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
