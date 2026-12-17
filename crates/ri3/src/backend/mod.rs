//! Display backends: where outputs come from and how they are drawn.

pub mod headless;
pub mod nested;
pub mod winit;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::{Bind, ExportMem, ImportAll, ImportMem, Offscreen, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{Buffer, Rectangle, Size};

use crate::render::Scene;

/// Background behind all windows.
pub const CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

#[allow(clippy::large_enum_variant, reason = "one backend per process, never moved")]
pub enum Backend {
    Headless(headless::Headless),
    Nested(nested::Nested),
    Winit(winit::WinitBackend),
}

impl Backend {
    pub fn render(&mut self, scene: &mut Scene) {
        match self {
            Backend::Headless(b) => b.render(scene),
            Backend::Nested(b) => b.render(scene),
            Backend::Winit(b) => b.render(scene),
        }
        scene.finish_frame();
    }

    /// Renders `output` offscreen and returns its pixels.
    pub fn screenshot(&mut self, scene: &mut Scene, output: &Output) -> Result<Screenshot, String> {
        match self {
            Backend::Headless(b) => capture(&mut b.renderer, scene, output),
            Backend::Nested(b) => capture(&mut b.renderer, scene, output),
            Backend::Winit(b) => b.screenshot(scene, output),
        }
    }

    pub fn outputs(&self) -> Vec<Output> {
        match self {
            Backend::Headless(b) => b.outputs(),
            Backend::Nested(b) => vec![b.output().clone()],
            Backend::Winit(b) => vec![b.output().clone()],
        }
    }
}

/// An RGBA image, rows top to bottom, tightly packed.
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Screenshot {
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(&self.rgba).expect("PNG data");
        writer.finish().expect("PNG finish");
        out
    }
}

/// Draws `output` into a fresh offscreen buffer of any renderer and reads it back.
pub fn capture<R, T>(renderer: &mut R, scene: &mut Scene, output: &Output) -> Result<Screenshot, String>
where
    R: Renderer + ImportAll + ImportMem + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    let mode = output.current_mode().ok_or("output has no mode")?;
    let size: Size<i32, Buffer> = (mode.size.w, mode.size.h).into();
    let elements = scene.output_elements(renderer, output);
    let mut buffer = renderer.create_buffer(Fourcc::Abgr8888, size).map_err(|e| format!("{e:?}"))?;
    let mut framebuffer = renderer.bind(&mut buffer).map_err(|e| format!("{e:?}"))?;
    let mut damage_tracker = OutputDamageTracker::from_output(output);
    damage_tracker
        .render_output(renderer, &mut framebuffer, 0, &elements, CLEAR_COLOR)
        .map_err(|e| format!("{e:?}"))?;
    let mapping = renderer
        .copy_framebuffer(&framebuffer, Rectangle::from_size(size), Fourcc::Abgr8888)
        .map_err(|e| format!("{e:?}"))?;
    let bytes = renderer.map_texture(&mapping).map_err(|e| format!("{e:?}"))?;

    let (width, height) = (size.w as usize, size.h as usize);
    let stride = bytes.len() / height;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        rgba.extend_from_slice(&bytes[row * stride..row * stride + width * 4]);
    }
    Ok(Screenshot { width: width as u32, height: height as u32, rgba })
}
