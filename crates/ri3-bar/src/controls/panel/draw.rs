//! Drawing the panel: the bar's background, font and accent color, with what stands on it in white and grey.

use pangocairo::cairo;
use ri3_bar::paint::{Font, Rgba};

use super::super::icons::{Icon, IconCache};
use super::layout::{BORDER, EDGE, Layout, Measure, PlacedRow, Span, Stop, Style, switch_size};
use super::view::{Part, Row, Slider, Tail, percent};
use crate::config::Colors;
use crate::draw;

/// The bar's font in the weights and sizes the panel needs.
pub struct Fonts {
    pub normal: Font,
    pub bold: Font,
    pub small: Font,
}

impl Fonts {
    pub fn new(font: &Font) -> Fonts {
        Fonts { normal: font.variant(false, 1.0), bold: font.variant(true, 1.0), small: font.variant(false, 0.9) }
    }

    pub fn get(&self, style: Style) -> &Font {
        match style {
            Style::Normal => &self.normal,
            Style::Bold => &self.bold,
            Style::Small => &self.small,
        }
    }

    pub fn set_scale(&self, scale: f64) {
        for font in [&self.normal, &self.bold, &self.small] {
            font.set_scale(scale);
        }
    }
}

impl Measure for Fonts {
    fn width(&self, text: &str, style: Style) -> i32 {
        self.get(style).text_width(text, false)
    }
}

/// The panel's colors, made from the bar's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub background: Rgba,
    pub border: Rgba,
    pub accent: Rgba,
    /// On the accent.
    pub on_accent: Rgba,
    pub text: Rgba,
    pub dim: Rgba,
    /// Lines, and the empty part of sliders.
    pub line: Rgba,
    pub hover: Rgba,
}

fn mix(a: Rgba, b: Rgba, part: f64) -> Rgba {
    let channel = |a: f64, b: f64| a + (b - a) * part;
    Rgba(channel(a.0, b.0), channel(a.1, b.1), channel(a.2, b.2), 1.0)
}

impl Palette {
    pub fn new(colors: &Colors, focused: bool) -> Palette {
        let (background, _, border) = colors.bar(focused);
        let background = background.opaque();
        // What is easy to read on it, whatever color the status line has.
        let light = 0.299 * background.0 + 0.587 * background.1 + 0.114 * background.2 > 0.5;
        let full = if light { Rgba(0.0, 0.0, 0.0, 1.0) } else { Rgba(1.0, 1.0, 1.0, 1.0) };
        let accent = colors.focused_ws.background.opaque();
        // A focused workspace that hardly differs from the bar is no color to see a slider by.
        let apart = (accent.0 - background.0).abs() + (accent.1 - background.1).abs() + (accent.2 - background.2).abs();
        let (accent, on_accent) =
            if apart < 0.45 { (mix(background, full, 0.8), background) } else { (accent, colors.focused_ws.text.opaque()) };
        Palette {
            background,
            border: border.opaque(),
            accent,
            on_accent,
            text: mix(background, full, 0.9),
            dim: mix(background, full, 0.55),
            line: mix(background, full, 0.15),
            hover: mix(background, full, 0.05),
        }
    }
}

pub struct Scene<'a> {
    pub rows: &'a [Row],
    pub layout: &'a Layout,
    /// The popup's size, lower than the layout if the screen is.
    pub width: i32,
    pub height: i32,
    pub scroll: i32,
    /// Under the pointer.
    pub hover: Option<(usize, Option<usize>)>,
    /// Where the keyboard is.
    pub focus: Option<Stop>,
    pub scale: f64,
    pub palette: Palette,
    pub fonts: &'a Fonts,
    pub icons: &'a IconCache,
}

struct Pen<'a> {
    cr: &'a cairo::Context,
    scene: &'a Scene<'a>,
}

impl Pen<'_> {
    /// One line of text in the middle of a row.
    fn text(&self, text: &str, style: Style, color: Rgba, span: Span, (y, height): (i32, i32)) {
        let font = self.scene.fonts.get(style);
        font.draw(self.cr, text, false, color, (span.x, y + (height - font.height) / 2), span.width);
    }

    /// The same, in the middle of `span`.
    fn centered(&self, text: &str, style: Style, color: Rgba, span: Span, row: (i32, i32)) {
        let width = self.scene.fonts.width(text, style).min(span.width);
        self.text(text, style, color, Span { x: span.x + (span.width - width) / 2, width }, row);
    }

    fn icon(&self, icon: Icon, color: Rgba, x: i32, (y, height): (i32, i32)) {
        let size = self.scene.layout.icon_size;
        let pixels = draw::physical_size(size, size, self.scene.scale).0 as u32;
        if let Some(image) = self.scene.icons.get(icon, pixels, color) {
            draw::icon(self.cr, &image, x, y + (height - size) / 2, size, 1.0);
        }
    }

    fn rect(&self, color: Rgba, x: i32, y: i32, width: i32, height: i32) {
        draw::rect(self.cr, color, x, y, width, height);
    }

    fn outline(&self, color: Rgba, x: i32, y: i32, width: i32, height: i32) {
        self.rect(color, x, y, width, 1);
        self.rect(color, x, y + height - 1, width, 1);
        self.rect(color, x, y, 1, height);
        self.rect(color, x + width - 1, y, 1, height);
    }

    fn boxed(&self, text: &str, strong: bool, span: Span, (y, height): (i32, i32), inset: i32) {
        let p = &self.scene.palette;
        let (top, inner) = (y + inset, height - 2 * inset);
        if strong {
            self.rect(p.accent, span.x, top, span.width, inner);
            self.centered(text, Style::Bold, p.on_accent, span, (y, height));
        } else {
            self.outline(mix(p.background, p.text, 0.35), span.x, top, span.width, inner);
            self.centered(text, Style::Normal, p.text, span, (y, height));
        }
    }

    fn slider(&self, slider: &Slider, place: &PlacedRow, row: (i32, i32)) {
        let (p, Some(span)) = (&self.scene.palette, place.slider) else { return };
        let middle = row.0 + row.1 / 2;
        let knob = span.x + (f64::from(span.width) * f64::from(slider.volume.clamp(0.0, 1.0))).round() as i32;
        let (fill, handle) = match slider {
            Slider { muted: true, .. } => (mix(p.background, p.text, 0.3), p.dim),
            Slider { hot: true, .. } => (p.accent, p.text),
            _ => (p.dim, mix(p.dim, p.text, 0.4)),
        };
        self.rect(p.line, span.x, middle - 2, span.width, 4);
        self.rect(fill, span.x, middle - 2, knob - span.x, 4);
        self.rect(handle, (knob - 2).clamp(span.x, span.x + span.width - 4), middle - 7, 4, 14);
        let value = if slider.muted { "muted".to_string() } else { percent(slider.volume) };
        let color = if slider.hot && !slider.muted { p.text } else { p.dim };
        let width = self.scene.fonts.width(&value, Style::Small).min(place.value.width);
        self.text(&value, Style::Small, color, Span { x: place.value.x + place.value.width - width, width }, row);
    }

    fn tail(&self, tail: &[Tail], place: &PlacedRow, row: (i32, i32)) {
        let p = &self.scene.palette;
        for (part, &span) in tail.iter().zip(&place.tail) {
            match part {
                Tail::Text(text) => self.text(text, Style::Small, p.dim, span, row),
                Tail::Icon(icon, _) => self.icon(*icon, p.dim, span.x, row),
                Tail::Arrow(open) => self.icon(if *open { Icon::Down } else { Icon::Right }, p.dim, span.x, row),
                Tail::Button { text, strong, .. } => self.boxed(text, *strong, span, row, 3),
                Tail::Chip(text, _) => {
                    self.outline(p.line, span.x, row.0 + 4, span.width, row.1 - 8);
                    let size = self.scene.layout.icon_size;
                    self.text(text, Style::Small, p.dim, Span { x: span.x + 5, width: span.width - size - 10 }, row);
                    self.icon(Icon::Down, p.dim, span.x + span.width - size, row);
                }
                Tail::Switch(on, _) => {
                    let (width, height) = switch_size(self.scene.layout.icon_size + 2);
                    let top = row.0 + (row.1 - height) / 2;
                    let knob = height - 6;
                    if *on {
                        self.rect(p.accent, span.x, top, width, height);
                        self.rect(p.on_accent, span.x + width - knob - 3, top + 3, knob, knob);
                    } else {
                        self.outline(p.dim, span.x, top, width, height);
                        self.rect(p.dim, span.x + 3, top + 3, knob, knob);
                    }
                }
            }
        }
    }

    fn row(&self, index: usize, row: &Row, place: &PlacedRow) {
        let (p, width) = (&self.scene.palette, self.scene.width);
        let at = (place.y - self.scene.scroll, place.height);
        let (y, height) = at;
        let hover = self.scene.hover.filter(|(row, _)| *row == index).map(|(_, button)| button);
        let focus = self.scene.focus.filter(|f| f.row == index).map(|f| f.button);
        let inside = Span { x: BORDER, width: width - 2 * BORDER };
        if let Part::Item(_) | Part::Heading { action: Some(_), .. } = &row.part {
            if hover.is_some() {
                self.rect(p.hover, inside.x, y, inside.width, height);
            }
            if focus.is_some() {
                self.rect(mix(p.background, p.text, 0.16), inside.x, y, inside.width, height);
                self.outline(p.dim, inside.x, y, inside.width, height);
            }
        }
        match &row.part {
            Part::Line => self.rect(p.line, inside.x, y + height / 2, inside.width, 1),
            Part::Heading { text, note, warn, tail, .. } => {
                self.text(text, Style::Small, p.dim, place.name, at);
                self.text(note, Style::Small, if *warn { p.accent } else { p.dim }, place.detail, at);
                self.tail(tail, place, at);
            }
            Part::Item(item) => {
                if item.chosen {
                    let x = if item.indent == 0 { BORDER } else { place.icon.unwrap_or(BORDER) - EDGE - 6 };
                    self.rect(p.accent, x, y, EDGE, height);
                }
                let color = if item.dim { p.dim } else { p.text };
                if let (Some(icon), Some(x)) = (item.icon, place.icon) {
                    self.icon(icon, if item.icon_hot { p.accent } else if item.chosen { p.text } else { p.dim }, x, at);
                }
                let style = if item.chosen { Style::Bold } else { Style::Normal };
                self.text(&item.name, style, color, place.name, at);
                self.text(&item.detail, Style::Small, p.dim, place.detail, at);
                self.tail(&item.tail, place, at);
                if let Some(slider) = &item.slider {
                    self.slider(slider, place, at);
                }
            }
            Part::Text(text) => self.text(text, Style::Small, p.dim, place.name, at),
            Part::Buttons(buttons) => {
                let boxed = buttons.iter().all(|b| b.icon.is_none());
                for (i, (button, &span)) in buttons.iter().zip(&place.tail).enumerate() {
                    if hover == Some(Some(i)) && !button.strong {
                        self.rect(p.hover, span.x, y, span.width, height);
                    }
                    if boxed {
                        self.boxed(&button.text, button.strong, span, at, 4);
                    } else {
                        let size = self.scene.layout.icon_size;
                        let color = if button.on { p.text } else { p.dim };
                        let text = self.scene.fonts.width(&button.text, Style::Normal);
                        let width = (size + 6 + text).min(span.width);
                        let x = span.x + (span.width - width) / 2;
                        if let Some(icon) = button.icon {
                            self.icon(icon, if button.on { p.accent } else { p.dim }, x, at);
                        }
                        self.text(&button.text, Style::Normal, color, Span { x: x + size + 6, width: width - size - 6 }, at);
                        if button.on {
                            self.rect(p.accent, span.x, y + height - EDGE, span.width, EDGE);
                        }
                    }
                    if focus == Some(Some(i)) {
                        self.outline(p.text, span.x, y + 2, span.width, height - 4);
                    }
                }
            }
            Part::Field { text, tail } => {
                let (top, inner) = (y + 3, height - 6);
                self.outline(p.text, place.name.x, top, place.name.width, inner);
                let room = place.name.width - 12;
                // The end of a long text, where the cursor is.
                let mut start = 0;
                while self.scene.fonts.width(&text[start..], Style::Normal) > room - 2
                    && let Some(next) = text[start..].chars().next()
                {
                    start += next.len_utf8();
                }
                let shown = &text[start..];
                let width = self.scene.fonts.width(shown, Style::Normal);
                self.text(shown, Style::Normal, p.text, Span { x: place.name.x + 6, width: width.max(1) }, at);
                self.rect(p.text, place.name.x + 7 + width, top + 4, 1, inner - 8);
                self.tail(tail, place, at);
            }
        }
    }
}

pub fn draw(scene: &Scene) -> Result<cairo::ImageSurface, cairo::Error> {
    let (surface, cr) = draw::canvas(scene.width, scene.height, scene.scale)?;
    draw::rect(&cr, scene.palette.background, 0, 0, scene.width, scene.height);
    let pen = Pen { cr: &cr, scene };
    for (i, (row, place)) in scene.rows.iter().zip(&scene.layout.rows).enumerate() {
        let y = place.y - scene.scroll;
        if y + place.height > 0 && y < scene.height {
            pen.row(i, row, place);
        }
    }
    pen.outline(scene.palette.border, 0, 0, scene.width, scene.height);
    drop(cr);
    surface.flush();
    Ok(surface)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ri3_ipc::reply::BarColors;

    fn palette(background: &str, focused: &str) -> Palette {
        let colors = BarColors {
            background: Some(background.into()),
            focused_workspace_bg: Some(focused.into()),
            focused_workspace_text: Some("#ffffff".into()),
            ..BarColors::default()
        };
        Palette::new(&Colors::new(&colors, false), true)
    }

    #[test]
    fn can_be_read_on_any_bar() {
        let dark = palette("#1a1a1a", "#f91880");
        assert_eq!((dark.accent, dark.on_accent), (Rgba::parse("#f91880"), Rgba::parse("#ffffff")));
        assert!(dark.text.0 > 0.8 && dark.dim.0 > 0.5);
        let light = palette("#eeeeee", "#285577");
        assert!(light.text.0 < 0.2, "dark letters on a light bar");
        let faint = palette("#123456", "#285577");
        assert!(faint.accent.0 > 0.7, "the accent would not be seen on it");
    }
}
