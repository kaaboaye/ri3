//! Colors and sizes from the bar's config, with i3bar's defaults and fallbacks (`init_colors` in
//! `i3bar/src/xcb.c`).

use ri3_ipc::reply::{BarColors, BarConfig};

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

/// Text, background and border of a workspace button or the binding mode indicator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonColors {
    pub text: Rgba,
    pub background: Rgba,
    pub border: Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Colors {
    pub bar_fg: Rgba,
    pub bar_bg: Rgba,
    pub sep_fg: Rgba,
    /// The same three on the output that has focus.
    pub focus_bar_fg: Rgba,
    pub focus_bar_bg: Rgba,
    pub focus_sep_fg: Rgba,
    pub focused_ws: ButtonColors,
    pub active_ws: ButtonColors,
    pub inactive_ws: ButtonColors,
    pub urgent_ws: ButtonColors,
    pub binding_mode: ButtonColors,
}

impl Colors {
    /// The bar's colors; without `transparency` (i3bar's `-t`) everything is opaque.
    pub fn new(c: &BarColors, transparency: bool) -> Colors {
        let color = |value: &Option<String>, default: &str| {
            let rgba = Rgba::parse(value.as_deref().unwrap_or(default));
            if transparency { rgba } else { rgba.opaque() }
        };
        let fallback = |value: &Option<String>, fallback: Rgba| match value {
            Some(_) => color(value, ""),
            None => fallback,
        };
        let button = |text: &Option<String>, bg: &Option<String>, border: &Option<String>, defaults: [&str; 3]| {
            ButtonColors { text: color(text, defaults[0]), background: color(bg, defaults[1]), border: color(border, defaults[2]) }
        };
        let bar_fg = color(&c.statusline, "#ffffff");
        let bar_bg = color(&c.background, "#000000");
        let sep_fg = color(&c.separator, "#666666");
        let urgent_ws = button(
            &c.urgent_workspace_text,
            &c.urgent_workspace_bg,
            &c.urgent_workspace_border,
            ["#ffffff", "#900000", "#2f343a"],
        );
        Colors {
            bar_fg,
            bar_bg,
            sep_fg,
            focus_bar_fg: fallback(&c.focused_statusline, bar_fg),
            focus_bar_bg: fallback(&c.focused_background, bar_bg),
            focus_sep_fg: fallback(&c.focused_separator, sep_fg),
            focused_ws: button(
                &c.focused_workspace_text,
                &c.focused_workspace_bg,
                &c.focused_workspace_border,
                ["#ffffff", "#285577", "#4c7899"],
            ),
            active_ws: button(
                &c.active_workspace_text,
                &c.active_workspace_bg,
                &c.active_workspace_border,
                ["#ffffff", "#333333", "#333333"],
            ),
            inactive_ws: button(
                &c.inactive_workspace_text,
                &c.inactive_workspace_bg,
                &c.inactive_workspace_border,
                ["#888888", "#222222", "#333333"],
            ),
            urgent_ws,
            // No built-in default: the urgent workspace colors.
            binding_mode: ButtonColors {
                text: fallback(&c.binding_mode_text, urgent_ws.text),
                background: fallback(&c.binding_mode_bg, urgent_ws.background),
                border: fallback(&c.binding_mode_border, urgent_ws.border),
            },
        }
    }
}

impl Colors {
    /// The bar's background, text and separator color, on the output with focus or another one.
    pub fn bar(&self, focused: bool) -> (Rgba, Rgba, Rgba) {
        if focused {
            (self.focus_bar_bg, self.focus_bar_fg, self.focus_sep_fg)
        } else {
            (self.bar_bg, self.bar_fg, self.sep_fg)
        }
    }
}

/// The workspace button label for a workspace name, applying `strip_workspace_numbers` and
/// `strip_workspace_name` like i3bar (`1:mail` shows as `mail` or `1`).
pub fn workspace_label(config: &BarConfig, name: &str, num: i32) -> String {
    if !(config.strip_workspace_numbers || config.strip_workspace_name) || num < 0 {
        return name.to_string();
    }
    let number = num.to_string();
    // i3bar's `strspn(name, number)`: the leading characters that occur in the number.
    let mut offset = name.bytes().take_while(|b| number.as_bytes().contains(b)).count();
    if offset > 0 && name.as_bytes().get(offset) == Some(&b':') {
        offset += 1;
    }
    if config.strip_workspace_numbers {
        if offset < name.len() { name[offset..].to_string() } else { number }
    } else {
        number
    }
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

    #[test]
    fn defaults_and_fallbacks() {
        let mut c = BarColors::default();
        let colors = Colors::new(&c, false);
        assert_eq!(colors.bar_bg, Rgba::parse("#000000"));
        assert_eq!(colors.focused_ws.background, Rgba::parse("#285577"));
        assert_eq!(colors.binding_mode, colors.urgent_ws);
        assert_eq!(colors.focus_bar_bg, colors.bar_bg);

        c.background = Some("#11223344".into());
        c.urgent_workspace_bg = Some("#123456".into());
        let opaque = Colors::new(&c, false);
        assert_eq!(opaque.bar_bg.3, 1.0);
        assert_eq!(opaque.binding_mode.background, Rgba::parse("#123456"));
        assert_eq!(Colors::new(&c, true).bar_bg.3, 0x44 as f64 / 255.0);
    }

    #[test]
    fn strips_workspace_names() {
        let mut config = BarConfig { strip_workspace_numbers: true, ..Default::default() };
        assert_eq!(workspace_label(&config, "1:mail", 1), "mail");
        assert_eq!(workspace_label(&config, "2: web", 2), " web");
        assert_eq!(workspace_label(&config, "3", 3), "3");
        assert_eq!(workspace_label(&config, "chat", -1), "chat");
        config.strip_workspace_numbers = false;
        config.strip_workspace_name = true;
        assert_eq!(workspace_label(&config, "1:mail", 1), "1");
        config.strip_workspace_name = false;
        assert_eq!(workspace_label(&config, "1:mail", 1), "1:mail");
    }
}
