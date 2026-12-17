//! Colors (`client.*`, bar `colors { … }`), parsed like i3's `draw_util_hex_to_color`.

use std::fmt;

use super::Problem;
use crate::util::strtol;

/// An sRGB color with alpha.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

impl Color {
    /// What i3 uses in place of a color it cannot parse.
    pub const FALLBACK: Color = Color::rgb(0xa9, 0xa9, 0xa9);

    pub const fn rgb(red: u8, green: u8, blue: u8) -> Color {
        Color { red, green, blue, alpha: 0xff }
    }

    /// Parses `#rrggbb` or `#rrggbbaa`. Like i3, anything starting with `#` and at least 6 characters long is
    /// accepted, each channel being the hex number its two characters start with (0 if none).
    pub fn parse(text: &str) -> Option<Color> {
        let bytes = text.as_bytes();
        if bytes.len() < 6 || bytes[0] != b'#' {
            return None;
        }
        let channel = |start: usize| {
            let digits = String::from_utf8_lossy(&bytes[start..(start + 2).min(bytes.len())]).into_owned();
            strtol(&digits, 16).map_or(0, |(value, _)| value.clamp(0, 255) as u8)
        };
        let alpha = if bytes.len() == "#rrggbbaa".len() { channel(7) } else { 0xff };
        Some(Color { red: channel(1), green: channel(3), blue: channel(5), alpha })
    }

    /// Parses a color from the config, reporting an error and using [`Color::FALLBACK`] like i3 when invalid.
    pub(super) fn from_config(text: &str, problems: &mut Vec<Problem>) -> Color {
        Color::parse(text).unwrap_or_else(|| {
            problems.push(Problem::Error(format!("invalid color \"{text}\", expected #rrggbb or #rrggbbaa")));
            Color::FALLBACK
        })
    }
}

/// `#rrggbb`, or `#rrggbbaa` when not opaque.
impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)?;
        if self.alpha != 0xff {
            write!(f, "{:02x}", self.alpha)?;
        }
        Ok(())
    }
}

impl fmt::Debug for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The colors of one window state (i3's `struct Colortriple`): `client.focused border background text indicator
/// child_border`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorClass {
    /// Border of the title bar.
    pub border: Color,
    /// Background of the title bar.
    pub background: Color,
    /// Title text.
    pub text: Color,
    /// The border side where the next window will open (split indicator).
    pub indicator: Color,
    /// The window border. Defaults to `background` when a `client.*` line does not give it.
    pub child_border: Color,
}

impl ColorClass {
    const fn new(border: Color, background: Color, text: Color, indicator: Color) -> ColorClass {
        ColorClass { border, background, text, indicator, child_border: background }
    }
}

/// The `client.*` colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientColors {
    /// `client.background`: fills the space of windows that do not cover their whole container.
    pub background: Color,
    /// The focused window.
    pub focused: ColorClass,
    /// The focused window of a container that is not focused.
    pub focused_inactive: ColorClass,
    /// Tab/stack title of the focused window; `None` means `focused` is used. Its `indicator` and `child_border`
    /// have no effect.
    pub focused_tab_title: Option<ColorClass>,
    pub unfocused: ColorClass,
    pub urgent: ColorClass,
    /// Placeholder windows of `append_layout`; only `background` and `text` are used.
    pub placeholder: ColorClass,
}

impl Default for ClientColors {
    /// i3's built-in colors.
    fn default() -> ClientColors {
        const fn hex(rgb: u32) -> Color {
            Color::rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
        }
        ClientColors {
            background: hex(0x000000),
            focused: ColorClass::new(hex(0x4c7899), hex(0x285577), hex(0xffffff), hex(0x2e9ef4)),
            focused_inactive: ColorClass::new(hex(0x333333), hex(0x5f676a), hex(0xffffff), hex(0x484e50)),
            focused_tab_title: None,
            unfocused: ColorClass::new(hex(0x333333), hex(0x222222), hex(0x888888), hex(0x292d2e)),
            urgent: ColorClass::new(hex(0x2f343a), hex(0x900000), hex(0xffffff), hex(0x900000)),
            placeholder: ColorClass::new(hex(0x000000), hex(0x0c0c0c), hex(0xffffff), hex(0x000000)),
        }
    }
}

impl ClientColors {
    /// `cfg_color`: a `client.<class> border background text [indicator [child_border]]` line.
    pub(super) fn set(&mut self, class: &str, values: [Option<&str>; 5], problems: &mut Vec<Problem>) {
        let [border, background, text, indicator, child_border] = values;
        let mut parse = |value: Option<&str>| value.map(|v| Color::from_config(v, problems));
        let (border, background, text) = (parse(border), parse(background), parse(text));
        let (indicator, child_border) = (parse(indicator), parse(child_border));

        let target = match class {
            "client.focused" => &mut self.focused,
            "client.focused_inactive" => &mut self.focused_inactive,
            "client.unfocused" => &mut self.unfocused,
            "client.urgent" => &mut self.urgent,
            "client.placeholder" => &mut self.placeholder,
            "client.focused_tab_title" => {
                if indicator.is_some() || child_border.is_some() {
                    problems.push(Problem::Warning(
                        "indicator and child_border colors have no effect for client.focused_tab_title".into(),
                    ));
                }
                // i3 starts from a zeroed struct here: transparent black.
                let unset = Color { red: 0, green: 0, blue: 0, alpha: 0 };
                self.focused_tab_title.get_or_insert(ColorClass::new(unset, unset, unset, unset))
            }
            other => {
                problems.push(Problem::Error(format!("unknown color class {other}")));
                return;
            }
        };
        target.border = border.unwrap_or(Color::FALLBACK);
        target.background = background.unwrap_or(Color::FALLBACK);
        target.text = text.unwrap_or(Color::FALLBACK);
        if let Some(indicator) = indicator {
            target.indicator = indicator;
        }
        target.child_border = child_border.unwrap_or(target.background);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_i3() {
        assert_eq!(Color::parse("#285577"), Some(Color::rgb(0x28, 0x55, 0x77)));
        assert_eq!(Color::parse("#FF000080"), Some(Color { red: 255, green: 0, blue: 0, alpha: 0x80 }));
        // i3 only checks the length and the '#'; non-hex characters read as 0.
        assert_eq!(Color::parse("#12zz56"), Some(Color::rgb(0x12, 0, 0x56)));
        assert_eq!(Color::parse("#fff"), None);
        assert_eq!(Color::parse("285577"), None);
        assert_eq!(Color::parse("red"), None);
    }

    #[test]
    fn formats_as_hex() {
        assert_eq!(Color::rgb(0x28, 0x55, 0x77).to_string(), "#285577");
        assert_eq!(format!("{:?}", Color { red: 1, green: 2, blue: 3, alpha: 4 }), "#01020304");
    }

    #[test]
    fn client_color_line() {
        let mut colors = ClientColors::default();
        let mut problems = Vec::new();
        colors.set("client.focused", [Some("#111111"), Some("#222222"), Some("#333333"), None, None], &mut problems);
        assert!(problems.is_empty());
        assert_eq!(colors.focused.border, Color::rgb(0x11, 0x11, 0x11));
        assert_eq!(colors.focused.child_border, Color::rgb(0x22, 0x22, 0x22));
        assert_eq!(colors.focused.indicator, ClientColors::default().focused.indicator);

        colors.set("client.urgent", [Some("#111111"), Some("bad"), Some("#333333"), None, None], &mut problems);
        assert!(matches!(&problems[..], [Problem::Error(_)]));
        assert_eq!(colors.urgent.background, Color::FALLBACK);
    }
}
