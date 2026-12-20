//! ri3-nagbar: i3-nagbar for ri3, a bar with a message and buttons across the top of the screen.
//!
//! Programs started by ri3 find it as `i3-nagbar` (see `ri3/src/stand_ins.rs`), so the exit binding of i3's
//! default config works as it is. ri3 itself shows config errors with it.
//!
//! Colors, sizes and behaviour are ported from i3-nagbar (`i3-nagbar/main.c` in i3 4.25, © 2009 Michael Stapelberg
//! and contributors, BSD-3-Clause). Where i3's is a dock window, this is a layer-shell surface that reserves its
//! space; it is drawn above fullscreen windows, because it waits for an answer.

mod action;
mod args;
mod layout;

use ri3_bar::buffer::attach_image;
use ri3_bar::paint::{self, Font, Rgba};
use ri3_ipc::MessageType;
use ri3_ipc::client::{Client, socket_path_from_env};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};

use crate::args::{Args, Parsed, Type};
use crate::layout::{BAR_BORDER, Layout, Rect};

const CLOSE_LABEL: &str = "X";

struct Colors {
    background: Rgba,
    button: Rgba,
    button_border: Rgba,
    bottom: Rgba,
    text: Rgba,
}

impl Colors {
    fn new(bar_type: Type) -> Colors {
        let [background, button, button_border, bottom, text] = match bar_type {
            Type::Error => ["#900000", "#680a0a", "#d92424", "#470909", "#ffffff"],
            Type::Warning => ["#ffa800", "#ffc100", "#ab7100", "#ab7100", "#000000"],
        }
        .map(Rgba::parse);
        Colors { background, button, button_border, bottom, text }
    }
}

struct App {
    args: Args,
    colors: Colors,
    font: Font,
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    shm: Shm,
    pool: SlotPool,
    layer: Option<LayerSurface>,
    cursor_shapes: Option<CursorShapeManager>,
    pointer: Option<(wl_pointer::WlPointer, Option<WpCursorShapeDeviceV1>)>,
    /// The size from the compositor; nothing is drawn before it.
    size: Option<(i32, i32)>,
    /// Buffer pixels per logical pixel.
    scale: i32,
    /// Where things were drawn last, for clicks.
    layout: Option<Layout>,
    exit: bool,
}

fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("ri3-nagbar: {message}");
    std::process::exit(1);
}

/// The name of the primary output, if the compositor tells.
fn primary_output() -> Option<String> {
    let reply = Client::connect(&socket_path_from_env()?).ok()?.request(MessageType::GetOutputs as u32, b"").ok()?;
    let outputs: Vec<ri3_ipc::reply::Output> = serde_json::from_slice(&reply).ok()?;
    outputs.into_iter().find(|o| o.primary).map(|o| o.name)
}

fn main() {
    action::run_script();
    let args = match args::parse(std::env::args().skip(1)) {
        Parsed::Run(args) => args,
        Parsed::Version => return println!("ri3-nagbar {} (i3-nagbar 4.25 compatible)", env!("CARGO_PKG_VERSION")),
        Parsed::Help => {
            return println!(
                "ri3-nagbar [-m <message>] [-b <button> <action>] [-B <button> <action>] [-t warning|error] [-f <font>] \
                 [-e top|bottom] [-p] [-v]"
            );
        }
        Parsed::Invalid(problem) => fail(problem),
    };

    let conn = Connection::connect_to_env().unwrap_or_else(|e| fail(format!("cannot connect to Wayland: {e}")));
    let (globals, mut queue) = registry_queue_init::<App>(&conn).unwrap_or_else(|e| fail(e));
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).unwrap_or_else(|e| fail(e));
    let layer_shell =
        LayerShell::bind(&globals, &qh).unwrap_or_else(|e| fail(format!("the compositor has no layer shell: {e}")));
    let shm = Shm::bind(&globals, &qh).unwrap_or_else(|e| fail(e));
    let mut app = App {
        colors: Colors::new(args.bar_type),
        font: Font::new(Some(&args.font)),
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        pool: SlotPool::new(1920 * 40 * 4, &shm).unwrap_or_else(|e| fail(e)),
        shm,
        layer: None,
        cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
        pointer: None,
        size: None,
        scale: 1,
        layout: None,
        exit: false,
        args,
    };
    // Without an output the compositor takes the focused one, like i3-nagbar does by itself.
    let mut output = None;
    if app.args.primary {
        for _ in 0..2 {
            queue.roundtrip(&mut app).unwrap_or_else(|e| fail(e));
        }
        let name = primary_output();
        output = app.outputs.outputs().find(|o| app.outputs.info(o).is_some_and(|info| info.name.is_some() && info.name == name));
    }

    let height = layout::bar_height(app.font.height);
    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("i3-nagbar"), output.as_ref());
    layer.set_anchor(Anchor::LEFT | Anchor::RIGHT | if app.args.bottom { Anchor::BOTTOM } else { Anchor::TOP });
    layer.set_size(0, height as u32);
    layer.set_exclusive_zone(height);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();
    app.layer = Some(layer);

    while !app.exit {
        if let Err(err) = queue.blocking_dispatch(&mut app) {
            // ri3 is gone.
            fail(err);
        }
    }
}

impl App {
    fn redraw(&mut self) {
        if let Err(err) = self.draw() {
            eprintln!("ri3-nagbar: drawing failed: {err}");
        }
    }

    fn draw(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let (Some((width, height)), Some(layer)) = (self.size, &self.layer) else { return Ok(()) };
        let font = &self.font;
        font.set_scale(f64::from(self.scale));
        let colors = &self.colors;
        let widths: Vec<i32> = self.args.buttons.iter().map(|b| font.text_width(&b.label, false)).collect();
        let layout = layout::layout(width, font.height, font.text_width(CLOSE_LABEL, false), &widths);

        let (mut image, cr) = paint::canvas(width, height, f64::from(self.scale))?;
        let fill = |color: Rgba, r: Rect| paint::rect(&cr, color, r.x, r.y, r.width, r.height);
        fill(colors.background, Rect { x: 0, y: 0, width, height });
        font.draw(&cr, &self.args.message, false, colors.text, layout.message, layout.message_width);
        let labels = self.args.buttons.iter().map(|b| b.label.as_str());
        let buttons = layout.buttons.iter().zip(labels).chain([(&layout.close, CLOSE_LABEL)]);
        for (button, label) in buttons {
            fill(colors.button_border, *button);
            fill(colors.button, button.background());
            font.draw(&cr, label, false, colors.text, button.label(), button.width);
        }
        // The line faces the windows.
        let line = if self.args.bottom { 0 } else { height - BAR_BORDER };
        fill(colors.bottom, Rect { x: 0, y: line, width, height: BAR_BORDER });
        drop(cr);
        image.flush();

        let surface = layer.wl_surface();
        surface.set_buffer_scale(self.scale);
        attach_image(&mut self.pool, surface, &mut image, &mut None)?;
        layer.commit();
        self.layout = Some(layout);
        Ok(())
    }

    /// The bar stays after a button, like i3-nagbar: the command may fail, and the next one may be needed too.
    fn click(&mut self, x: f64, y: f64) {
        let Some(layout) = &self.layout else { return };
        if layout.close.contains(x, y) {
            self.exit = true;
        } else if let Some(i) = layout.buttons.iter().position(|b| b.contains(x, y))
            && let Err(err) = action::start(&self.args.buttons[i])
        {
            eprintln!("ri3-nagbar: cannot run {:?}: {err}", self.args.buttons[i].action);
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, scale: i32) {
        self.scale = scale.max(1);
        self.redraw();
    }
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

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        self.size = Some((configure.new_size.0.max(1) as i32, layout::bar_height(self.font.height)));
        self.redraw();
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && self.pointer.is_none()
            && let Ok(pointer) = self.seats.get_pointer(qh, &seat)
        {
            let shape = self.cursor_shapes.as_ref().map(|m| m.get_shape_device(&pointer, qh));
            self.pointer = Some((pointer, shape));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some((pointer, shape)) = self.pointer.take()
        {
            if let Some(shape) = shape {
                shape.destroy();
            }
            pointer.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    if let Some((_, Some(shape))) = &self.pointer {
                        shape.set_shape(serial, Shape::Default);
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => self.click(event.position.0, event.position.1),
                _ => {}
            }
        }
    }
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
