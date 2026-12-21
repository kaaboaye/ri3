//! Surfaces in front of everything that belong to no window: the picture under the pointer while an app drags
//! something, and popups of the input method. What windows and layer surfaces get from smithay's `Space` and
//! `LayerMap` is done for them here: they hear of the outputs they are on and of the scale to draw at, and get frame
//! callbacks.

use std::time::Duration;

use smithay::desktop::utils::{
    OutputPresentationFeedback, bbox_from_surface_tree, send_frames_surface_tree, take_presentation_feedback_surface_tree,
    with_surfaces_surface_tree,
};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Rectangle};
use smithay::wayland::compositor::SurfaceData;

use crate::drag::Drag;
use crate::input_method::InputMethod;
use crate::outputs::tell_scale;
use crate::state::Ri3;

/// A surface and where it starts, in global coordinates.
pub type Above<'a> = (&'a WlSurface, Point<f64, Logical>);

/// All of them, front to back, while the pointer is at `pointer`.
pub fn surfaces<'a>(drag: &'a Drag, input_method: &'a InputMethod, pointer: Point<f64, Logical>) -> Vec<Above<'a>> {
    drag.icon_at(pointer).into_iter().chain(input_method.popups().map(|(surface, at)| (surface, at.to_f64()))).collect()
}

impl Ri3 {
    /// The surfaces with the area they cover and the output that shows most of it: that one sets their scale and pace.
    fn surfaces_above(&self) -> Vec<(&WlSurface, Rectangle<i32, Logical>, &Output)> {
        let pointer = self.seat.get_pointer().unwrap().current_location();
        let placed = |(surface, at): Above<'_>| {
            let area = bbox_from_surface_tree(surface, at.to_i32_round());
            let shown = |output: &&Output| {
                let visible = self.space.output_geometry(output).and_then(|g| g.intersection(area));
                visible.map_or(0, |v| v.size.w * v.size.h)
            };
            (area, self.space.outputs().max_by_key(shown).filter(|o| shown(o) > 0))
        };
        surfaces(&self.drag, &self.input_method, pointer)
            .into_iter()
            .filter_map(|above| {
                let (area, output) = placed(above);
                // One without contents yet needs to know as well.
                let output = output.or_else(|| self.space.output_under(pointer).next()).or_else(|| self.space.outputs().next());
                Some((above.0, area, output?))
            })
            .collect()
    }

    /// Runs after every dispatch.
    pub fn update_surfaces_above(&self) {
        if !self.drag.has_icon() && self.input_method.popups().next().is_none() {
            return;
        }
        for (surface, area, main) in self.surfaces_above() {
            for output in self.space.outputs() {
                let is_on = self.space.output_geometry(output).is_some_and(|g| g.overlaps(area));
                with_surfaces_surface_tree(surface, |surface, states| {
                    if output == main {
                        tell_scale(output, surface, states);
                    }
                    if is_on {
                        output.enter(surface);
                    } else {
                        output.leave(surface);
                    }
                });
            }
        }
    }

    /// Lets their apps draw the next frame.
    pub fn send_frames_above(&self, output: &Output, time: Duration) {
        for (surface, _, _) in self.surfaces_above().into_iter().filter(|(_, _, main)| *main == output) {
            send_frames_surface_tree(surface, output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }

    pub fn take_feedback_above(
        &self,
        feedback: &mut OutputPresentationFeedback,
        output: &Output,
        flags: impl Fn(&WlSurface, &SurfaceData) -> Kind,
    ) {
        for (surface, _, _) in self.surfaces_above().into_iter().filter(|(_, _, main)| *main == output) {
            take_presentation_feedback_surface_tree(surface, feedback, |_, _| Some(output.clone()), |s, states| flags(s, states));
        }
    }
}
