//! Rendering with GPUs (GLES on GBM), for real hardware and for headless outputs on a render node.
//!
//! Everything is drawn through [`GpuRenderer`], also when there is one GPU: smithay keeps the texture of a
//! client's buffer once per GL context, in the type of the renderer that asked first. Drawing the same surface
//! with the plain `GlesRenderer` in between would find a texture of another type and leave the window out.

use std::collections::HashMap;

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::{DrmDeviceFd, DrmNode, DrmSurface};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::multigpu::{GpuManager, MultiRenderer, MultiTexture};
use smithay::backend::renderer::{Bind, ImportDma, ImportMemWl, Renderer};
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};
use smithay::wayland::drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd};

use super::RendererJob;
use crate::closing::ClosingWindow;
use crate::screencast::GpuMemory;
use crate::state::Ri3;

type Api = GbmGlesBackend<GlesRenderer, DrmDeviceFd>;
pub type GpuRenderer<'a> = MultiRenderer<'a, 'a, Api, Api>;

pub struct Gpus {
    manager: GpuManager<Api>,
    gbm: HashMap<DrmNode, GbmDevice<DrmDeviceFd>>,
    /// Render node of the GPU that draws everything; other GPUs' monitors get copies.
    pub primary: DrmNode,
}

/// Which buffers clients should allocate for a monitor (sent through linux-dmabuf).
pub struct BufferHints {
    /// Anything the GPU can draw from.
    pub render: DmabufFeedback,
    /// Preferably what the monitor can scan out directly, so a fullscreen window needs no copy at all.
    pub scanout: DmabufFeedback,
}

impl Gpus {
    /// `primary` still has to be added.
    pub fn new(primary: DrmNode) -> Result<Gpus, String> {
        let manager = GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High))
            .map_err(|err| format!("could not set up GPU rendering: {err}"))?;
        Ok(Gpus { manager, gbm: HashMap::new(), primary })
    }

    pub fn add(&mut self, render_node: DrmNode, gbm: GbmDevice<DrmDeviceFd>) -> Result<(), String> {
        self.manager.as_mut().add_node(render_node, gbm.clone()).map_err(|err| format!("GLES: {err}"))?;
        self.gbm.insert(render_node, gbm);
        Ok(())
    }

    pub fn remove(&mut self, render_node: DrmNode) {
        self.manager.as_mut().remove_node(&render_node);
        self.gbm.remove(&render_node);
    }

    /// The renderer of one GPU.
    pub fn renderer(&mut self, node: DrmNode) -> Result<GpuRenderer<'_>, String> {
        self.manager.single_renderer(&node).map_err(|err| format!("GPU {node} cannot render: {err}"))
    }

    /// Draws with the primary GPU for a monitor of the GPU `target`, whose framebuffers have `format`.
    pub fn renderer_for(&mut self, target: DrmNode, format: Fourcc) -> Result<GpuRenderer<'_>, String> {
        if target == self.primary {
            return self.renderer(target);
        }
        self.manager
            .renderer(&self.primary, &target, format)
            .map_err(|err| format!("GPU {} cannot render for {target}: {err}", self.primary))
    }

    pub fn with_renderer<J: RendererJob>(&mut self, job: J) -> Result<J::Output, String> {
        Ok(job.run::<_, GlesTexture>(&mut self.renderer(self.primary)?))
    }

    /// Captures a closing window's textures detached from each surface's shared `MultiTexture`, so smithay's
    /// surface destruction hook (`clear_surface_textures`) cannot empty them before the next layout finishes.
    /// Falls back to cloning `MultiTexture` for formats where `from_native_texture` returns `None` (e.g. SHM
    /// RGB565 or EGL External textures).
    pub fn contents_of(&mut self, window: &Window) -> Option<ClosingWindow> {
        let renderer = self.renderer(self.primary).ok()?;
        let native_id = renderer.as_ref().context_id();
        ClosingWindow::take_with(&renderer, window, |texture| {
            let detached = texture
                .get::<Api>(&native_id)
                .and_then(|native| MultiTexture::from_native_texture::<Api>(&native_id, native));
            Some(detached.unwrap_or_else(|| texture.clone()))
        })
    }

    /// Imports a client's dmabuf to check it can be used.
    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        let imported = self.renderer(self.primary).is_ok_and(|mut r| r.import_dmabuf(dmabuf, None).is_ok());
        if imported && dmabuf.node().is_none() {
            dmabuf.set_node(self.primary);
        }
        imported
    }

    /// Buffers ri3 can draw screen casts into.
    pub fn cast_memory(&mut self) -> Option<GpuMemory> {
        let gbm = self.gbm.get(&self.primary)?.clone();
        let formats = Bind::<Dmabuf>::supported_formats(&self.renderer(self.primary).ok()?)?;
        Some(GpuMemory::new(gbm, formats))
    }

    /// Lets the GPUs prepare a client buffer before it is drawn (needed when another GPU drives the monitor).
    pub fn early_import(&mut self, surface: &WlSurface) {
        if let Err(err) = self.manager.early_import(self.primary, surface) {
            tracing::debug!(?err, "early buffer import failed");
        }
    }

    fn formats(&mut self, node: DrmNode) -> Result<FormatSet, String> {
        Ok(self.renderer(node)?.dmabuf_formats())
    }

    /// The buffer hints for a monitor driven by `surface`, a display controller of the GPU `display`, with
    /// framebuffers made by `render_node`. `overlays`: windows can also be shown on overlay planes.
    pub fn buffer_hints(
        &mut self,
        render_node: DrmNode,
        display: DrmNode,
        surface: &DrmSurface,
        overlays: bool,
    ) -> Result<BufferHints, String> {
        let primary_formats = self.formats(self.primary)?;
        let render_formats = self.formats(render_node)?;
        // Only what ri3 can also draw from: a window is not always alone on the monitor.
        let drawable: FormatSet = primary_formats.iter().chain(render_formats.iter()).copied().collect();
        let overlays = if overlays { surface.planes().overlay.clone() } else { Vec::new() };
        let scanout_formats: FormatSet = surface
            .plane_info()
            .formats
            .iter()
            .copied()
            .chain(overlays.into_iter().flat_map(|plane| plane.formats))
            .filter(|format| drawable.contains(format))
            .collect();
        let scanout_device = surface.device_fd().dev_id().map_err(|err| err.to_string())?;

        let builder = DmabufFeedbackBuilder::new(self.primary.dev_id(), primary_formats);
        let render =
            builder.clone().add_preference_tranche(render_node.dev_id(), TrancheFlags::Sampling, render_formats.clone(), 3..=6);
        let scanout = builder
            .add_preference_tranche(scanout_device, TrancheFlags::Scanout, scanout_formats, 4..=6)
            .add_preference_tranche(display.dev_id(), TrancheFlags::Sampling, render_formats, 4..=6);
        Ok(BufferHints {
            render: render.build().map_err(|err| err.to_string())?,
            scanout: scanout.build().map_err(|err| err.to_string())?,
        })
    }
}

impl Ri3 {
    /// Lets clients draw with the GPU: linux-dmabuf for their buffers, explicit sync through `device` where the
    /// driver can.
    pub fn offer_gpu_buffers(&mut self, device: Option<DrmDeviceFd>) -> Result<(), String> {
        let Some(gpus) = self.backend.gpus() else { return Ok(()) };
        let primary = gpus.primary;
        let renderer = gpus.renderer(primary)?;
        self.shm_state.update_formats(renderer.shm_formats());
        let feedback = DmabufFeedbackBuilder::new(primary.dev_id(), renderer.dmabuf_formats())
            .build()
            .map_err(|err| format!("could not set up linux-dmabuf: {err}"))?;
        drop(renderer);
        self.dmabuf_state.create_global_with_default_feedback::<Ri3>(&self.display_handle, &feedback);
        match device.filter(supports_syncobj_eventfd) {
            Some(device) => self.fences.syncobj = Some(DrmSyncobjState::new::<Ri3>(&self.display_handle, device)),
            None => tracing::info!("the GPU driver has no explicit sync"),
        }
        Ok(())
    }
}
