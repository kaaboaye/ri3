//! Outputs without a screen, drawn by the CPU (pixman) or by a GPU through its render node. For tests,
//! benchmarks and machines without a monitor.

use std::path::{Path, PathBuf};

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, ImportAll, ImportMem, Offscreen, Renderer, Texture};
use smithay::desktop::{Space, Window};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::pixman;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{DeviceFd, Transform};

use super::gpu::Gpus;
use super::{CLEAR_COLOR, RendererJob};
use crate::render::Scene;
use crate::state::Ri3;

pub struct Headless {
    outputs: Vec<Output>,
    painter: Painter,
}

enum Painter {
    Cpu { renderer: PixmanRenderer, screens: Vec<Screen<pixman::Image<'static, 'static>>> },
    Gpu { gpus: Box<Gpus>, device: DrmDeviceFd, screens: Vec<Screen<GlesTexture>> },
}

/// What an output shows.
struct Screen<B> {
    buffer: B,
    damage_tracker: OutputDamageTracker,
    /// The buffer holds a complete previous frame.
    rendered_once: bool,
}

impl<B> Screen<B> {
    fn create<R: Offscreen<B>>(renderer: &mut R, outputs: &[Output]) -> Result<Vec<Screen<B>>, String> {
        let screen = |output: &Output| {
            let size = output.current_mode().map(|mode| (mode.size.w, mode.size.h)).unwrap_or_default();
            let buffer = renderer.create_buffer(Fourcc::Abgr8888, size.into()).map_err(|err| format!("{err:?}"))?;
            Ok(Screen { buffer, damage_tracker: OutputDamageTracker::from_output(output), rendered_once: false })
        };
        outputs.iter().map(screen).collect()
    }

    fn render<R>(&mut self, renderer: &mut R, scene: &mut Scene, output: &Output)
    where
        R: Renderer + ImportAll + ImportMem + Bind<B>,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let elements = scene.output_elements(renderer, output);
        let Ok(mut framebuffer) = renderer.bind(&mut self.buffer) else { return };
        // The buffer keeps the previous frame, so only damaged regions need repainting.
        let age = if self.rendered_once { 1 } else { 0 };
        match self.damage_tracker.render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
            Ok(_) => self.rendered_once = true,
            Err(err) => tracing::warn!(?err, output = output.name(), "render failed"),
        }
    }
}

impl Headless {
    pub fn new(
        dh: &DisplayHandle,
        space: &mut Space<Window>,
        sizes: &[(i32, i32)],
        gpu: bool,
    ) -> Result<Headless, Box<dyn std::error::Error>> {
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
            outputs.push(output);
            x += w;
        }
        let painter = if gpu {
            let path = render_node_path().ok_or("no GPU render node in /dev/dri")?;
            let (mut gpus, device) = open_gpu(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            let screens = Screen::create(&mut gpus.renderer(gpus.primary)?, &outputs)?;
            Painter::Gpu { gpus: Box::new(gpus), device, screens }
        } else {
            let mut renderer = PixmanRenderer::new()?;
            let screens = Screen::create(&mut renderer, &outputs)?;
            Painter::Cpu { renderer, screens }
        };
        Ok(Headless { outputs, painter })
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.outputs.clone()
    }

    pub fn render(&mut self, scene: &mut Scene) {
        match &mut self.painter {
            Painter::Cpu { renderer, screens } => {
                for (screen, output) in screens.iter_mut().zip(&self.outputs) {
                    screen.render(renderer, scene, output);
                }
            }
            Painter::Gpu { gpus, screens, .. } => {
                let Ok(mut renderer) = gpus.renderer(gpus.primary) else { return };
                for (screen, output) in screens.iter_mut().zip(&self.outputs) {
                    screen.render(&mut renderer, scene, output);
                }
            }
        }
    }

    pub fn with_renderer<J: RendererJob>(&mut self, job: J) -> Result<J::Output, String> {
        match &mut self.painter {
            Painter::Cpu { renderer, .. } => Ok(job.run::<_, pixman::Image<'static, 'static>>(renderer)),
            Painter::Gpu { gpus, .. } => gpus.with_renderer(job),
        }
    }

    pub fn gpus(&mut self) -> Option<&mut Gpus> {
        match &mut self.painter {
            Painter::Cpu { .. } => None,
            Painter::Gpu { gpus, .. } => Some(gpus),
        }
    }

    /// The GPU's device, if a GPU draws.
    pub fn gpu_device(&self) -> Option<DrmDeviceFd> {
        match &self.painter {
            Painter::Cpu { .. } => None,
            Painter::Gpu { device, .. } => Some(device.clone()),
        }
    }
}

/// The first GPU's render node, or the one `RI3_DRM_DEVICE` names.
fn render_node_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RI3_DRM_DEVICE") {
        return Some(path.into());
    }
    let is_render_node = |path: &PathBuf| path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"));
    std::fs::read_dir("/dev/dri").ok()?.filter_map(|entry| Some(entry.ok()?.path())).filter(is_render_node).min()
}

fn open_gpu(path: &Path) -> Result<(Gpus, DrmDeviceFd), String> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|err| err.to_string())?;
    let device = DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(file)));
    let node = DrmNode::from_path(path).map_err(|err| err.to_string())?;
    let gbm = GbmDevice::new(device.clone()).map_err(|err| format!("GBM: {err}"))?;
    let mut gpus = Gpus::new(node)?;
    gpus.add(node, gbm)?;
    Ok((gpus, device))
}
