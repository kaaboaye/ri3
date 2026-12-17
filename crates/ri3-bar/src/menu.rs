//! Where everything goes in a tray menu, and moving through it with the keyboard, without drawing.

use crate::layout::Measure;
use crate::tray::dbusmenu::Entry;

/// The line around a menu.
pub const BORDER: i32 = 1;
/// Space left and right of an entry.
const PADDING: i32 = 8;
/// Space above and below a label.
pub const LABEL_VOFF: i32 = 4;
/// Space between the tick, the icon, the label and the submenu arrow.
const GAP: i32 = 6;
const SEPARATOR_HEIGHT: i32 = 7;
/// Labels are cut off there (a song title, for instance).
const MAX_LABEL_WIDTH: i32 = 480;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub y: i32,
    pub height: i32,
}

/// The layout of one menu, in the coordinates of its popup when nothing is scrolled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuLayout {
    pub width: i32,
    pub height: i32,
    /// One per entry.
    pub rows: Vec<Row>,
    /// Left edges of the columns; ticks, icons and arrows are squares of `icon_size`.
    pub tick_x: i32,
    pub icon_x: i32,
    pub label_x: i32,
    pub label_width: i32,
    pub arrow_x: i32,
    pub icon_size: i32,
}

pub fn layout(entries: &[Entry], font_height: i32, measure: &dyn Measure) -> MenuLayout {
    let column = |used: bool| if used { font_height + GAP } else { 0 };
    let tick_x = BORDER + PADDING;
    let icon_x = tick_x + column(entries.iter().any(|e| e.toggle.is_some()));
    let label_x = icon_x + column(entries.iter().any(|e| e.icon.is_some()));
    let labels = entries.iter().map(|e| measure.text_width(&e.label, false));
    let label_width = labels.max().unwrap_or(0).min(MAX_LABEL_WIDTH);
    let arrow = column(entries.iter().any(|e| e.submenu));
    let mut y = BORDER;
    let rows = entries
        .iter()
        .map(|e| {
            let height = if e.separator { SEPARATOR_HEIGHT } else { font_height + 2 * LABEL_VOFF };
            let row = Row { y, height };
            y += height;
            row
        })
        .collect();
    MenuLayout {
        width: label_x + label_width + arrow + PADDING + BORDER,
        height: y + BORDER,
        rows,
        tick_x,
        icon_x,
        label_x,
        label_width,
        arrow_x: label_x + label_width + GAP,
        icon_size: font_height,
    }
}

impl MenuLayout {
    /// The entry at `y`.
    pub fn row_at(&self, y: i32) -> Option<usize> {
        self.rows.iter().position(|r| y >= r.y && y < r.y + r.height)
    }

    /// `scroll` changed so that `row` is visible in a popup `height` high, if the menu is longer than that.
    pub fn scroll_to(&self, row: usize, height: i32, scroll: i32) -> i32 {
        let Some(row) = self.rows.get(row) else { return scroll };
        let margin = self.more_height();
        self.clamp_scroll(scroll.min(row.y - margin).max(row.y + row.height + margin - height), height)
    }

    /// The height of the arrows that show that there are more entries above or below.
    pub fn more_height(&self) -> i32 {
        self.icon_size * 3 / 4
    }

    pub fn clamp_scroll(&self, scroll: i32, height: i32) -> i32 {
        scroll.clamp(0, (self.height - height).max(0))
    }
}

/// The next entry that can be chosen after `from` (before it, going backwards), around the ends. Starts at an
/// end without `from`.
pub fn step(entries: &[Entry], from: Option<usize>, forward: bool) -> Option<usize> {
    let count = entries.len();
    let start = match (from, forward) {
        (Some(i), true) => i + 1,
        (Some(i), false) => i + count - 1,
        (None, true) => 0,
        (None, false) => count.saturating_sub(1),
    };
    (0..count).map(|n| if forward { start + n } else { start + count - n } % count).find(|&i| entries[i].selectable())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray::dbusmenu::{Tick, Toggle};

    struct Mono;
    impl Measure for Mono {
        fn text_width(&self, text: &str, _: bool) -> i32 {
            text.chars().count() as i32 * 10
        }
    }

    fn entry(label: &str) -> Entry {
        Entry { label: label.into(), enabled: true, ..Entry::default() }
    }

    fn separator() -> Entry {
        Entry { separator: true, enabled: true, ..Entry::default() }
    }

    #[test]
    fn columns_only_where_needed() {
        let plain = layout(&[entry("abc"), separator(), entry("a")], 16, &Mono);
        assert_eq!((plain.label_x, plain.label_width, plain.width), (9, 30, 48));
        assert_eq!(plain.rows, [Row { y: 1, height: 24 }, Row { y: 25, height: 7 }, Row { y: 32, height: 24 }]);
        assert_eq!(plain.height, 57);
        assert_eq!((plain.row_at(0), plain.row_at(1), plain.row_at(31), plain.row_at(56)), (None, Some(0), Some(1), None));

        let full = layout(
            &[Entry { toggle: Some(Toggle::Check(Tick::On)), ..entry("abc") }, Entry { submenu: true, ..entry("a") }],
            16,
            &Mono,
        );
        assert_eq!((full.tick_x, full.icon_x, full.label_x, full.arrow_x, full.width), (9, 31, 31, 67, 92));
        assert_eq!(layout(&[entry(&"x".repeat(1000))], 16, &Mono).label_width, MAX_LABEL_WIDTH);
    }

    #[test]
    fn keyboard_steps_skip_what_cannot_be_chosen() {
        let disabled = Entry { enabled: false, ..entry("off") };
        let entries = [disabled.clone(), entry("a"), separator(), entry("b"), disabled.clone()];
        assert_eq!(step(&entries, None, true), Some(1));
        assert_eq!(step(&entries, Some(1), true), Some(3));
        assert_eq!(step(&entries, Some(3), true), Some(1));
        assert_eq!(step(&entries, Some(1), false), Some(3));
        assert_eq!(step(&entries, None, false), Some(3));
        assert_eq!(step(&[disabled], Some(0), true), None);
        assert_eq!(step(&[], None, true), None);
        assert_eq!(step(&[], None, false), None);
    }

    #[test]
    fn scrolls_long_menus() {
        let entries: Vec<Entry> = (0..10).map(|_| entry("x")).collect();
        let l = layout(&entries, 16, &Mono);
        assert_eq!(l.height, 242);
        assert_eq!(l.scroll_to(0, 100, 50), 0);
        assert_eq!(l.scroll_to(9, 100, 0), 142);
        assert_eq!(l.scroll_to(5, 100, 80), 80);
        assert_eq!(l.scroll_to(5, 100, 0), 121 + 24 + 12 - 100, "not under the arrow below");
        assert_eq!(l.scroll_to(5, 100, 142), 121 - 12, "nor the one above");
        assert_eq!(l.scroll_to(5, 10, 0), 121 + 24 + 12 - 10, "in a popup lower than an entry");
        assert_eq!(l.scroll_to(9, 242, 0), 0);
        assert_eq!(l.clamp_scroll(500, 100), 142);
    }
}
