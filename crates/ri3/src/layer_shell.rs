//! wlr-layer-shell: bars, launchers, notifications and wallpapers.
//!
//! Layer surfaces live in smithay's per-output `LayerMap`, outside the i3 tree, so they never show up in
//! `GET_TREE`. Their exclusive zones shrink the area each output's workspaces tile into, which is what i3's dock
//! area does for i3bar.
//!
//! Stacking, back to front: background, bottom, tiling windows, floating windows, top, fullscreen windows,
//! overlay. Like i3 hides docks under fullscreen windows, top surfaces are hidden while a fullscreen window
//! covers the output.
//!
//! Keyboard: a mapped top or overlay surface with `exclusive` keyboard interactivity holds the keyboard while it
//! exists (launchers like fuzzel, rofi or wofi). An `on_demand` one gets it when it appears on top/overlay or is
//! clicked, and gives it back once the user focuses a window. Either way the keyboard then returns to the
//! tree's focused window.

use std::cell::Cell;
use std::time::Duration;

use ri3_tree::{ConId, Owner, Rect};
use smithay::backend::renderer::element::AsRenderElements;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::desktop::{LayerSurface, WindowSurfaceType, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point, Scale};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler,
    WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;

use crate::render::OutputElements;
use crate::state::Ri3;

/// For tests: panels get their first size this many milliseconds late, like from a ri3 that is busy while the apps come
/// back after a restart (`tests/e2e/restart-bar.sh`).
const CONFIGURE_DELAY_ENV: &str = "RI3_LAYER_CONFIGURE_DELAY_MS";

pub struct LayerShell {
    pub state: WlrLayerShellState,
    /// The layer surface that took the keyboard on demand, with the tree's focused container at that time:
    /// once the user focuses something else, the keyboard goes back to the tree.
    focus: Option<(WlSurface, Option<ConId>)>,
    /// See [`CONFIGURE_DELAY_ENV`].
    configure_delay: Option<Duration>,
}

impl LayerShell {
    pub fn new(dh: &DisplayHandle) -> LayerShell {
        let may = |c: &smithay::reexports::wayland_server::Client| crate::security::may(c, crate::security::Capability::LayerShell);
        let configure_delay = std::env::var(CONFIGURE_DELAY_ENV).ok().and_then(|ms| ms.parse().ok()).map(Duration::from_millis);
        LayerShell { state: WlrLayerShellState::new_with_filter::<Ri3, _>(dh, may), focus: None, configure_delay }
    }
}

/// Its first size is on its way, see [`CONFIGURE_DELAY_ENV`].
struct ConfigureLater;

/// Whether a layer surface has a buffer, i.e. is visible. Kept in its user data to notice when it appears.
struct Mapped(Cell<bool>);

fn has_buffer(surface: &WlSurface) -> bool {
    with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false)
}

fn is_mapped(layer: &LayerSurface) -> bool {
    layer.user_data().get::<Mapped>().is_some_and(|m| m.0.get())
}

impl WlrLayerShellHandler for Ri3 {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell.state
    }

    fn new_layer_surface(&mut self, surface: WlrLayerSurface, output: Option<WlOutput>, _layer: Layer, namespace: String) {
        // Without an output the surface goes where the user is, like new windows.
        let output = output.as_ref().and_then(Output::from_resource).or_else(|| self.focused_output());
        let Some(output) = output else {
            surface.send_close();
            return;
        };
        tracing::debug!(%namespace, output = output.name(), "new layer surface");
        if let Err(err) = layer_map_for_output(&output).map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!(?err, "could not map layer surface");
        }
        self.surface_gen += 1;
    }

    fn new_popup(&mut self, _parent: WlrLayerSurface, popup: PopupSurface) {
        self.unconstrain_popup(&popup);
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        self.needs_refresh = true;
        self.surface_gen += 1;
        for output in self.space.outputs() {
            let mut map = layer_map_for_output(output);
            let layer = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            if let Some(layer) = layer {
                map.unmap_layer(&layer);
            }
        }
        // Re-tile into the freed space; the keyboard returns to the tree if the surface had it.
        self.apply_layout();
        self.needs_redraw = true;
    }
}

/// Appends the surfaces of `layer` on `output` (with their popups) to `elements`, front to back.
pub fn push_layer_elements<R>(renderer: &mut R, output: &Output, layer: Layer, elements: &mut Vec<OutputElements<R>>)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    let scale = Scale::from(output.current_scale().fractional_scale());
    let map = layer_map_for_output(output);
    for surface in map.layers_on(layer).rev() {
        let Some(geo) = map.layer_geometry(surface) else { continue };
        let location = geo.loc.to_physical_precise_round(scale);
        let surfaces: Vec<WaylandSurfaceRenderElement<R>> = surface.render_elements(renderer, location, scale, 1.0);
        elements.extend(surfaces.into_iter().map(OutputElements::Surface));
    }
}

/// Tells bars, wallpapers and notifications on `output` that their place is gone. They open again when there is another
/// monitor, or this one comes back.
pub fn close_layers(output: &Output) {
    let mut map = layer_map_for_output(output);
    for layer in map.layers().cloned().collect::<Vec<_>>() {
        layer.layer_surface().send_close();
        map.unmap_layer(&layer);
    }
}

impl Ri3 {
    /// The smithay output of the user's focused workspace.
    pub fn focused_output(&self) -> Option<Output> {
        let name = self.tree.focused_output(&Owner::User).and_then(|o| self.tree.get(o).name.clone());
        self.space
            .outputs()
            .find(|o| name.as_deref() == Some(o.name().as_str()))
            .or_else(|| self.space.outputs().next())
            .cloned()
    }

    /// Whether a fullscreen window covers `output` (which hides top layer surfaces).
    fn fullscreen_on(&self, output: &Output) -> bool {
        // As the layout on the screen has it, which hides the top layer (`render`), not the tree that may be ahead of it.
        self.layouts.current().output(crate::outputs::output_name(output)).is_some_and(|o| o.fullscreen)
    }

    /// Each output's area outside the layer surfaces' exclusive zones, for the tree to tile into.
    pub fn usable_areas(&self) -> Vec<(ConId, Rect)> {
        self.space
            .outputs()
            .filter_map(|output| {
                let name = crate::outputs::output_name(output);
                let con = self.tree.output_by_name(name)?;
                let geo = self.space.output_geometry(output)?;
                let mut map = layer_map_for_output(output);
                // Picks up output size changes.
                map.arrange();
                let zone = map.non_exclusive_zone();
                let now = Rect::new(geo.loc.x + zone.loc.x, geo.loc.y + zone.loc.y, zone.size.w, zone.size.h);
                // Right after a restart the bars are not back yet.
                let whole = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
                let before = self.handover.as_ref().and_then(|h| h.area(name, whole));
                Some((con, before.unwrap_or(now)))
            })
            .collect()
    }

    /// Called on every commit: if `surface` is a layer surface, lays out its output, sends the initial
    /// configure, hands the keyboard to launchers as they appear and re-tiles when exclusive zones change.
    pub fn layer_surface_commit(&mut self, surface: &WlSurface) -> bool {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| layer_map_for_output(o).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some())
            .cloned()
        else {
            return false;
        };
        let (layer, zone_changed) = {
            let mut map = layer_map_for_output(&output);
            let before = map.non_exclusive_zone();
            map.arrange();
            let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).cloned() else { return false };
            (layer, map.non_exclusive_zone() != before)
        };
        let initial_configure_sent = with_states(surface, |states| {
            states.data_map.get::<LayerSurfaceData>().is_some_and(|d| d.lock().unwrap().initial_configure_sent)
        });
        if !initial_configure_sent {
            match self.layer_shell.configure_delay {
                None => {
                    self.scales_dirty = true;
                    self.update_surface_scales();
                    layer.layer_surface().send_configure();
                }
                Some(delay) => self.configure_later(&layer, delay),
            }
        }

        layer.user_data().insert_if_missing(|| Mapped(Cell::new(false)));
        let mapped = has_buffer(surface);
        let was_mapped = layer.user_data().get::<Mapped>().unwrap().0.replace(mapped);
        let appeared = mapped && !was_mapped;
        if appeared && layer.can_receive_keyboard_focus() && matches!(layer.layer(), Layer::Top | Layer::Overlay) {
            self.layer_shell.focus = Some((surface.clone(), self.tree.focused(&Owner::User)));
        }
        if zone_changed {
            self.apply_layout();
        } else {
            self.update_keyboard_focus();
        }
        self.damage_output(output);
        true
    }

    /// Sends a layer surface its first size only after `delay`, for tests.
    fn configure_later(&mut self, layer: &LayerSurface, delay: Duration) {
        if layer.user_data().get::<ConfigureLater>().is_some() {
            return;
        }
        layer.user_data().insert_if_missing(|| ConfigureLater);
        let surface = layer.layer_surface().clone();
        let timer = self.loop_handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
            let sent = || {
                with_states(surface.wl_surface(), |states| {
                    states.data_map.get::<LayerSurfaceData>().is_some_and(|d| d.lock().unwrap().initial_configure_sent)
                })
            };
            if surface.alive() && !sent() {
                state.scales_dirty = true;
                state.update_surface_scales();
                surface.send_configure();
            }
            TimeoutAction::Drop
        });
        if let Err(err) = timer {
            tracing::warn!(%err, "cannot send a layer surface its size later");
        }
    }

    /// The layer surface that should have the keyboard instead of the tree's focused window, if any.
    pub fn layer_keyboard_focus(&mut self) -> Option<WlSurface> {
        for layer in [Layer::Overlay, Layer::Top] {
            for output in self.space.outputs() {
                let map = layer_map_for_output(output);
                let exclusive = map.layers_on(layer).rev().find(|l| {
                    is_mapped(l) && l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive
                });
                if let Some(l) = exclusive {
                    return Some(l.wl_surface().clone());
                }
            }
        }
        let (surface, tree_focus) = self.layer_shell.focus.clone()?;
        let wants_keyboard = surface.is_alive()
            && self.space.outputs().any(|o| {
                let map = layer_map_for_output(o);
                map.layer_for_surface(&surface, WindowSurfaceType::TOPLEVEL)
                    .is_some_and(|l| is_mapped(l) && l.can_receive_keyboard_focus())
            });
        if !wants_keyboard || self.tree.focused(&Owner::User) != tree_focus {
            self.layer_shell.focus = None;
            return None;
        }
        Some(surface)
    }

    /// The layer surface (or one of its subsurfaces or popups) under `pos`, with its global location: one in
    /// front of the windows (`above`) or behind them.
    pub fn layer_surface_under(&self, pos: Point<f64, Logical>, above: bool) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.output_under(pos).next()?;
        let output_loc = self.space.output_geometry(output)?.loc;
        let layers: &[Layer] = match (above, self.fullscreen_on(output)) {
            (true, false) => &[Layer::Overlay, Layer::Top],
            (true, true) => &[Layer::Overlay],
            (false, _) => &[Layer::Bottom, Layer::Background],
        };
        let local = pos - output_loc.to_f64();
        let map = layer_map_for_output(output);
        for &layer in layers {
            let Some(l) = map.layer_under(layer, local) else { continue };
            let Some(layer_loc) = map.layer_geometry(l).map(|g| g.loc) else { continue };
            if let Some((surface, loc)) = l.surface_under(local - layer_loc.to_f64(), WindowSurfaceType::ALL) {
                return Some((surface, (loc + layer_loc + output_loc).to_f64()));
            }
        }
        None
    }

    /// A pointer press at `pos`. Returns whether it hit a layer surface, which then gets the keyboard if it takes
    /// it on demand, so the window behind it keeps its focus. A press anywhere else ends on-demand focus.
    pub fn layer_click(&mut self, pos: Point<f64, Logical>) -> bool {
        let hit = self.layer_surface_under(pos, true).or_else(|| {
            if self.space.element_under(pos).is_some() { None } else { self.layer_surface_under(pos, false) }
        });
        let Some((surface, _)) = hit else {
            if self.layer_shell.focus.take().is_some() {
                self.update_keyboard_focus();
            }
            return false;
        };
        // The layer surface itself, also when a subsurface or popup of it was hit.
        let target = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            map.layer_for_surface(&surface, WindowSurfaceType::ALL).map(|l| {
                let on_demand = l.cached_state().keyboard_interactivity == KeyboardInteractivity::OnDemand;
                (l.wl_surface().clone(), on_demand)
            })
        });
        if let Some((root, true)) = target {
            self.layer_shell.focus = Some((root, self.tree.focused(&Owner::User)));
            self.update_keyboard_focus();
        }
        true
    }
}
