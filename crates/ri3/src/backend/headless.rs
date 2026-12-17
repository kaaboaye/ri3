//! Outputs without a screen, drawn with the CPU (pixman). Used for tests and for agent workspaces.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, Offscreen};
use smithay::desktop::{Space, Window};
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
            outputs.push(HeadlessOutput { output, buffer, damage_tracker });
            x += w;
        }
        Ok(Headless { renderer, outputs })
    }

    pub fn render(&mut self, space: &Space<Window>) {
        for o in &mut self.outputs {
            let Ok(mut framebuffer) = self.renderer.bind(&mut o.buffer) else { continue };
            let result = smithay::desktop::space::render_output::<_, WaylandSurfaceRenderElement<PixmanRenderer>, _, _>(
                &o.output,
                &mut self.renderer,
                &mut framebuffer,
                1.0,
                0,
                [space],
                &[],
                &mut o.damage_tracker,
                CLEAR_COLOR,
            );
            if let Err(err) = result {
                tracing::warn!(?err, output = o.output.name(), "render failed");
            }
        }
    }
}
