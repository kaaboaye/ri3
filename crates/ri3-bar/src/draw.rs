//! Drawing a bar with cairo and pango, the way i3bar draws it (`draw_bars`, `draw_button`, `draw_statusline`).
//!
//! Positions are logical pixels; the images have the monitor's resolution, with rectangles and icons on whole
//! pixels of it.

use pangocairo::{cairo, pango};

use ri3_icons::Image;

use crate::config::{ButtonColors, Colors, Rgba};
use crate::layout::{BarLayout, Button, Measure, SEP_VOFF};
use crate::protocol::Block;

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
        let description = font_description(spec);
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).expect("cairo surface");
        let measure = cairo::Context::new(&surface).expect("cairo context");
        let layout = pangocairo::functions::create_layout(&measure);
        layout.set_font_description(Some(&description));
        let height = layout.pixel_size().1;
        Font { description, height, measure }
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

impl Measure for Font {
    fn text_width(&self, text: &str, markup: bool) -> i32 {
        self.layout(&self.measure, text, markup).pixel_size().0
    }
}

pub fn set_color(cr: &cairo::Context, c: Rgba) {
    cr.set_source_rgba(c.0, c.1, c.2, c.3);
}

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
fn device(cr: &cairo::Context, x: i32, y: i32) -> (f64, f64) {
    let (x, y) = cr.user_to_device(f64::from(x), f64::from(y));
    (x.round(), y.round())
}

/// An icon for cairo, which uses the same pixel format.
pub fn icon_surface(icon: Image) -> Option<cairo::ImageSurface> {
    let size = icon.size as i32;
    cairo::ImageSurface::create_for_data(icon.bgra, cairo::Format::ARgb32, size, size, size * 4).ok()
}

/// Draws an icon centred on a square of `size` logical pixels, without scaling: it has been loaded for this scale.
pub fn icon(cr: &cairo::Context, icon: &cairo::ImageSurface, x: i32, y: i32, size: i32, alpha: f64) {
    let ((x0, y0), (x1, y1)) = (device(cr, x, y), device(cr, x + size, y + size));
    let (dx, dy) = ((x1 - x0 - f64::from(icon.width())) / 2.0, (y1 - y0 - f64::from(icon.height())) / 2.0);
    let matrix = cr.matrix();
    cr.identity_matrix();
    if cr.set_source_surface(icon, x0 + dx.floor(), y0 + dy.floor()).is_ok() {
        let _ = cr.paint_with_alpha(alpha);
    }
    cr.set_matrix(matrix);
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

/// A button label.
pub struct Label<'a> {
    pub text: &'a str,
    pub markup: bool,
    pub colors: ButtonColors,
}

/// Everything one bar shows.
pub struct Scene<'a> {
    pub width: i32,
    pub height: i32,
    pub scale: f64,
    /// This bar's output has the focused workspace.
    pub focused: bool,
    pub colors: &'a Colors,
    pub font: &'a Font,
    pub layout: &'a BarLayout,
    pub workspaces: Vec<Label<'a>>,
    pub mode: Option<Label<'a>>,
    pub blocks: &'a [Block],
    pub separator_symbol: Option<&'a str>,
    /// The tray's icons; items without one leave a gap.
    pub tray: Vec<Option<&'a cairo::ImageSurface>>,
}

/// i3bar's `draw_button`: a 1 px border inset by 1 px from the bar's edges, the label centred.
fn draw_button(cr: &cairo::Context, font: &Font, bar_height: i32, button: &Button, label: &Label) {
    let height = bar_height - 2;
    rect(cr, label.colors.border, button.x, 1, button.width, height);
    rect(cr, label.colors.background, button.x + 1, 2, button.width - 2, height - 2);
    let y = bar_height / 2 - font.height / 2;
    let at = (button.x + (button.width - button.text_width) / 2, y);
    font.draw(cr, label.text, label.markup, label.colors.text, at, button.text_width);
}

/// Draws `scene` into a new ARGB32 image.
pub fn draw(scene: &Scene) -> Result<cairo::ImageSurface, cairo::Error> {
    let (surface, cr) = canvas(scene.width, scene.height, scene.scale)?;
    let c = scene.colors;
    let (bar_bg, bar_fg, sep_fg) = c.bar(scene.focused);
    cr.set_operator(cairo::Operator::Source);
    rect(&cr, bar_bg, 0, 0, scene.width, scene.height);
    cr.set_operator(cairo::Operator::Over);

    for (button, label) in scene.layout.workspaces.iter().zip(&scene.workspaces) {
        draw_button(&cr, scene.font, scene.height, button, label);
    }
    if let (Some(button), Some(label)) = (&scene.layout.mode, &scene.mode) {
        draw_button(&cr, scene.font, scene.height, button, label);
    }

    if let Some(status) = &scene.layout.status {
        cr.save()?;
        cr.rectangle(f64::from(status.x), 0.0, f64::from(status.visible_width), f64::from(scene.height));
        cr.clip();
        let origin = status.x - status.clip_left;
        let h = scene.height;
        let text_y = h / 2 - scene.font.height / 2;
        for b in &status.blocks {
            let block = &scene.blocks[b.index];
            let x = origin + b.x;
            let fg = if block.urgent {
                c.urgent_ws.text
            } else {
                block.color.as_deref().map_or(bar_fg, Rgba::parse)
            };
            let has_border = block.border.is_some();
            let [top, right, bottom, left] = if has_border {
                [block.border_top, block.border_right, block.border_bottom, block.border_left].map(|v| v as i32)
            } else {
                [0; 4]
            };
            if has_border || block.background.is_some() || block.urgent {
                let (border, background) = if block.urgent {
                    (c.urgent_ws.border, c.urgent_ws.background)
                } else {
                    (
                        block.border.as_deref().map_or(bar_bg, Rgba::parse),
                        block.background.as_deref().map_or(bar_bg, Rgba::parse),
                    )
                };
                rect(&cr, border, x, 1, b.full_width, h - 2);
                rect(&cr, background, x + left, 1 + top, b.full_width - right - left, h - bottom - top - 2);
            }
            let text = match (&block.short_text, b.short) {
                (Some(s), true) => s.as_str(),
                _ => block.full_text.as_str(),
            };
            scene.font.draw(&cr, text, block.markup, fg, (x + b.x_offset + left, text_y), b.width - left - right);

            if let Some(center) = b.separator_x {
                match scene.separator_symbol {
                    None => rect(&cr, sep_fg, origin + center, SEP_VOFF, 1, h - 2 * SEP_VOFF),
                    Some(symbol) => {
                        let symbol_width = scene.font.text_width(symbol, false);
                        let end = origin + b.separator_end;
                        let sep_block = b.separator_end - (b.x + b.full_width);
                        let sx = (end - sep_block).max(origin + center - symbol_width / 2);
                        scene.font.draw(&cr, symbol, false, sep_fg, (sx, text_y), end - sx);
                    }
                }
            }
        }
        cr.restore()?;
    }

    if let Some(tray) = &scene.layout.tray {
        for (x, surface) in tray.icons.iter().zip(&scene.tray) {
            if let Some(surface) = surface {
                icon(&cr, surface, *x, tray.padding, tray.size, 1.0);
            }
        }
    }
    drop(cr);
    surface.flush();
    Ok(surface)
}
