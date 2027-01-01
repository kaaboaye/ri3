//! Colors, text and rectangles, drawn with cairo and pango the way i3's libi3 does.

use pangocairo::{cairo, pango};

/// An RGBA color, channels 0–1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba(pub f64, pub f64, pub f64, pub f64);

impl Rgba {
    /// Parses `#rrggbb` or `#rrggbbaa` like libi3's `draw_util_hex_to_color`: anything else is `#a9a9a9`.
    pub fn parse(text: &str) -> Rgba {
        let channel = |i: usize| {
            text.get(i..i + 2).and_then(|s| u8::from_str_radix(s, 16).ok()).map_or(0.0, |v| f64::from(v) / 255.0)
        };
        if text.len() < 7 || !text.starts_with('#') {
            return Rgba::parse("#a9a9a9");
        }
        let alpha = if text.len() == 9 { channel(7) } else { 1.0 };
        Rgba(channel(1), channel(3), channel(5), alpha)
    }

    pub fn opaque(self) -> Rgba {
        Rgba(self.0, self.1, self.2, 1.0)
    }

    /// Red, green and blue as bytes.
    pub fn bytes(self) -> [u8; 3] {
        [self.0, self.1, self.2].map(|channel| (channel * 255.0).round() as u8)
    }
}

/// i3's fallback font when none is configured (its X core default, `fixed`, is about this size).
const DEFAULT_FONT: &str = "monospace 9";

/// An i3 font spec as a pango description: `pango:DejaVu Sans 10` → `DejaVu Sans 10`. X core font names
/// (`-misc-fixed-…`) do not exist on Wayland and fall back to a monospace font.
pub fn font_description(spec: Option<&str>) -> pango::FontDescription {
    let name = match spec {
        Some(s) if s.starts_with("pango:") => s.trim_start_matches("pango:").trim(),
        Some(s) if !s.starts_with('-') && !s.is_empty() => s,
        _ => DEFAULT_FONT,
    };
    pango::FontDescription::from_string(name)
}

/// The bar's font, and text measuring.
pub struct Font {
    description: pango::FontDescription,
    /// Height of a line, i3's `font.height`.
    pub height: i32,
    /// A context for measuring.
    measure: cairo::Context,
}

impl Font {
    pub fn new(spec: Option<&str>) -> Font {
        Font::from_description(font_description(spec))
    }

    fn from_description(description: pango::FontDescription) -> Font {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).expect("cairo surface");
        let measure = cairo::Context::new(&surface).expect("cairo context");
        let layout = pangocairo::functions::create_layout(&measure);
        layout.set_font_description(Some(&description));
        let height = layout.pixel_size().1;
        Font { description, height, measure }
    }

    /// The same font in another weight and size.
    pub fn variant(&self, bold: bool, size: f64) -> Font {
        let mut description = self.description.clone();
        description.set_weight(if bold { pango::Weight::Bold } else { pango::Weight::Normal });
        let scaled = (f64::from(description.size()) * size).round() as i32;
        if description.is_size_absolute() { description.set_absolute_size(f64::from(scaled)) } else { description.set_size(scaled) }
        Font::from_description(description)
    }

    /// Measures for drawing at `scale`: hinted glyphs are not exactly twice as wide at scale 2.
    pub fn set_scale(&self, scale: f64) {
        self.measure.set_matrix(cairo::Matrix::new(scale, 0.0, 0.0, scale, 0.0, 0.0));
    }

    fn layout(&self, cr: &cairo::Context, text: &str, markup: bool) -> pango::Layout {
        let layout = pangocairo::functions::create_layout(cr);
        layout.set_font_description(Some(&self.description));
        // Invalid markup is shown as text instead of not at all.
        if markup && pango::parse_markup(text, '\0').is_ok() {
            layout.set_markup(text);
        } else {
            layout.set_text(text);
        }
        layout
    }

    /// The width of `text` on one line.
    pub fn text_width(&self, text: &str, markup: bool) -> i32 {
        self.layout(&self.measure, text, markup).pixel_size().0
    }

    /// Draws `text` at `(x, y)` like libi3's `draw_text_pango`: one line, ellipsized to `max_width`, vertically
    /// centred on a line of the font.
    pub fn draw(&self, cr: &cairo::Context, text: &str, markup: bool, color: Rgba, (x, y): (i32, i32), max_width: i32) {
        if max_width <= 0 {
            return;
        }
        let layout = self.layout(cr, text, markup);
        layout.set_width(max_width * pango::SCALE);
        layout.set_wrap(pango::WrapMode::Char);
        layout.set_ellipsize(pango::EllipsizeMode::End);
        layout.set_single_paragraph_mode(true);
        let height = layout.pixel_size().1;
        set_color(cr, color);
        cr.move_to(f64::from(x), f64::from(y - (height - self.height) / 2));
        pangocairo::functions::show_layout(cr, &layout);
    }
}

pub fn set_color(cr: &cairo::Context, c: Rgba) {
    cr.set_source_rgba(c.0, c.1, c.2, c.3);
}

/// Fills a rectangle whose edges are moved to whole pixels.
pub fn rect(cr: &cairo::Context, color: Rgba, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let ((x0, y0), (x1, y1)) = (device(cr, x, y), device(cr, x + w, y + h));
    let matrix = cr.matrix();
    cr.identity_matrix();
    set_color(cr, color);
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    let _ = cr.fill();
    cr.set_matrix(matrix);
}

/// The whole pixel of the image nearest to a logical position.
pub fn device(cr: &cairo::Context, x: i32, y: i32) -> (f64, f64) {
    let (x, y) = cr.user_to_device(f64::from(x), f64::from(y));
    (x.round(), y.round())
}

/// A new image for `width`×`height` logical pixels at `scale`, and a context to draw on it.
pub fn canvas(width: i32, height: i32, scale: f64) -> Result<(cairo::ImageSurface, cairo::Context), cairo::Error> {
    let (w, h) = physical_size(width, height, scale);
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
    let cr = cairo::Context::new(&surface)?;
    cr.scale(scale, scale);
    Ok((surface, cr))
}

/// The size of an image for `width`×`height` logical pixels, as `wp-fractional-scale-v1` rounds it.
pub fn physical_size(width: i32, height: i32, scale: f64) -> (i32, i32) {
    let size = |v: i32| ((f64::from(v) * scale).round() as i32).max(1);
    (size(width), size(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors_like_libi3() {
        assert_eq!(Rgba::parse("#ff0000"), Rgba(1.0, 0.0, 0.0, 1.0));
        assert_eq!(Rgba::parse("#00ff0080").3, 128.0 / 255.0);
        assert_eq!(Rgba::parse("red"), Rgba::parse("#A9A9A9"));
    }
}
