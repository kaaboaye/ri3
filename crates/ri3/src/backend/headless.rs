//! Outputs without a screen, drawn with the CPU (pixman). Used for tests and for agent workspaces.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::desktop::{Space, Window};

use crate::render::Scene;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::pixman;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::Transform;

use super::CLEAR_COLOR;
use crate::state::Ri3;

pub struct Headless {
    pub renderer: PixmanRenderer,
    outputs: Vec<HeadlessOutput>,
}

struct HeadlessOutput {
    output: Output,
    buffer: pixman::Image<'static, 'static>,
    damage_tracker: OutputDamageTracker,
    /// The buffer holds a complete previous frame.
    rendered_once: bool,
}

impl Headless {
    pub fn new(
        dh: &DisplayHandle,
        space: &mut Space<Window>,
        sizes: &[(i32, i32)],
    ) -> Result<Headless, Box<dyn std::error::Error>> {
        let mut renderer = PixmanRenderer::new()?;
        let mut outputs = Vec::new();
        let mut x = 0;
        for (i, &(w, h)) in sizes.iter().enumerate() {
            let output = Output::new(
                format!("HEADLESS-{}", i + 1),
                PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "ri3".into(), model: "headless".into(), serial_number: String::new() },
            );
            let mode = Mode { size: (w, h).into(), refresh: 60_000 };
            output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((x, 0).into()));
            output.set_preferred(mode);
            output.create_global::<Ri3>(dh);
            space.map_output(&output, (x, 0));
            let buffer = renderer.create_buffer(Fourcc::Abgr8888, (w, h).into())?;
            let damage_tracker = OutputDamageTracker::from_output(&output);
            outputs.push(HeadlessOutput { output, buffer, damage_tracker, rendered_once: false });
            x += w;
        }
        Ok(Headless { renderer, outputs })
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.outputs.iter().map(|o| o.output.clone()).collect()
    }

    pub fn render(&mut self, scene: &mut Scene) {
        for o in &mut self.outputs {
            let elements = scene.output_elements(&mut self.renderer, &o.output);
            let Ok(mut framebuffer) = self.renderer.bind(&mut o.buffer) else { continue };
            // The buffer keeps the previous frame, so only damaged regions need repainting.
            let age = if o.rendered_once { 1 } else { 0 };
            if let Err(err) = o.damage_tracker.render_output(&mut self.renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
                tracing::warn!(?err, output = o.output.name(), "render failed");
            } else {
                o.rendered_once = true;
            }
        }
    }
}
