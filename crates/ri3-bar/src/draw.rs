//! Drawing a bar with cairo and pango, the way i3bar draws it (`draw_bars`, `draw_button`, `draw_statusline`).
//!
//! Positions are logical pixels; the images have the monitor's resolution, with rectangles and icons on whole
//! pixels of it.

use pangocairo::cairo;
pub use ri3_bar::paint::{Font, canvas, physical_size, rect, set_color};
use ri3_bar::paint::{Rgba, device};
use ri3_icons::Image;

use crate::config::{ButtonColors, Colors};
use crate::controls::icons::IconCache;
use crate::controls::panel::draw::Palette;
use crate::controls::{Symbol, symbol_colors};
use crate::layout::{BarLayout, Button, Measure, SEP_VOFF};
use crate::protocol::Block;

impl Measure for Font {
    fn text_width(&self, text: &str, markup: bool) -> i32 {
        Font::text_width(self, text, markup)
    }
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
    /// ri3's controls.
    pub symbols: &'a [Symbol],
    pub icons: &'a IconCache,
}

/// Space beside a symbol of ri3's controls, and between it and its text.
pub const SYMBOL_PADDING: i32 = 6;
pub const SYMBOL_GAP: i32 = 5;

/// How wide a symbol of ri3's controls is: always with room for "100%", so that the bar does not move with every step.
pub fn symbol_width(symbol: &Symbol, font: &Font) -> i32 {
    let text = symbol.text.as_ref().map_or(0, |text| SYMBOL_GAP + font.text_width("100%", false).max(font.text_width(text, false)));
    symbol_size(font) + 2 * SYMBOL_PADDING + text
}

fn symbol_size(font: &Font) -> i32 {
    (font.height - 2).max(8)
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
    let palette = Palette::new(c, scene.focused);
    for (place, symbol) in scene.layout.controls.iter().zip(scene.symbols) {
        let (background, color) = symbol_colors(symbol.look, &palette, bar_fg);
        if let Some(background) = background {
            rect(&cr, background, place.x, 0, place.width, scene.height);
        }
        let size = symbol_size(scene.font);
        if let Some(image) = scene.icons.get(symbol.icon, physical_size(size, size, scene.scale).0 as u32, color) {
            icon(&cr, &image, place.x + SYMBOL_PADDING, (scene.height - size) / 2, size, 1.0);
        }
        if let Some(text) = &symbol.text {
            let x = place.x + SYMBOL_PADDING + size + SYMBOL_GAP;
            let y = scene.height / 2 - scene.font.height / 2;
            scene.font.draw(&cr, text, false, color, (x, y), place.x + place.width - x);
        }
    }
    drop(cr);
    surface.flush();
    Ok(surface)
}
