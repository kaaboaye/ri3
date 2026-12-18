//! Titlebar text, drawn with pango and cairo like i3 does, cached between frames.

use std::cell::RefCell;

use pangocairo::cairo;
use pangocairo::pango;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::utils::Transform;

/// i3's fallback font when none is configured (its X core default, `fixed`, is about this size).
const DEFAULT_FONT: &str = "monospace 9";
/// Rendered title buffers kept across frames so focus, tab and workspace switches hit the cache. The least recently
/// used one makes room for a new one: frames that draw only the pointer leave the cache as it is, so it cannot wait for
/// every monitor to have drawn before it forgets something.
const MAX_CACHED_TEXT: usize = 128;
/// Measured string widths kept across frames.
const MAX_CACHED_WIDTHS: usize = 256;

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

impl Key {
    fn matches(&self, text: &str, font: &str, color: [u8; 4], width: i32, height: i32, scale: u32) -> bool {
        self.width == width
            && self.height == height
            && self.scale == scale
            && self.color == color
            && self.text == text
            && self.font == font
    }
}

/// Rendered text and its size in buffer pixels.
#[derive(Clone)]
pub struct TextBuffer {
    pub buffer: MemoryRenderBuffer,
    pub size: (i32, i32),
}

struct CachedText {
    key: Key,
    buffer: TextBuffer,
    /// `Text::uses` when it was last used.
    last_used: u64,
}

#[derive(Default)]
pub struct Text {
    cache: Vec<CachedText>,
    widths: RefCell<Vec<(String, String, i32)>>,
    /// Counts what was looked up in `cache`.
    uses: u64,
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
        if text.is_empty() {
            return 0;
        }
        let font_str = font.unwrap_or("");
        if let Some(&(_, _, width)) = self.widths.borrow().iter().find(|(t, f, _)| t == text && f == font_str) {
            return width;
        }
        let Some((_, layout)) = layout_for(&font_description(font)) else { return 0 };
        layout.set_text(text);
        layout.set_single_paragraph_mode(true);
        let width = layout.pixel_size().0;
        let mut widths = self.widths.borrow_mut();
        if widths.len() >= MAX_CACHED_WIDTHS {
            widths.clear();
        }
        widths.push((text.to_string(), font_str.to_string(), width));
        width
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
        self.uses += 1;
        let font_str = font.unwrap_or("");
        let color_u8 = color.map(|c| (c * 255.0).round() as u8);
        let scale_key = (scale * 120.0).round() as u32;
        if let Some(entry) = self
            .cache
            .iter_mut()
            .find(|e| e.key.matches(text, font_str, color_u8, width, height, scale_key))
        {
            entry.last_used = self.uses;
            return Some(entry.buffer.clone());
        }
        let key = Key {
            text: text.to_string(),
            font: font_str.to_string(),
            color: color_u8,
            width,
            height,
            scale: scale_key,
        };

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
        let row_bytes = buffer_width as usize * 4;
        let data = surface.data().ok()?;
        // cairo ARGB32 is premultiplied native-endian ARGB, i.e. DRM Argb8888 on little-endian.
        let buffer = if stride == row_bytes {
            MemoryRenderBuffer::from_slice(
                &data[..row_bytes * buffer_height as usize],
                Fourcc::Argb8888,
                (buffer_width, buffer_height),
                1,
                Transform::Normal,
                None,
            )
        } else {
            let mut packed = Vec::with_capacity(row_bytes * buffer_height as usize);
            for row in 0..buffer_height as usize {
                packed.extend_from_slice(&data[row * stride..row * stride + row_bytes]);
            }
            MemoryRenderBuffer::from_slice(&packed, Fourcc::Argb8888, (buffer_width, buffer_height), 1, Transform::Normal, None)
        };
        let text = TextBuffer { buffer, size: (buffer_width, buffer_height) };
        if self.cache.len() >= MAX_CACHED_TEXT
            && let Some(oldest) = (0..self.cache.len()).min_by_key(|&i| self.cache[i].last_used)
        {
            self.cache.swap_remove(oldest);
        }
        self.cache.push(CachedText { key, buffer: text.clone(), last_used: self.uses });
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cache_survives_focus_and_workspace_switches() {
        let mut text = Text::default();
        let white = [1.0, 1.0, 1.0, 1.0];
        let grey = [0.5, 0.5, 0.5, 1.0];
        let a = text.render("foot", None, white, 40, 18, 1.0).unwrap();
        // Focus moves away: white is not used in this frame, only grey is.
        let _b = text.render("foot", None, grey, 40, 18, 1.0).unwrap();
        // Focus returns: the cached white buffer is still there.
        let a2 = text.render("foot", None, white, 40, 18, 1.0).unwrap();
        assert_eq!(a.size, a2.size);
        assert_eq!(text.cache.len(), 2);
    }

    #[test]
    fn width_cache_matches_measured_width() {
        let text = Text::default();
        let w1 = text.width("[it]", None);
        let w2 = text.width("[it]", None);
        assert!(w1 > 0);
        assert_eq!(w1, w2);
        assert_eq!(text.widths.borrow().len(), 1);
    }

    /// A title that changes all the time (a terminal, a progress) does not fill the memory, even while no frame is
    /// finished: one monitor draws titles, the other only the pointer.
    #[test]
    fn text_cache_forgets_the_least_recently_used() {
        let mut text = Text::default();
        let white = [1.0, 1.0, 1.0, 1.0];
        text.render("kept", None, white, 80, 18, 1.0).unwrap();
        for i in 0..MAX_CACHED_TEXT * 3 {
            text.render(&format!("progress {i}%"), None, white, 80, 18, 1.0).unwrap();
            assert!(text.cache.len() <= MAX_CACHED_TEXT);
            // Drawn in every frame, so never the least recently used.
            text.render("kept", None, white, 80, 18, 1.0).unwrap();
        }
        assert!(text.cache.iter().any(|e| e.key.text == "kept"));
        assert!(!text.cache.iter().any(|e| e.key.text == "progress 0%"));
        assert!(text.cache.iter().any(|e| e.key.text == format!("progress {}%", MAX_CACHED_TEXT * 3 - 1)));
    }
}
