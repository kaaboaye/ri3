//! Drawing a tray menu in the bar's font and colors.

use std::f64::consts::{PI, TAU};

use pangocairo::cairo;
use ri3_bar::paint::{Font, Rgba};

use crate::config::Colors;
use crate::draw;
use crate::menu::{BORDER, LABEL_VOFF, MenuLayout};
use crate::tray::dbusmenu::{Entry, Tick, Toggle};

pub struct Scene<'a> {
    pub entries: &'a [Entry],
    pub layout: &'a MenuLayout,
    /// The popup's size, lower than the layout if the screen is.
    pub width: i32,
    pub height: i32,
    pub scroll: i32,
    pub selected: Option<usize>,
    pub scale: f64,
    /// The bar's output has the focused workspace.
    pub focused: bool,
    pub colors: &'a Colors,
    pub font: &'a Font,
}

/// Halfway between two colors, for entries that cannot be chosen.
fn blend(a: Rgba, b: Rgba) -> Rgba {
    Rgba((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0, (a.2 + b.2) / 2.0, 1.0)
}

pub fn draw(scene: &Scene) -> Result<cairo::ImageSurface, cairo::Error> {
    let (surface, cr) = draw::canvas(scene.width, scene.height, scene.scale)?;
    let (background, text, line) = scene.colors.bar(scene.focused);
    // A see-through bar is fine, a see-through menu is not.
    let background = background.opaque();
    let selected = scene.colors.focused_ws;
    draw::rect(&cr, background, 0, 0, scene.width, scene.height);
    let l = scene.layout;
    for (i, (entry, row)) in scene.entries.iter().zip(&l.rows).enumerate() {
        let y = row.y - scene.scroll;
        if y + row.height <= 0 || y >= scene.height {
            continue;
        }
        if entry.separator {
            draw::rect(&cr, line, l.tick_x, y + row.height / 2, scene.width - 2 * l.tick_x, 1);
            continue;
        }
        let mut color = if entry.enabled { text } else { blend(text, background) };
        if scene.selected == Some(i) {
            draw::rect(&cr, selected.background, BORDER, y, scene.width - 2 * BORDER, row.height);
            color = selected.text;
        }
        let top = y + LABEL_VOFF;
        if let Some(toggle) = entry.toggle {
            draw_tick(&cr, toggle, color, (f64::from(l.tick_x), f64::from(top)), f64::from(l.icon_size))?;
        }
        if let Some(icon) = entry.icon.clone().and_then(draw::icon_surface) {
            draw::icon(&cr, &icon, l.icon_x, top, l.icon_size, if entry.enabled { 1.0 } else { 0.5 });
        }
        // Measuring rounds up, so the widest label fits exactly.
        scene.font.draw(&cr, &entry.label, false, color, (l.label_x, top), l.label_width);
        if entry.submenu {
            let half = f64::from(l.icon_size) / 4.0;
            let center = (f64::from(l.arrow_x + l.icon_size) - half, f64::from(y) + f64::from(row.height) / 2.0);
            triangle(&cr, color, center, half, 0.0)?;
        }
    }

    // More entries above or below.
    let middle = f64::from(scene.width) / 2.0;
    let size = f64::from(l.icon_size) / 4.0;
    if scene.scroll > 0 {
        draw::rect(&cr, background, BORDER, 0, scene.width - 2 * BORDER, l.more_height());
        triangle(&cr, text, (middle, size * 1.5), size, -PI / 2.0)?;
    }
    if scene.scroll + scene.height < l.height {
        let top = scene.height - l.more_height();
        draw::rect(&cr, background, BORDER, top, scene.width - 2 * BORDER, l.more_height());
        triangle(&cr, text, (middle, f64::from(scene.height) - size * 1.5), size, PI / 2.0)?;
    }
    for (x, y, w, h) in [
        (0, 0, scene.width, BORDER),
        (0, scene.height - BORDER, scene.width, BORDER),
        (0, 0, BORDER, scene.height),
        (scene.width - BORDER, 0, BORDER, scene.height),
    ] {
        draw::rect(&cr, line, x, y, w, h);
    }
    drop(cr);
    surface.flush();
    Ok(surface)
}

/// A triangle pointing right, turned by `angle`.
fn triangle(cr: &cairo::Context, color: Rgba, center: (f64, f64), size: f64, angle: f64) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.translate(center.0, center.1);
    cr.rotate(angle);
    cr.move_to(-size / 2.0, -size);
    cr.line_to(size / 2.0, 0.0);
    cr.line_to(-size / 2.0, size);
    cr.close_path();
    draw::set_color(cr, color);
    cr.fill()?;
    cr.restore()
}

/// A checkbox or radio button in a square of `size` at `at`.
fn draw_tick(cr: &cairo::Context, toggle: Toggle, color: Rgba, at: (f64, f64), size: f64) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.translate(at.0, at.1);
    cr.scale(size, size);
    cr.set_line_width(0.07);
    draw::set_color(cr, color);
    // Or the circle starts with a line from the last label.
    cr.new_path();
    let tick = match toggle {
        Toggle::Check(tick) => {
            cr.rectangle(0.15, 0.15, 0.7, 0.7);
            cr.stroke()?;
            tick
        }
        Toggle::Radio(tick) => {
            cr.arc(0.5, 0.5, 0.37, 0.0, TAU);
            cr.stroke()?;
            tick
        }
    };
    match (tick, toggle) {
        (Tick::Off, _) => {}
        (Tick::On, Toggle::Check(_)) => {
            cr.set_line_width(0.12);
            cr.move_to(0.3, 0.5);
            cr.line_to(0.45, 0.66);
            cr.line_to(0.72, 0.33);
            cr.stroke()?;
        }
        (Tick::On, Toggle::Radio(_)) => {
            cr.arc(0.5, 0.5, 0.2, 0.0, TAU);
            cr.fill()?;
        }
        (Tick::Mixed, _) => {
            cr.rectangle(0.3, 0.44, 0.4, 0.12);
            cr.fill()?;
        }
    }
    cr.restore()
}
