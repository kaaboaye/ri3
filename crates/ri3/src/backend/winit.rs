//! ri3 as a window inside another session (Wayland or X11), for development.

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::desktop::{Space, Window};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Rectangle, Transform};

use super::{CLEAR_COLOR, Screenshot};
use crate::state::Ri3;

pub struct WinitBackend {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage_tracker: OutputDamageTracker,
}

pub fn init(
    dh: &DisplayHandle,
    loop_handle: &LoopHandle<'static, Ri3>,
    space: &mut Space<Window>,
) -> Result<WinitBackend, Box<dyn std::error::Error>> {
    let (backend, winit) = winit::init::<GlesRenderer>()?;
    let mode = Mode { size: backend.window_size(), refresh: 60_000 };
    let output = Output::new(
        "WINIT-1".to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "ri3".into(), model: "winit".into(), serial_number: String::new() },
    );
    output.create_global::<Ri3>(dh);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);
    space.map_output(&output, (0, 0));
    let damage_tracker = OutputDamageTracker::from_output(&output);

    loop_handle.insert_source(winit, |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            if let crate::backend::Backend::Winit(b) = &mut state.backend {
                b.output.change_current_state(Some(Mode { size, refresh: 60_000 }), None, None, None);
            }
            state.relayout();
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        WinitEvent::Redraw => {
            state.render();
            if let crate::backend::Backend::Winit(b) = &mut state.backend {
                b.backend.window().request_redraw();
            }
        }
        WinitEvent::CloseRequested => state.loop_signal.stop(),
        _ => {}
    })?;

    Ok(WinitBackend { backend, output, damage_tracker })
}

impl WinitBackend {
    pub fn render(&mut self, space: &Space<Window>) {
        let size = self.backend.window_size();
        {
            let Ok((renderer, mut framebuffer)) = self.backend.bind() else { return };
            let result = smithay::desktop::space::render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
                &self.output,
                renderer,
                &mut framebuffer,
                1.0,
                0,
                [space],
                &[],
                &mut self.damage_tracker,
                CLEAR_COLOR,
            );
            if let Err(err) = result {
                tracing::warn!(?err, "render failed");
            }
        }
        let _ = self.backend.submit(Some(&[Rectangle::from_size(size)]));
    }

    pub fn screenshot(&mut self, space: &Space<Window>, output: &Output) -> Result<Screenshot, String> {
        super::capture::<_, smithay::backend::renderer::gles::GlesTexture>(self.backend.renderer(), space, output)
    }
}
