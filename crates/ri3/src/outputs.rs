//! Monitor setup: applies the config's `output` lines (with runtime changes from wlr-output-management on top)
//! to the backend's outputs, then mirrors the result into the space, the tree and clients' preferred scales.

use ri3_config::config::{OutputConfig, OutputScale, OutputTransform, Placement, arrange_outputs, logical_size};
use ri3_tree::{Owner, Rect};
use smithay::desktop::layer_map_for_output;
use smithay::output::{Output, PhysicalProperties, Scale};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Transform;
use smithay::wayland::compositor::{SurfaceData, send_surface_state};
use smithay::wayland::fractional_scale::with_fractional_scale;

use crate::backend::Backend;
use crate::state::Ri3;

/// How sway names a monitor in `output "…"` lines and `get_outputs`: `make model serial`.
pub fn identifier(output: &Output) -> String {
    monitor_identifier(&output.physical_properties())
}

pub fn monitor_identifier(p: &PhysicalProperties) -> String {
    format!("{} {} {}", p.make, p.model, p.serial_number)
}

/// The config's clockwise transforms in the protocol's counter-clockwise terms.
pub fn transform(t: OutputTransform) -> Transform {
    match t {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_270,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_90,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped270,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped90,
    }
}

pub fn config_transform(t: Transform) -> OutputTransform {
    match t {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate270,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate90,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped270,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped90,
    }
}

pub fn scale(s: OutputScale) -> Scale {
    if s.0.is_multiple_of(120) { Scale::Integer((s.0 / 120) as i32) } else { Scale::Fractional(s.as_f64()) }
}

/// Cached output name stored in `Output::user_data` so lookups avoid cloning a `String` on every call.
struct CachedOutputName(String);

/// The name of `output` without allocating a new `String` on every call.
pub fn output_name(output: &Output) -> &str {
    output.user_data().insert_if_missing(|| CachedOutputName(output.name()));
    &output.user_data().get::<CachedOutputName>().unwrap().0
}

/// Tells the client of `surface` to draw it for `output`.
pub fn tell_scale(output: &Output, surface: &WlSurface, states: &SurfaceData) {
    let scale = output.current_scale();
    with_fractional_scale(states, |fs| fs.set_preferred_scale(scale.fractional_scale()));
    send_surface_state(surface, states, scale.integer_scale(), output.current_transform());
}

impl Ri3 {
    /// The settings for `output`: the config's `output` lines, then changes made at runtime.
    pub fn output_config_for(&self, output: &Output) -> OutputConfig {
        let mut config = self.config.config.output_config(&output.name(), &identifier(output));
        if let Some(change) = self.output_management.changes.iter().find(|c| c.name == output.name()) {
            config.merge(change);
        }
        config
    }

    /// Applies the output settings to every monitor (on real hardware and headless; the nested and winit
    /// backends have a single output sized by their window). Run at startup, on reload, on hotplug and when a
    /// client changes the setup.
    pub fn configure_outputs(&mut self) {
        if !matches!(self.backend, Backend::Udev(_) | Backend::Headless(_)) {
            return;
        }
        let mut enabled: Vec<(Output, Placement)> = Vec::new();
        for output in self.backend.outputs() {
            let config = self.output_config_for(&output);
            if !self.backend.apply_output_config(&output, &config) {
                crate::layer_shell::close_layers(&output);
                self.space.unmap_output(&output);
                continue;
            }
            let output_scale = config.scale.unwrap_or(OutputScale::ONE);
            let output_transform = config.transform.unwrap_or(OutputTransform::Normal);
            output.change_current_state(None, Some(transform(output_transform)), Some(scale(output_scale)), None);
            let Some(mode) = output.current_mode() else { continue };
            let size = logical_size((mode.size.w, mode.size.h), output_scale, output_transform);
            enabled.push((output, Placement { size, position: config.position }));
        }

        let placements: Vec<Placement> = enabled.iter().map(|(_, p)| *p).collect();
        let mut rects = Vec::new();
        for ((output, placement), (x, y)) in enabled.iter().zip(arrange_outputs(&placements)) {
            output.change_current_state(None, None, None, Some((x, y).into()));
            self.space.map_output(output, (x, y));
            rects.push((output.name(), Rect::new(x, y, placement.size.0, placement.size.1)));
        }
        // Monitors that are gone or disabled leave the tree; their workspaces move to the remaining ones. The
        // tree keeps its last output until another one appears, so this also retries earlier removals.
        self.tree.set_outputs(&rects, &Owner::User);
        self.scales_dirty = true;
        self.output_gen += 1;
        self.surface_gen += 1;
        self.apply_layout();
        self.keep_pointer_on_screen();
        // Setting up one monitor can blank the others for a moment.
        self.needs_redraw = true;
        self.output_management_changed();
        self.output_power_outputs_changed();
        self.screencopy_outputs_changed();
        self.gamma_outputs_changed();
        self.refresh_capture_zones(true);
        self.confirm_lock();
    }

    /// For tests (`tests/fuzz/outputs.py`): plugs a monitor into the headless backend, `{"plug": "NAME", "size": [W, H],
    /// "serial": "…"}`, or unplugs one, `{"unplug": "NAME"}`, the way the udev backend handles a monitor that comes or goes.
    pub fn headless_outputs_ipc(&mut self, payload: &[u8]) -> serde_json::Value {
        use serde_json::json;
        let request: serde_json::Value = match serde_json::from_slice(payload) {
            Ok(request) => request,
            Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
        };
        let Backend::Headless(headless) = &mut self.backend else {
            return json!({ "success": false, "error": "only the headless backend has monitors to plug in" });
        };
        if let Some(name) = request["plug"].as_str() {
            let size = |i: usize| request["size"][i].as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0);
            let serial = request["serial"].as_str().unwrap_or("");
            let output = match headless.plug(name, (size(0), size(1)), serial) {
                Ok(output) => output,
                Err(err) => return json!({ "success": false, "error": err }),
            };
            tracing::info!(output = %name, identifier = %identifier(&output), "monitor connected");
            if self.output_power.was_asleep(name) {
                tracing::info!(output = %name, "stays off like the other monitors");
                self.output_power.plugged_in_asleep(output);
            }
        } else if let Some(name) = request["unplug"].as_str() {
            let Some(output) = headless.unplug(name) else {
                return json!({ "success": false, "error": format!("{name} is not connected") });
            };
            tracing::info!(output = %name, "monitor disconnected");
            if let Some(keeper) = &mut self.keeper {
                keeper.lost_output = true;
            }
            crate::layer_shell::close_layers(&output);
            output.leave_all();
            self.space.unmap_output(&output);
        } else {
            return json!({ "success": false, "error": "neither \"plug\" nor \"unplug\"" });
        }
        self.configure_outputs();
        json!({ "success": true })
    }

    /// Moves the pointer to the middle of the focused output if the one it was on is gone.
    fn keep_pointer_on_screen(&mut self) {
        let Some(location) = self.seat.get_pointer().map(|p| p.current_location()) else { return };
        if self.space.output_under(location).next().is_some() {
            return;
        }
        let output = self.focused_output().or_else(|| self.space.outputs().next().cloned());
        if let Some(geometry) = output.and_then(|o| self.space.output_geometry(&o)) {
            self.warp_pointer(geometry.loc.x + geometry.size.w / 2, geometry.loc.y + geometry.size.h / 2);
        }
    }

    /// Tells every window and layer surface the scale of the output it is on, for `wp-fractional-scale-v1` (and
    /// the integer `wl_surface.preferred_buffer_scale`), so clients draw at the right resolution. New windows also get
    /// `wl_surface.enter`, so `wl_surface < v6` clients (like GTK 3) know their output's scale and refresh rate before
    /// drawing their first frame: from ri3 until they have drawn it, also while a layout that stopped waiting for them
    /// shows them without it (the space puts a window without a buffer on no output), then from the space, which
    /// enters the same output. So a window late with its first picture keeps its output instead of leaving it.
    ///
    /// Called for every layout, it tells only what may have changed (`scales_dirty`, a window on an output of another
    /// scale or transform), not every surface of every window each time.
    pub fn update_surface_scales(&mut self) {
        let scale_key = |output: &Output| {
            ((output.current_scale().fractional_scale() * 120.0).round() as u32, output.current_transform())
        };
        let single_output = {
            let mut outputs = self.space.outputs();
            match (outputs.next(), outputs.next()) {
                (Some(single), None) => Some(scale_key(single)),
                _ => None,
            }
        };
        let all_have_content = self.windows.all_have_content();
        if let Some(key) = single_output
            && !self.scales_dirty
            && self.last_single_output_scale == Some(key)
            && all_have_content
        {
            return;
        }
        /// What a window's surfaces were told last.
        struct LastWindowScale(std::cell::Cell<Option<(u32, Transform)>>);
        let dirty = self.scales_dirty;
        self.tree.for_each_window(|con| {
            let c = self.tree.get(con);
            let Some(id) = c.window.as_ref().and_then(|w| w.id) else { return };
            let Some(window) = self.windows.get(id) else { return };
            let Some(output) = self.output_of_con(con) else { return };
            let key = scale_key(&output);
            let pre_enter = !self.windows.has_content(id)
                && !self.space.outputs().any(|on| self.space.is_element_on_output(window, on));
            window.user_data().insert_if_missing(|| LastWindowScale(std::cell::Cell::new(None)));
            let last = window.user_data().get::<LastWindowScale>().unwrap();
            if !dirty && !pre_enter && last.0.get() == Some(key) {
                return;
            }
            let visible = pre_enter
                && self
                    .tree
                    .workspace_of(con)
                    .map_or_else(|| self.tree.is_window_visible(con), |ws| self.tree.is_visible_workspace(ws));
            window.with_surfaces(|surface, states| {
                tell_scale(&output, surface, states);
                if pre_enter {
                    for other in self.space.outputs() {
                        if !visible || *other != output {
                            other.leave(surface);
                        }
                    }
                    if visible {
                        output.enter(surface);
                    }
                }
            });
            last.0.set(Some(key));
        });
        if dirty || single_output.is_some_and(|key| self.last_single_output_scale != Some(key)) {
            for output in self.space.outputs() {
                for layer in layer_map_for_output(output).layers() {
                    layer.with_surfaces(|surface, states| tell_scale(output, surface, states));
                }
            }
        }
        self.last_single_output_scale = if all_have_content { single_output } else { None };
        if all_have_content {
            self.scales_dirty = false;
        }
    }

    /// The smithay output showing a tree container's workspace.
    pub fn output_of_con(&self, con: ri3_tree::ConId) -> Option<Output> {
        let name = self.tree.get(self.tree.output_of(con)?).name();
        self.space.outputs().find(|o| output_name(o) == name).cloned()
    }
}
