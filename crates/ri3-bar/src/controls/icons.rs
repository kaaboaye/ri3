//! The symbols of the controls: line drawings on a 16 by 16 grid, in the color of the text beside them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pangocairo::cairo::ImageSurface;
use ri3_bar::paint::Rgba;
use ri3_icons::Image;

use crate::draw;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    Speaker,
    SpeakerLow,
    SpeakerMuted,
    Headphones,
    HeadphonesMuted,
    Monitor,
    Digital,
    Microphone,
    MicrophoneMuted,
    Webcam,
    LineIn,
    Ethernet,
    /// With so many of its four bars.
    Wifi(u8),
    WifiOff,
    Bluetooth,
    BluetoothOff,
    Keyboard,
    Mouse,
    Controller,
    Phone,
    Tailscale,
    NightLight,
    Awake,
    Lock,
    Power,
    Right,
    Down,
    Check(bool),
    /// A checkbox that is half on.
    CheckMixed,
    Radio(bool),
    Warning,
}

const SPEAKER: &str = r#"<path d="M2 6h2.5L8 3v10L4.5 10H2z" fill="C"/>"#;
const HEADPHONES: &str = r#"<path d="M2.8 10V8a5.2 5.2 0 0 1 10.4 0v2"/><path d="M2 9h3v5H2zM11 9h3v5h-3z" fill="C" stroke="none"/>"#;
const MICROPHONE: &str = r#"<path d="M6 2h4v7H6z" fill="C"/><path d="M3.3 7.500a4.7 4.7 0 0 0 9.4 0M8 12.200v2.3"/>"#;
const SLASH: &str = r#"<path d="M1.8 1.800l12.4 12.4"/>"#;
const BLUETOOTH: &str = r#"<path d="M4.3 4.900l7.2 6L8 14V2l3.5 3.1-7.2 6"/>"#;

impl Icon {
    /// The drawing, with `C` for the color.
    fn shapes(self) -> String {
        let wifi = |bars: u8| {
            // The dot, the inner and the outer arc light up one after another.
            let opacity = |needed: u8| if bars >= needed { "1" } else { ".35" };
            format!(
                r#"<path d="M1.3 6.200a9.6 9.6 0 0 1 13.4 0" opacity="{}"/><path d="M4 9.100a5.7 5.7 0 0 1 8 0" opacity="{}"/><path d="M6.6 11h2.800v2.600H6.600z" fill="C" stroke="none"/>"#,
                opacity(4),
                opacity(2)
            )
        };
        match self {
            Icon::Speaker => format!(r#"{SPEAKER}<path d="M10.3 5.600a3.4 3.4 0 0 1 0 4.800M12.3 3.600a6.2 6.2 0 0 1 0 8.8"/>"#),
            Icon::SpeakerLow => format!(r#"{SPEAKER}<path d="M10.3 5.600a3.4 3.4 0 0 1 0 4.8"/>"#),
            Icon::SpeakerMuted => format!(r#"{SPEAKER}<path d="M10.5 6l4 4M14.5 6l-4 4"/>"#),
            Icon::Headphones => HEADPHONES.into(),
            Icon::HeadphonesMuted => format!("{HEADPHONES}{SLASH}"),
            Icon::Monitor => r#"<path d="M1.8 2.800h12.400v8H1.800zM5 13.500h6M8 11v2.5"/>"#.into(),
            Icon::Digital => r#"<path d="M2.8 2.800h10.400v10.400H2.800z"/><path d="M6.5 6.500h3v3h-3z" fill="C" stroke="none"/>"#.into(),
            Icon::Microphone => MICROPHONE.into(),
            Icon::MicrophoneMuted => format!("{MICROPHONE}{SLASH}"),
            Icon::Webcam => r#"<circle cx="8" cy="6.5" r="4.5"/><circle cx="8" cy="6.5" r="1.5" fill="C" stroke="none"/><path d="M4.5 14h7"/>"#.into(),
            Icon::LineIn => r#"<path d="M8 1.500v3M5.8 4.500h4.400v6H5.800zM8 10.500v4"/>"#.into(),
            Icon::Ethernet => r#"<path d="M5.5 1.800h5v4h-5zM1.8 10.800h4v3.400h-4zM10.2 10.800h4v3.400h-4zM8 5.800v2.600M3.8 10.800V8.400h8.400v2.4"/>"#.into(),
            Icon::Wifi(bars) => wifi(bars),
            Icon::WifiOff => format!("{}{SLASH}", wifi(4)),
            Icon::Bluetooth => BLUETOOTH.into(),
            Icon::BluetoothOff => format!("{BLUETOOTH}{SLASH}"),
            Icon::Keyboard => r#"<path d="M1.8 4.300h12.400v7.400H1.800zM4 7h1M7.5 7h1M11 7h1M5 9.500h6"/>"#.into(),
            Icon::Mouse => r#"<path d="M4.8 5a3.2 3.2 0 0 1 6.4 0v6a3.2 3.2 0 0 1-6.4 0zM8 4v3"/>"#.into(),
            Icon::Controller => r#"<path d="M4.5 4.800h7a3.2 3.2 0 0 1 3 3.200l-.3 3.200a1.8 1.8 0 0 1-3.2.600L10 10.500H6l-1 1.300a1.8 1.8 0 0 1-3.2-.600L1.5 8a3.2 3.2 0 0 1 3-3.200zM4 7.700h2.400M5.2 6.500v2.400M10.5 7.700h1"/>"#.into(),
            Icon::Phone => r#"<path d="M4.3 1.800h7.400v12.400H4.300zM7 12h2"/>"#.into(),
            Icon::Tailscale => r#"<g stroke="none" fill="C"><path d="M2 2h3v3H2zM6.5 2h3v3h-3zM11 2h3v3h-3zM2 11h3v3H2zM11 11h3v3h-3z" opacity=".4"/><path d="M2 6.500h3v3H2zM6.5 6.500h3v3h-3zM11 6.500h3v3h-3zM6.5 11h3v3h-3z"/></g>"#.into(),
            Icon::NightLight => r#"<path d="M13.2 9.800A5.7 5.7 0 1 1 6.2 2.800a4.6 4.6 0 0 0 7 7z"/>"#.into(),
            Icon::Awake => r#"<path d="M2.5 6H11v4.500a3 3 0 0 1-3 3H5.500a3 3 0 0 1-3-3zM11 7h1.500a1.7 1.7 0 0 1 0 3.500H11M5 1.800v2M8.5 1.800v2"/>"#.into(),
            Icon::Lock => r#"<path d="M3.3 7h9.400v6.700H3.300zM5.3 7V4.800a2.7 2.7 0 0 1 5.4 0V7"/>"#.into(),
            Icon::Power => r#"<path d="M8 1.800v6M4.7 4a5.3 5.3 0 1 0 6.6 0"/>"#.into(),
            Icon::Right => r#"<path d="M6 3.500L10.5 8 6 12.5"/>"#.into(),
            Icon::Down => r#"<path d="M3.5 6L8 10.5 12.5 6"/>"#.into(),
            Icon::Check(on) => check(if on { r#"<path d="M4.3 8.200l2.6 2.6 4.8-5.3"/>"# } else { "" }),
            Icon::CheckMixed => check(r#"<path d="M5 8h6"/>"#),
            Icon::Radio(on) => {
                let dot = if on { r#"<circle cx="8" cy="8" r="2.8" fill="C" stroke="none"/>"# } else { "" };
                format!(r#"<circle cx="8" cy="8" r="5.5"/>{dot}"#)
            }
            Icon::Warning => r#"<path d="M8 2l6.5 11.500h-13zM8 6.500v3.500M8 11.300v1"/>"#.into(),
        }
    }
}

fn check(mark: &str) -> String {
    format!(r#"<path d="M2.3 2.300h11.400v11.400H2.300z"/>{mark}"#)
}

type Drawn = HashMap<(Icon, u32, [u8; 3]), Option<Rc<ImageSurface>>>;

/// Symbols in the sizes and colors they were needed in.
#[derive(Default)]
pub struct IconCache(RefCell<Drawn>);

impl IconCache {
    /// The icon `pixels` high.
    pub fn get(&self, icon: Icon, pixels: u32, color: Rgba) -> Option<Rc<ImageSurface>> {
        let [r, g, b] = color.bytes();
        let draw = || {
            let shapes = icon.shapes().replace("\"C\"", &format!("\"#{r:02x}{g:02x}{b:02x}\""));
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#{r:02x}{g:02x}{b:02x}" stroke-width="1.5">{shapes}</svg>"##
            );
            Image::from_svg(svg.as_bytes(), pixels).and_then(draw::icon_surface).map(Rc::new)
        };
        self.0.borrow_mut().entry((icon, pixels, [r, g, b])).or_insert_with(draw).clone()
    }

    /// Forgets all of them: another scale or other colors.
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_of_them_can_be_drawn() {
        use Icon::*;
        let icons = [
            Speaker, SpeakerLow, SpeakerMuted, Headphones, HeadphonesMuted, Monitor, Digital, Microphone, MicrophoneMuted, Webcam,
            LineIn, Ethernet, Wifi(0), Wifi(4), WifiOff, Bluetooth, BluetoothOff, Keyboard, Mouse, Controller, Phone, Tailscale,
            NightLight, Awake, Lock, Power, Right, Down, Check(true), Check(false), CheckMixed, Radio(true), Radio(false), Warning,
        ];
        let cache = IconCache::default();
        for icon in icons {
            let surface = cache.get(icon, 24, Rgba::parse("#f91880"));
            assert_eq!(surface.map(|s| (s.width(), s.height())), Some((24, 24)), "{icon:?}");
        }
    }
}
