//! Drawing a bar with cairo and pango, the way i3bar draws it (`draw_bars`, `draw_button`, `draw_statusline`).

use pangocairo::cairo;
use ri3_bar::paint::{Font, Rgba, rect};

use crate::config::{ButtonColors, Colors};
use crate::layout::{BarLayout, Button, Measure, SEP_VOFF};
use crate::protocol::Block;

impl Measure for Font {
    fn text_width(&self, text: &str, markup: bool) -> i32 {
        Font::text_width(self, text, markup)
    }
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
    /// This bar's output has the focused workspace.
    pub focused: bool,
    pub colors: &'a Colors,
    pub font: &'a Font,
    pub layout: &'a BarLayout,
    pub workspaces: Vec<Label<'a>>,
    pub mode: Option<Label<'a>>,
    pub blocks: &'a [Block],
    pub separator_symbol: Option<&'a str>,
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
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, scene.width, scene.height)?;
    let cr = cairo::Context::new(&surface)?;
    let c = scene.colors;
    let (bar_bg, bar_fg, sep_fg) =
        if scene.focused { (c.focus_bar_bg, c.focus_bar_fg, c.focus_sep_fg) } else { (c.bar_bg, c.bar_fg, c.sep_fg) };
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
    drop(cr);
    surface.flush();
    Ok(surface)
}
