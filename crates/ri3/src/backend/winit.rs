//! ri3 as a window inside another session (Wayland or X11), for development.

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::ImportDma;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::desktop::{Space, Window};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Rectangle, Transform};
use smithay::wayland::dmabuf::{DmabufFeedbackBuilder, DmabufState};

use super::{CLEAR_COLOR, Screenshot};
use crate::closing::ClosingWindow;
use crate::render::Scene;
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
    dmabuf_state: &mut DmabufState,
) -> Result<WinitBackend, Box<dyn std::error::Error>> {
    let (mut backend, winit) = winit::init::<GlesRenderer>()?;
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

    // linux-dmabuf, so GPU clients can hand over their buffers without copies.
    let formats = backend.renderer().dmabuf_formats();
    let render_node = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .ok()
        .and_then(|device| device.try_get_render_node().ok().flatten());
    match render_node.and_then(|node| DmabufFeedbackBuilder::new(node.dev_id(), formats.clone()).build().ok()) {
        Some(feedback) => dmabuf_state.create_global_with_default_feedback::<Ri3>(dh, &feedback),
        None => dmabuf_state.create_global::<Ri3>(dh, formats),
    };

    loop_handle.insert_source(winit, |event, _, state| match event {
        WinitEvent::Resized { size, .. } => {
            if let crate::backend::Backend::Winit(b) = &mut state.backend {
                b.output.change_current_state(Some(Mode { size, refresh: 60_000 }), None, None, None);
            }
            state.apply_layout();
        }
        WinitEvent::Input(event) => state.process_input_event(event),
        // Redraws are requested only when something changed (see `Ri3::after_dispatch`).
        WinitEvent::Redraw => state.render(),
        WinitEvent::CloseRequested => state.loop_signal.stop(),
        _ => {}
    })?;

    Ok(WinitBackend { backend, output, damage_tracker })
}

impl WinitBackend {
    pub fn output(&self) -> &Output {
        &self.output
    }

    pub fn contents_of(&mut self, window: &Window) -> Option<ClosingWindow> {
        ClosingWindow::take(self.backend.renderer(), window)
    }

    pub fn request_redraw(&self) {
        self.backend.window().request_redraw();
    }

    pub fn render(&mut self, scene: &mut Scene) {
        let size = self.backend.window_size();
        let age = self.backend.buffer_age().unwrap_or(0);
        {
            let Ok((renderer, mut framebuffer)) = self.backend.bind() else { return };
            let elements = scene.output_elements(renderer, &self.output);
            if let Err(err) = self.damage_tracker.render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
                tracing::warn!(?err, "render failed");
            }
        }
        let _ = self.backend.submit(Some(&[Rectangle::from_size(size)]));
    }

    pub fn screenshot(&mut self, scene: &mut Scene, output: &Output) -> Result<Screenshot, String> {
        super::capture::<_, smithay::backend::renderer::gles::GlesTexture>(self.backend.renderer(), scene, output)
    }

    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.backend.renderer()
    }

    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        self.backend.renderer().import_dmabuf(dmabuf, None).is_ok()
    }
}
