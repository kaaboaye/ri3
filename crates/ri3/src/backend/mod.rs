//! Display backends: where outputs come from and how they are drawn.

pub mod headless;
pub mod winit;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::{Bind, ExportMem, ImportAll, Offscreen, Renderer, Texture};
use smithay::desktop::{Space, Window};
use smithay::output::Output;
use smithay::utils::{Buffer, Rectangle, Size};

/// Background behind all windows.
pub const CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub enum Backend {
    Headless(headless::Headless),
    Winit(winit::WinitBackend),
}

impl Backend {
    pub fn render(&mut self, space: &Space<Window>) {
        match self {
            Backend::Headless(b) => b.render(space),
            Backend::Winit(b) => b.render(space),
        }
    }

    /// Renders `output` offscreen and returns its pixels.
    pub fn screenshot(&mut self, space: &Space<Window>, output: &Output) -> Result<Screenshot, String> {
        match self {
            Backend::Headless(b) => capture(&mut b.renderer, space, output),
            Backend::Winit(b) => b.screenshot(space, output),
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
pub fn capture<R, T>(renderer: &mut R, space: &Space<Window>, output: &Output) -> Result<Screenshot, String>
where
    R: Renderer + ImportAll + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Clone + Texture + 'static,
{
    let mode = output.current_mode().ok_or("output has no mode")?;
    let size: Size<i32, Buffer> = (mode.size.w, mode.size.h).into();
    let mut buffer = renderer.create_buffer(Fourcc::Abgr8888, size).map_err(|e| format!("{e:?}"))?;
    let mut framebuffer = renderer.bind(&mut buffer).map_err(|e| format!("{e:?}"))?;
    let mut damage_tracker = OutputDamageTracker::from_output(output);
    smithay::desktop::space::render_output::<_, WaylandSurfaceRenderElement<R>, _, _>(
        output,
        renderer,
        &mut framebuffer,
        1.0,
        0,
        [space],
        &[],
        &mut damage_tracker,
        CLEAR_COLOR,
    )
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
