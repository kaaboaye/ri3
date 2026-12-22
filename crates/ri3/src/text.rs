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

/// What a picture of a text is drawn from, apart from the width it has: that one is a range in `CachedText`.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    text: String,
    font: String,
    color: [u8; 4],
    height: i32,
    /// Output scale in 120ths.
    scale: u32,
}

impl Key {
    fn matches(&self, text: &str, font: &str, color: [u8; 4], height: i32, scale: u32) -> bool {
        self.height == height && self.scale == scale && self.color == color && self.text == text && self.font == font
    }
}

/// Rendered text and its size in buffer pixels.
#[derive(Clone)]
pub struct TextBuffer {
    pub buffer: MemoryRenderBuffer,
    pub size: (i32, i32),
}

/// The glyphs of a line pango cut off with an ellipsis, and where they are: two widths with the same draw the same
/// pixels, and so does every width between them (the wider, the more pango keeps). The advance of the last glyph moves
/// nothing that is drawn, and pango widens the ellipsis to the width it was given, so the last one's does not count.
#[derive(PartialEq, Eq)]
struct Shape {
    text_height: i32,
    /// Byte offset and length in the text, and how many glyphs, of each run.
    runs: Vec<(i32, i32, usize)>,
    /// Glyph, advance, x and y offset.
    glyphs: Vec<(u32, i32, i32, i32)>,
}

impl Shape {
    fn of(layout: &pango::Layout, text_height: i32) -> Self {
        let mut shape = Shape { text_height, runs: Vec::new(), glyphs: Vec::new() };
        if let Some(line) = layout.line_readonly(0) {
            for run in line.runs() {
                let glyph_string = run.glyph_string();
                let glyphs = glyph_string.glyph_info();
                shape.runs.push((run.item().offset(), run.item().length(), glyphs.len()));
                shape.glyphs.extend(glyphs.iter().map(|g| {
                    let geometry = g.geometry();
                    (g.glyph(), geometry.width(), geometry.x_offset(), geometry.y_offset())
                }));
            }
        }
        if let Some(last) = shape.glyphs.last_mut() {
            last.1 = 0;
        }
        shape
    }
}

struct CachedText {
    key: Key,
    /// The widths `buffer` is the picture for: from its own width up for a text that fits, the widths pango cut it at
    /// with the same `shape`, or the one width it was drawn for.
    widths: std::ops::RangeInclusive<i32>,
    shape: Option<Shape>,
    buffer: TextBuffer,
    /// Logical width of `buffer`: as far as the text is drawn, never more than the width asked for.
    drawn: i32,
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

/// A layout for measuring in logical pixels at `scale`. Drawn onto a context with the same scale, it gives what one
/// made for that context does.
fn layout_for(font: &pango::FontDescription, scale: f64) -> Option<(cairo::Context, pango::Layout)> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    cr.scale(scale, scale);
    let layout = pangocairo::functions::create_layout(&cr);
    layout.set_font_description(Some(font));
    Some((cr, layout))
}

impl Text {
    /// Pixel height of one line in `font` (i3's `font.height`).
    pub fn font_height(&self, font: Option<&str>) -> i32 {
        let desc = font_description(font);
        layout_for(&desc, 1.0).map(|(_, layout)| layout.pixel_size().1).unwrap_or(13)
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
        let Some((_, layout)) = layout_for(&font_description(font), 1.0) else { return 0 };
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

    /// `text` rendered for at most a `width`×`height` logical area, vertically centred, ellipsized at the end, and its
    /// logical width: the buffer is only as wide as the text is drawn (in physical pixels at `scale`, so text stays
    /// sharp on scaled outputs). A text that fits keeps its picture at every width it fits in, and one cut off keeps
    /// it while pango cuts it at the same place, so that a container that changes its width (a resize, a tab more)
    /// does not draw its titles anew at every pixel.
    pub fn render(
        &mut self,
        text: &str,
        font: Option<&str>,
        color: [f32; 4],
        width: i32,
        height: i32,
        scale: f64,
    ) -> Option<(TextBuffer, i32)> {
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
            .find(|e| e.widths.contains(&width) && e.key.matches(text, font_str, color_u8, height, scale_key))
        {
            entry.last_used = self.uses;
            return Some((entry.buffer.clone(), entry.drawn));
        }

        // Lay out in logical pixels at the output's scale (its hinting), rasterize in physical ones.
        let (_measure, layout) = layout_for(&font_description(font), scale)?;
        layout.set_text(text);
        layout.set_single_paragraph_mode(true);
        layout.set_width(width * pango::SCALE);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        let cut = layout.is_ellipsized();
        if !cut {
            // Without a width a text that runs from right to left starts at the left too, as it does in a buffer
            // only as wide as the text: pango would align it to the right of `width`.
            layout.set_width(-1);
        }
        // In whole pixels, rounded outwards.
        let (ink, logical) = layout.pixel_extents();
        let text_height = logical.height();
        let ink_right = (ink.x() + ink.width()).max(0);
        let right_to_left = pango::find_base_dir(text) == pango::Direction::Rtl;
        let (drawn, widths, shape) = if !cut {
            // Italic letters can reach past the logical width.
            let needed = logical.width().max(ink_right);
            if needed <= width { (needed, needed..=i32::MAX, None) } else { (width, width..=width, None) }
        } else if right_to_left || ink_right > width {
            // Cut off from right to left, the text is aligned to the right of `width`.
            (width, width..=width, None)
        } else {
            // Pango makes the line of a text it cut as wide as `width`, past the ellipsis.
            (ink_right, width..=width, Some(Shape::of(&layout, text_height)))
        };
        if let Some(shape) = &shape
            && let Some(entry) = self
                .cache
                .iter_mut()
                .find(|e| e.shape.as_ref() == Some(shape) && e.key.matches(text, font_str, color_u8, height, scale_key))
        {
            entry.widths = *entry.widths.start().min(&width)..=*entry.widths.end().max(&width);
            entry.last_used = self.uses;
            return Some((entry.buffer.clone(), entry.drawn));
        }

        let (buffer_width, buffer_height) = ((drawn as f64 * scale).round() as i32, (height as f64 * scale).round() as i32);
        if drawn <= 0 || buffer_width <= 0 || buffer_height <= 0 {
            return None;
        }
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, buffer_width, buffer_height).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.scale(scale, scale);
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
        let key = Key { text: text.to_string(), font: font_str.to_string(), color: color_u8, height, scale: scale_key };
        let text = TextBuffer { buffer, size: (buffer_width, buffer_height) };
        if self.cache.len() >= MAX_CACHED_TEXT
            && let Some(oldest) = (0..self.cache.len()).min_by_key(|&i| self.cache[i].last_used)
        {
            self.cache.swap_remove(oldest);
        }
        self.cache.push(CachedText { key, widths, shape, buffer: text.clone(), drawn, last_used: self.uses });
        Some((text, drawn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
    const MONO: Option<&str> = Some("pango:DejaVu Sans Mono 10");

    /// The pixels of `text` as `render` drew them before it kept pictures across widths, in a buffer as wide as
    /// `width`, and whether pango cut it off.
    fn drawn_at_width(text: &str, font: Option<&str>, width: i32, height: i32, scale: f64) -> (Vec<u8>, bool) {
        let cut;
        let (bw, bh) = ((width as f64 * scale).round() as i32, (height as f64 * scale).round() as i32);
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, bw, bh).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            cr.scale(scale, scale);
            let layout = pangocairo::functions::create_layout(&cr);
            layout.set_font_description(Some(&font_description(font)));
            layout.set_text(text);
            layout.set_width(width * pango::SCALE);
            layout.set_ellipsize(pango::EllipsizeMode::End);
            layout.set_single_paragraph_mode(true);
            let (_, text_height) = layout.pixel_size();
            cut = layout.is_ellipsized();
            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            cr.move_to(0.0, ((height - text_height) / 2) as f64);
            pangocairo::functions::show_layout(&cr, &layout);
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        ((0..bh as usize).flat_map(|y| data[y * stride..y * stride + bw as usize * 4].to_vec()).collect(), cut)
    }

    fn pixels(text: &TextBuffer) -> Vec<u8> {
        let mut buffer = text.buffer.clone();
        let mut pixels = Vec::new();
        buffer
            .render()
            .draw(|mem| {
                pixels.extend_from_slice(mem);
                Ok::<_, ()>(Vec::new())
            })
            .unwrap();
        pixels
    }

    #[test]
    fn text_cache_survives_focus_and_workspace_switches() {
        let mut text = Text::default();
        let grey = [0.5, 0.5, 0.5, 1.0];
        let (a, _) = text.render("foot", None, WHITE, 40, 18, 1.0).unwrap();
        // Focus moves away: white is not used in this frame, only grey is.
        let _b = text.render("foot", None, grey, 40, 18, 1.0).unwrap();
        // Focus returns: the cached white buffer is still there.
        let (a2, _) = text.render("foot", None, WHITE, 40, 18, 1.0).unwrap();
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

    /// A title that fits keeps one picture at every width it fits in; cut off, it is another one.
    #[test]
    fn fitting_text_is_drawn_once_for_every_width() {
        let mut text = Text::default();
        let (first, drawn) = text.render("foot", MONO, WHITE, 956, 20, 1.0).unwrap();
        for width in [572, 1340, 200, 100, drawn] {
            let (again, again_drawn) = text.render("foot", MONO, WHITE, width, 20, 1.0).unwrap();
            assert_eq!((again.size, again_drawn), (first.size, drawn));
        }
        assert_eq!(text.cache.len(), 1);
        let (cut, cut_drawn) = text.render("foot", MONO, WHITE, 18, 20, 1.0).unwrap();
        assert!(cut_drawn <= 18 && cut.size.0 < first.size.0);
        assert_eq!(text.cache.len(), 2);
    }

    /// A long title in a container that gets narrower and wider pixel by pixel is drawn once for each place pango cuts
    /// it, not once for each width.
    #[test]
    fn cut_text_is_drawn_once_for_each_place_it_is_cut() {
        let mut text = Text::default();
        let title = "Very Long Window Title - Testing Ellipsization Across Many Widths 0123456789";
        for width in 120..200 {
            let (_, drawn) = text.render(title, MONO, WHITE, width, 20, 1.0).unwrap();
            assert!(drawn <= width);
        }
        // 80 pixels are about ten characters of this font.
        let pictures = text.cache.len();
        assert!((9..=12).contains(&pictures), "{pictures} pictures for 80 widths");
        for width in (120..200).rev() {
            text.render(title, MONO, WHITE, width, 20, 1.0).unwrap();
        }
        assert_eq!(text.cache.len(), pictures);
    }

    /// Every picture `render` gives, also one it drew for another width, has the pixels of one drawn at that width, in
    /// a mixed order of texts, fonts, scales and widths (pictures kept across widths, forgotten and drawn again).
    /// A text from right to left that fits starts at the left of its buffer, where one as wide as the width had it at
    /// the right.
    #[test]
    fn kept_pictures_are_what_the_width_draws() {
        let texts = [
            "GitHub - smithay/smithay: A smithy for rusty wayland compositors - Chromium",
            "Inbox - رسالة جديدة من صديق قديم عن العمل",
            "🎉 Party planning 🎂 for the weekend — Google Docs",
            "日本語のウィンドウタイトルがとても長い場合のテスト",
            "Zoë Ångström naïve café ﬁnance office affluent e\u{301}e\u{301}",
            "مرحبا بالعالم هذا عنوان نافذة",
        ];
        let fonts = [Some("pango:DejaVu Sans 10"), Some("pango:DejaVu Serif Italic 12"), MONO];
        let scales = [1.0, 1.25, 2.0];
        let mut cases = Vec::new();
        for text in 0..texts.len() {
            for font in 0..fonts.len() {
                for scale in 0..scales.len() {
                    cases.extend((10..=250).step_by(3).map(|width| (text, font, scale, width)));
                }
            }
        }
        // A fixed shuffle, then in order: the widths a picture is kept for grow from both ends and from the middle.
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        for i in (1..cases.len()).rev() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            cases.swap(i, (state >> 33) as usize % (i + 1));
        }
        let mut sorted = cases.clone();
        sorted.sort();
        let mut text = Text::default();
        for &(t, f, s, width) in cases.iter().chain(&sorted) {
            let (sample, font, scale) = (texts[t], fonts[f], scales[s]);
            let (picture, drawn) = text.render(sample, font, WHITE, width, 18, scale).unwrap();
            assert!(drawn <= width);
            assert_eq!(picture.size, ((drawn as f64 * scale).round() as i32, (18.0 * scale).round() as i32));
            let (got, (wanted, cut)) = (pixels(&picture), drawn_at_width(sample, font, width, 18, scale));
            let (columns, wanted_columns) = (picture.size.0 as usize * 4, wanted.len() / picture.size.1 as usize);
            if !cut && pango::find_base_dir(sample) == pango::Direction::Rtl {
                continue;
            }
            for (row, wanted_row) in got.chunks(columns).zip(wanted.chunks(wanted_columns)) {
                assert!(
                    wanted_row[..columns] == *row && wanted_row[columns..].iter().all(|&b| b == 0),
                    "{sample:?} in {font:?} at {scale}, {width} wide"
                );
            }
        }
    }

    /// A title that changes all the time (a terminal, a progress) does not fill the memory, even while no frame is
    /// finished: one monitor draws titles, the other only the pointer.
    #[test]
    fn text_cache_forgets_the_least_recently_used() {
        let mut text = Text::default();
        text.render("kept", None, WHITE, 80, 18, 1.0).unwrap();
        for i in 0..MAX_CACHED_TEXT * 3 {
            text.render(&format!("progress {i}%"), None, WHITE, 80, 18, 1.0).unwrap();
            assert!(text.cache.len() <= MAX_CACHED_TEXT);
            // Drawn in every frame, so never the least recently used.
            text.render("kept", None, WHITE, 80, 18, 1.0).unwrap();
        }
        assert!(text.cache.iter().any(|e| e.key.text == "kept"));
        assert!(!text.cache.iter().any(|e| e.key.text == "progress 0%"));
        assert!(text.cache.iter().any(|e| e.key.text == format!("progress {}%", MAX_CACHED_TEXT * 3 - 1)));
    }
}
