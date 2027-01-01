//! The Wayland side: one layer-shell surface per output the bar is on, drawn into shm buffers at the monitor's
//! resolution, and pointer input.

use pangocairo::cairo::ImageSurface;
use ri3_bar::buffer::attach_image;
use ri3_ipc::reply::{BarMode, BarPosition, Rect};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::dispatch2::Dispatch2;
use smithay_client_toolkit::error::GlobalError;
use smithay_client_toolkit::globals::ProvidesBoundGlobal;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use crate::app::App;
use crate::controls::Symbol;
use crate::layout::BarLayout;
use crate::tray::Command;

/// The bar on one output.
pub struct OutputBar {
    /// The i3 output name.
    pub output: String,
    /// The output's rect, for the global coordinates of click events.
    pub rect: Rect,
    pub layer: LayerSurface,
    pub resolution: Resolution,
    /// Size from the last configure; nothing is drawn before the first.
    pub size: Option<(i32, i32)>,
    /// What was drawn last, for clicks.
    pub layout: BarLayout,
    /// The symbols of ri3's controls on it.
    pub symbols: Vec<Symbol>,
}

/// What the surfaces are created with; they are recreated when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceParams {
    position: BarPosition,
    mode: BarMode,
    height: i32,
}

/// At what scale a surface is drawn. Fractional scales need both protocols; without them the compositor
/// scales, and its integer scales are used.
pub struct Resolution {
    pub scale: f64,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    /// The buffer last attached, drawn into again once the compositor gave it back (see [`attach_image`]).
    buffer: Option<Buffer>,
}

impl Resolution {
    /// Puts `image`, drawn at this scale, on a surface of `size` logical pixels. The caller commits.
    pub fn attach(
        &mut self,
        pool: &mut SlotPool,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
        image: &mut ImageSurface,
    ) -> Result<(), Box<dyn std::error::Error>> {
        attach_image(pool, surface, image, &mut self.buffer)?;
        match &self.viewport {
            Some(viewport) => viewport.set_destination(size.0, size.1),
            None => surface.set_buffer_scale(self.scale as i32),
        }
        Ok(())
    }
}

impl Drop for Resolution {
    fn drop(&mut self) {
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        if let Some(fractional) = &self.fractional {
            fractional.destroy();
        }
    }
}

pub struct Wl {
    pub qh: QueueHandle<App>,
    registry: RegistryState,
    outputs: OutputState,
    pub seats: SeatState,
    pub compositor: CompositorState,
    layer_shell: LayerShell,
    /// For menus.
    pub wm_base: Option<WmBase>,
    viewporter: Option<WpViewporter>,
    fractional_scales: Option<WpFractionalScaleManagerV1>,
    pub shm: Shm,
    pool: SlotPool,
    pointer: Option<wl_pointer::WlPointer>,
    /// The seat of `pointer`.
    pub seat: Option<wl_seat::WlSeat>,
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
            wm_base: globals.bind(qh, 1..=6, AnswerPings).ok().map(WmBase),
            viewporter: globals.bind(qh, 1..=1, NoEvents).ok(),
            fractional_scales: globals.bind(qh, 1..=1, NoEvents).ok(),
            shm,
            pool,
            pointer: None,
            seat: None,
            scroll: (0.0, 0.0),
            bars: Vec::new(),
            params: None,
        })
    }

    /// Prepares `surface` to be drawn at its output's scale, which is `scale` until the compositor says otherwise.
    /// Popups have to have their parent already.
    pub fn resolution(&self, surface: &wl_surface::WlSurface, scale: f64) -> Resolution {
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(surface, &self.qh, NoEvents));
        let manager = self.fractional_scales.as_ref().filter(|_| viewport.is_some());
        let fractional = manager.map(|m| m.get_fractional_scale(surface, &self.qh, ScaleOf(surface.clone())));
        Resolution { scale, viewport, fractional, buffer: None }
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
        let wanted: Vec<(String, Rect)> = if self.visible() {
            self.outputs.iter().filter(|o| o.active && self.on_output(o)).map(|o| (o.name.clone(), o.rect)).collect()
        } else {
            Vec::new()
        };
        let recreate = self.wl.params.replace(params) != Some(params);
        let stays = |output: &str| !recreate && wanted.iter().any(|(name, _)| name == output);
        // Popups go before the surface they belong to.
        if self.menu.take_if(|m| !stays(&m.output)).is_some() {
            self.tray.send(Command::CloseMenu);
        }
        if self.controls.panel.as_ref().is_some_and(|p| !stays(&p.output)) {
            self.forget_panel();
        }
        self.wl.bars.retain(|b| stays(&b.output));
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
            let resolution = self.wl.resolution(layer.wl_surface(), 1.0);
            layer.commit();
            let layout = BarLayout::default();
            self.wl.bars.push(OutputBar { output: name, rect, layer, resolution, size: None, layout, symbols: Vec::new() });
        }
        self.update_tray();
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
        let (layout, mut image) = self.render(&output, width, height, self.wl.bars[i].resolution.scale)?;
        let bar = &mut self.wl.bars[i];
        bar.resolution.attach(&mut self.wl.pool, bar.layer.wl_surface(), (width, height), &mut image)?;
        bar.layer.commit();
        bar.layout = layout;
        bar.symbols = self.controls.symbols(&output);
        Ok(())
    }

    /// The compositor draws `surface` at another scale now.
    fn set_scale(&mut self, surface: &wl_surface::WlSurface, scale: f64) {
        let Some(i) = self.bar_for_surface(surface) else {
            if !self.set_panel_scale(surface, scale) {
                self.set_menu_scale(surface, scale);
            }
            return;
        };
        if std::mem::replace(&mut self.wl.bars[i].resolution.scale, scale) == scale {
            return;
        }
        self.update_tray();
        if let Err(err) = self.draw_bar(i) {
            eprintln!("ri3-bar: drawing failed: {err}");
        }
    }

    fn bar_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.wl.bars.iter().position(|b| b.layer.wl_surface() == surface)
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, scale: i32) {
        if self.wl.viewporter.is_none() || self.wl.fractional_scales.is_none() {
            self.set_scale(surface, f64::from(scale.max(1)));
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        self.panel_frame(surface);
    }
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
        if let Some(bar) = self.wl.bars.iter().find(|b| &b.layer == layer)
            && self.menu.take_if(|m| m.output == bar.output).is_some()
        {
            self.tray.send(Command::CloseMenu);
        }
        let of_it = |output: &str| self.wl.bars.iter().any(|b| &b.layer == layer && b.output == output);
        if self.controls.panel.as_ref().is_some_and(|p| of_it(&p.output)) {
            self.forget_panel();
        }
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
            self.wl.seat = Some(seat);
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
            let Some(bar) = self.bar_for_surface(&event.surface) else {
                if !self.panel_pointer(event) {
                    self.menu_pointer(event);
                }
                continue;
            };
            let (x, y) = event.position;
            match event.kind {
                PointerEventKind::Press { button, serial, .. } => {
                    self.tray.serial = serial;
                    if !self.press_closes_menu(bar, x) {
                        self.click(bar, x, y, x11_button(button), false);
                    }
                }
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

/// User data of protocol objects that never send anything.
struct NoEvents;

impl<I: Proxy> Dispatch2<I, App> for NoEvents {
    fn event(&self, _: &mut App, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<App>) {}
}

/// What popups are made with. smithay-client-toolkit's `XdgShell` is for programs that also have windows.
pub struct WmBase(XdgWmBase);

impl<const VERSION: u32> ProvidesBoundGlobal<XdgWmBase, VERSION> for WmBase {
    fn bound_global(&self) -> Result<XdgWmBase, GlobalError> {
        Ok(self.0.clone())
    }
}

struct AnswerPings;

impl Dispatch2<XdgWmBase, App> for AnswerPings {
    fn event(&self, _: &mut App, wm_base: &XdgWmBase, event: xdg_wm_base::Event, _: &Connection, _: &QueueHandle<App>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

/// User data of a `wp_fractional_scale_v1`: its surface.
struct ScaleOf(wl_surface::WlSurface);

impl Dispatch2<WpFractionalScaleV1, App> for ScaleOf {
    fn event(&self, app: &mut App, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &Connection, _: &QueueHandle<App>) {
        // In 120ths.
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            app.set_scale(&self.0, f64::from(scale.max(1)) / 120.0);
        }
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
