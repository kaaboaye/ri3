//! Where the message and the buttons go, in logical pixels.

const MSG_PADDING: i32 = 8;
const BTN_PADDING: i32 = 3;
const BTN_BORDER: i32 = 3;
const BTN_GAP: i32 = 20;
const CLOSE_BTN_GAP: i32 = 15;
pub const BAR_BORDER: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let inside = |v: f64, start: i32, size: i32| v >= f64::from(start) && v < f64::from(start + size);
        inside(x, self.x, self.width) && inside(y, self.y, self.height)
    }

    /// The button inside its border.
    pub fn background(&self) -> Rect {
        let b = BTN_BORDER;
        Rect { x: self.x + b, y: self.y + b, width: self.width - 2 * b, height: self.height - 2 * b }
    }

    /// Where the label starts.
    pub fn label(&self) -> (i32, i32) {
        (self.x + BTN_BORDER + BTN_PADDING, self.y + BTN_BORDER + BTN_PADDING)
    }
}

pub fn bar_height(font_height: i32) -> i32 {
    font_height + 2 * MSG_PADDING + BAR_BORDER
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub message: (i32, i32),
    /// What the buttons leave of the bar for the message.
    pub message_width: i32,
    pub close: Rect,
    /// In the order of the command line, right to left.
    pub buttons: Vec<Rect>,
}

/// Lays out a bar `width` pixels wide whose labels have the given widths. Unlike i3 the message ends where the
/// buttons start, instead of running below them.
pub fn layout(width: i32, font_height: i32, close_label: i32, labels: &[i32]) -> Layout {
    let button = |right: i32, label: i32| {
        let width = label + 2 * BTN_PADDING + 2 * BTN_BORDER;
        Rect {
            x: right - width,
            y: MSG_PADDING - BTN_PADDING - BTN_BORDER,
            width,
            height: font_height + 2 * BTN_PADDING + 2 * BTN_BORDER,
        }
    };
    let close = button(width - (MSG_PADDING - BTN_BORDER - BTN_PADDING), close_label);
    let mut right = close.x - CLOSE_BTN_GAP;
    let mut buttons = Vec::new();
    for &label in labels {
        let rect = button(right - BTN_GAP, label);
        right = rect.x;
        buttons.push(rect);
    }
    Layout { message: (MSG_PADDING, MSG_PADDING), message_width: (right - 2 * MSG_PADDING).max(0), close, buttons }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_buttons_like_i3() {
        assert_eq!(bar_height(15), 33);
        let l = layout(1000, 15, 7, &[60, 40]);
        assert_eq!(l.close, Rect { x: 979, y: 2, width: 19, height: 27 });
        assert_eq!(l.buttons[0], Rect { x: 979 - 15 - 20 - 72, y: 2, width: 72, height: 27 });
        assert_eq!(l.buttons[1].x, l.buttons[0].x - 20 - 52);
        assert_eq!(l.close.background(), Rect { x: 982, y: 5, width: 13, height: 21 });
        assert_eq!(l.close.label(), (985, 8));
        assert_eq!(l.message_width, l.buttons[1].x - 16);
    }

    #[test]
    fn hits() {
        let l = layout(1000, 15, 7, &[60]);
        assert!(l.close.contains(979.0, 2.0) && l.close.contains(997.9, 28.9));
        assert!(!l.close.contains(978.9, 10.0) && !l.close.contains(998.0, 10.0) && !l.close.contains(985.0, 29.0));
    }

    #[test]
    fn narrow_bars_have_no_room_for_the_message() {
        assert_eq!(layout(100, 15, 7, &[200]).message_width, 0);
    }
}
