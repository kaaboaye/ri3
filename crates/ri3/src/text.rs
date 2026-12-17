//! Titlebar text, drawn with pango and cairo like i3 does, cached between frames.

use std::collections::HashMap;

use pangocairo::cairo;
use pangocairo::pango;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::Transform;

/// i3's fallback font when none is configured (its X core default, `fixed`, is about this size).
const DEFAULT_FONT: &str = "monospace 9";

/// Turns an i3 font spec into a pango description: `pango:DejaVu Sans 10` → `DejaVu Sans 10`. X core
/// font names (`-misc-fixed-…`) are not available on Wayland and fall back to a monospace font.
pub fn font_description(spec: Option<&str>) -> pango::FontDescription {
    let name = match spec {
        Some(s) if s.starts_with("pango:") => s.trim_start_matches("pango:").trim(),
        Some(s) if !s.starts_with('-') && !s.is_empty() => s,
        _ => DEFAULT_FONT,
    };
    pango::FontDescription::from_string(name)
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    text: String,
    font: String,
    color: [u8; 4],
    width: i32,
    height: i32,
    /// Output scale in 120ths.
    scale: u32,
}

/// Rendered text and its size in buffer pixels.
#[derive(Clone)]
pub struct TextBuffer {
    pub buffer: MemoryRenderBuffer,
    pub size: (i32, i32),
}

#[derive(Default)]
pub struct Text {
    cache: HashMap<Key, TextBuffer>,
    used: Vec<Key>,
}

fn layout_for(font: &pango::FontDescription) -> Option<(cairo::Context, pango::Layout)> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_font_description(Some(font));
    Some((cr, layout))
}

impl Text {
    /// Pixel height of one line in `font` (i3's `font.height`).
    pub fn font_height(&self, font: Option<&str>) -> i32 {
        let desc = font_description(font);
        layout_for(&desc).map(|(_, layout)| layout.pixel_size().1).unwrap_or(13)
    }

    /// Titlebar height for `font`, like i3's `render_deco_height`.
    pub fn deco_height(&self, font: Option<&str>) -> i32 {
        ri3_tree::Settings::deco_height_for_font(self.font_height(font))
    }

    /// Logical width of `text` in `font`.
    pub fn width(&self, text: &str, font: Option<&str>) -> i32 {
        let Some((_, layout)) = layout_for(&font_description(font)) else { return 0 };
        layout.set_text(text);
        layout.set_single_paragraph_mode(true);
        layout.pixel_size().0
    }

    /// `text` rendered for a `width`×`height` logical area, vertically centred, ellipsized at the end. The
    /// buffer has the area's size in physical pixels at `scale`, so text stays sharp on scaled outputs.
    pub fn render(
        &mut self,
        text: &str,
        font: Option<&str>,
        color: [f32; 4],
        width: i32,
        height: i32,
        scale: f64,
    ) -> Option<TextBuffer> {
        if width <= 0 || height <= 0 || text.is_empty() {
            return None;
        }
        let key = Key {
            text: text.to_string(),
            font: font.unwrap_or("").to_string(),
            color: color.map(|c| (c * 255.0).round() as u8),
            width,
            height,
            scale: (scale * 120.0).round() as u32,
        };
        self.used.push(key.clone());
        if let Some(buffer) = self.cache.get(&key) {
            return Some(buffer.clone());
        }

        let (buffer_width, buffer_height) = ((width as f64 * scale).round() as i32, (height as f64 * scale).round() as i32);
        if buffer_width <= 0 || buffer_height <= 0 {
            return None;
        }
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, buffer_width, buffer_height).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            // Lay out in logical pixels, rasterize in physical ones.
            cr.scale(scale, scale);
            let layout = pangocairo::functions::create_layout(&cr);
            layout.set_font_description(Some(&font_description(font)));
            layout.set_text(text);
            layout.set_width(width * pango::SCALE);
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_single_paragraph_mode(true);
            let (_, text_height) = layout.pixel_size();
            cr.set_source_rgba(color[0] as f64, color[1] as f64, color[2] as f64, color[3] as f64);
            cr.move_to(0.0, ((height - text_height) / 2) as f64);
            pangocairo::functions::show_layout(&cr, &layout);
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().ok()?;
        // cairo ARGB32 is premultiplied native-endian ARGB, i.e. DRM Argb8888 on little-endian.
        let mut packed = Vec::with_capacity(buffer_width as usize * buffer_height as usize * 4);
        for row in 0..buffer_height as usize {
            packed.extend_from_slice(&data[row * stride..row * stride + buffer_width as usize * 4]);
        }
        let buffer =
            MemoryRenderBuffer::from_slice(&packed, Fourcc::Argb8888, (buffer_width, buffer_height), 1, Transform::Normal, None);
        let text = TextBuffer { buffer, size: (buffer_width, buffer_height) };
        self.cache.insert(key, text.clone());
        Some(text)
    }

    pub fn finish_frame(&mut self) {
        let used = std::mem::take(&mut self.used);
        self.cache.retain(|k, _| used.contains(k));
    }
}
