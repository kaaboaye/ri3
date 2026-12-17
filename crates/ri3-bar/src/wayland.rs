//! The Wayland side: one layer-shell surface per output the bar is on, drawn into shm buffers, and pointer input.

use ri3_ipc::reply::{BarMode, BarPosition, Rect};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

use crate::app::App;
use crate::layout::BarLayout;

/// The bar on one output.
pub struct OutputBar {
    /// The i3 output name.
    pub output: String,
    /// The output's rect, for the global coordinates of click events.
    pub rect: Rect,
    pub layer: LayerSurface,
    /// Size from the last configure; nothing is drawn before the first.
    pub size: Option<(i32, i32)>,
    /// What was drawn last, for clicks.
    pub layout: BarLayout,
}

/// What the surfaces are created with; they are recreated when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceParams {
    position: BarPosition,
    mode: BarMode,
    height: i32,
}

pub struct Wl {
    pub qh: QueueHandle<App>,
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    pool: SlotPool,
    pointer: Option<wl_pointer::WlPointer>,
    /// Discrete scroll not yet turned into button clicks (touchpads scroll in small steps).
    scroll: (f64, f64),
    pub bars: Vec<OutputBar>,
    params: Option<SurfaceParams>,
}

impl Wl {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Result<Wl, Box<dyn std::error::Error>> {
        let shm = Shm::bind(globals, qh)?;
        let pool = SlotPool::new(1280 * 32 * 4, &shm)?;
        Ok(Wl {
            qh: qh.clone(),
            registry: RegistryState::new(globals),
            outputs: OutputState::new(globals, qh),
            seats: SeatState::new(globals, qh),
            compositor: CompositorState::bind(globals, qh)?,
            layer_shell: LayerShell::bind(globals, qh).map_err(|e| format!("the compositor has no layer shell: {e}"))?,
            shm,
            pool,
            pointer: None,
            scroll: (0.0, 0.0),
            bars: Vec::new(),
            params: None,
        })
    }

    /// The `wl_output` of an i3 output: by name, or by position if the compositor sends no names.
    fn wl_output(&self, name: &str, rect: Rect) -> Option<wl_output::WlOutput> {
        let infos: Vec<_> = self.outputs.outputs().filter_map(|o| Some((self.outputs.info(&o)?, o))).collect();
        infos
            .iter()
            .find(|(info, _)| info.name.as_deref() == Some(name))
            .or_else(|| {
                infos.iter().find(|(info, _)| {
                    info.name.is_none() && info.logical_position.unwrap_or(info.location) == (rect.x, rect.y)
                })
            })
            .map(|(_, output)| output.clone())
    }
}

impl App {
    /// Creates and destroys bar surfaces to match the outputs, the config and the visibility.
    pub fn update_surfaces(&mut self) {
        if self.bar_height <= 0 {
            // Not configured yet.
            return;
        }
        let params = SurfaceParams { position: self.config.position, mode: self.config.mode, height: self.bar_height };
        if self.wl.params != Some(params) {
            self.wl.bars.clear();
            self.wl.params = Some(params);
        }
        let wanted: Vec<(String, Rect)> = if self.visible() {
            self.outputs.iter().filter(|o| o.active && self.on_output(o)).map(|o| (o.name.clone(), o.rect)).collect()
        } else {
            Vec::new()
        };
        self.wl.bars.retain(|b| wanted.iter().any(|(name, _)| *name == b.output));
        for (name, rect) in wanted {
            if let Some(bar) = self.wl.bars.iter_mut().find(|b| b.output == name) {
                bar.rect = rect;
                continue;
            }
            let Some(wl_output) = self.wl.wl_output(&name, rect) else { continue };
            let qh = &self.wl.qh;
            let surface = self.wl.compositor.create_surface(qh);
            // Like i3bar's dock windows: above tiled windows, hidden by fullscreen ones. A `hide` mode bar
            // appears over everything.
            let layer = if params.mode == BarMode::Hide { Layer::Overlay } else { Layer::Top };
            let layer = self.wl.layer_shell.create_layer_surface(qh, surface, layer, Some("i3bar"), Some(&wl_output));
            let edge = if params.position == BarPosition::Top { Anchor::TOP } else { Anchor::BOTTOM };
            layer.set_anchor(edge | Anchor::LEFT | Anchor::RIGHT);
            layer.set_size(0, params.height as u32);
            layer.set_exclusive_zone(if params.mode == BarMode::Dock { params.height } else { 0 });
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.commit();
            self.wl.bars.push(OutputBar { output: name, rect, layer, size: None, layout: BarLayout::default() });
        }
    }

    /// Redraws every configured bar.
    pub fn redraw(&mut self) {
        for i in 0..self.wl.bars.len() {
            if let Err(err) = self.draw_bar(i) {
                eprintln!("ri3-bar: drawing failed: {err}");
            }
        }
    }

    fn draw_bar(&mut self, i: usize) -> Result<(), Box<dyn std::error::Error>> {
        let Some((width, height)) = self.wl.bars[i].size else { return Ok(()) };
        let output = self.wl.bars[i].output.clone();
        let (layout, mut image) = self.render(&output, width, height)?;
        let stride = width * 4;
        let (buffer, canvas) = self.wl.pool.create_buffer(width, height, stride, wl_shm::Format::Argb8888)?;
        let src_stride = image.stride() as usize;
        let data = image.data()?;
        // cairo's ARGB32 is premultiplied native-endian ARGB: wl_shm's Argb8888 on little-endian machines.
        for (row, dst) in canvas.chunks_exact_mut(stride as usize).take(height as usize).enumerate() {
            dst.copy_from_slice(&data[row * src_stride..row * src_stride + stride as usize]);
        }
        let bar = &mut self.wl.bars[i];
        let surface = bar.layer.wl_surface();
        buffer.attach_to(surface)?;
        surface.damage_buffer(0, 0, width, height);
        bar.layer.commit();
        bar.layout = layout;
        Ok(())
    }

    fn bar_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.wl.bars.iter().position(|b| b.layer.wl_surface() == surface)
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
        &mut self.wl.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.update_surfaces();
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.update_surfaces();
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.wl.bars.retain(|b| &b.layer != layer);
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let Some(i) = self.wl.bars.iter().position(|b| &b.layer == layer) else { return };
        let bar = &mut self.wl.bars[i];
        let width = if configure.new_size.0 > 0 { configure.new_size.0 as i32 } else { bar.rect.width.max(1) };
        bar.size = Some((width, self.bar_height));
        if let Err(err) = self.draw_bar(i) {
            eprintln!("ri3-bar: drawing failed: {err}");
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.wl.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.wl.pointer.is_none() {
            self.wl.pointer = self.wl.seats.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.wl.pointer.take()
        {
            pointer.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

/// X11 button numbers, as i3 config and click events use them, for evdev button codes.
fn x11_button(code: u32) -> u32 {
    match code {
        0x110 => 1, // BTN_LEFT
        0x112 => 2, // BTN_MIDDLE
        0x111 => 3, // BTN_RIGHT
        0x113 => 8, // BTN_SIDE
        0x114 => 9, // BTN_EXTRA
        other => other.saturating_sub(0x110) + 1,
    }
}

/// Scroll distance that counts as one wheel click (a wheel notch is 15 px in Wayland's units).
const SCROLL_STEP: f64 = 15.0;

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let Some(bar) = self.bar_for_surface(&event.surface) else { continue };
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Press { button, .. } => self.click(bar, x, y, x11_button(button), false),
                PointerEventKind::Release { button, .. } => self.click(bar, x, y, x11_button(button), true),
                PointerEventKind::Axis { horizontal, vertical, .. } => {
                    // Buttons 4/5 scroll up/down, 6/7 left/right, like X11.
                    for (axis, scroll, buttons) in [(1, vertical, (4, 5)), (0, horizontal, (6, 7))] {
                        let acc = if axis == 1 { &mut self.wl.scroll.1 } else { &mut self.wl.scroll.0 };
                        *acc += if scroll.value120 != 0 {
                            f64::from(scroll.value120) / 120.0 * SCROLL_STEP
                        } else if scroll.discrete != 0 {
                            f64::from(scroll.discrete) * SCROLL_STEP
                        } else {
                            scroll.absolute
                        };
                        let steps = (*acc / SCROLL_STEP).trunc();
                        *acc -= steps * SCROLL_STEP;
                        let steps = steps as i32;
                        let button = if steps < 0 { buttons.0 } else { buttons.1 };
                        for _ in 0..steps.unsigned_abs() {
                            self.click(bar, x, y, button, false);
                            self.click(bar, x, y, button, true);
                        }
                    }
                }
                PointerEventKind::Enter { .. } | PointerEventKind::Leave { .. } | PointerEventKind::Motion { .. } => {}
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.wl.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.wl.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
smithay_client_toolkit::delegate_dispatch2!(App);
