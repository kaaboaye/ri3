//! Where everything goes in the panel, and what is at a point of it, without drawing. All sizes come from the font's.

use super::view::{Part, Row, Tail, percent};

/// The line around the panel, and the accent at the edge of a chosen row.
pub const BORDER: i32 = 1;
pub const EDGE: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Normal,
    Bold,
    /// Details, headings, values.
    Small,
}

pub trait Measure {
    fn width(&self, text: &str, style: Style) -> i32;
}

/// A horizontal stretch of a row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Span {
    pub x: i32,
    pub width: i32,
}

impl Span {
    fn has(self, x: i32) -> bool {
        x >= self.x && x < self.x + self.width
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacedRow {
    pub y: i32,
    pub height: i32,
    pub icon: Option<i32>,
    pub name: Span,
    pub detail: Span,
    /// One per [`Tail`] or button.
    pub tail: Vec<Span>,
    pub slider: Option<Span>,
    /// The slider's value, right-aligned in it.
    pub value: Span,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layout {
    pub width: i32,
    /// Of all rows; what is on the screen may be lower.
    pub height: i32,
    pub icon_size: i32,
    pub rows: Vec<PlacedRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// The row itself.
    Row,
    Icon,
    /// What stands at its right, or a button.
    Tail(usize),
    Slider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub spot: Spot,
}

/// A switch's width and height for this line height.
pub fn switch_size(line: i32) -> (i32, i32) {
    let height = (line * 8 / 9).max(8);
    (height * 15 / 8, height)
}

pub fn layout(rows: &[Row], line: i32, measure: &dyn Measure) -> Layout {
    let (pad, gap) = (line * 2 / 3, line / 2);
    let icon_size = (line - 2).max(8);
    let width = line * 26;
    let inner_right = width - BORDER - pad;
    let slider_width = line * 7;
    let value_width = [percent(1.0).as_str(), "muted"].iter().map(|t| measure.width(t, Style::Small)).max().unwrap_or(0) + gap / 2;
    let mut y = BORDER;
    let mut placed = Vec::with_capacity(rows.len());
    for row in rows {
        let mut place = PlacedRow { y, ..PlacedRow::default() };
        // Places what stands at the right, from the right; returns where the rest of the row ends.
        let tails = |tail: &[Tail], mut right: i32, spans: &mut Vec<Span>| {
            for part in tail.iter().rev() {
                let width = match part {
                    Tail::Text(text) => measure.width(text, Style::Small),
                    Tail::Switch(..) => switch_size(line).0,
                    // Its text, 5 pixels beside it, and an arrow.
                    Tail::Chip(text, _) => measure.width(text, Style::Small).min(line * 7) + 10 + icon_size,
                    Tail::Button { text, strong, .. } => {
                        measure.width(text, if *strong { Style::Bold } else { Style::Normal }) + line
                    }
                    Tail::Icon(..) => icon_size,
                    Tail::Arrow(_) => icon_size,
                };
                right -= width;
                spans.insert(0, Span { x: right, width });
                right -= gap;
            }
            right
        };
        match &row.part {
            Part::Line => place.height = line / 3 + 1,
            Part::Heading { text, tail, .. } => {
                place.height = line + 6;
                let right = tails(tail, inner_right, &mut place.tail);
                place.name = Span { x: BORDER + pad, width: measure.width(text, Style::Small) };
                let x = place.name.x + place.name.width + gap;
                place.detail = Span { x, width: (right - x).max(0) };
            }
            Part::Item(item) => {
                place.height = line + 10;
                let mut right = inner_right;
                if item.slider.is_some() {
                    place.value = Span { x: right - value_width, width: value_width };
                    right -= value_width + gap / 2;
                    place.slider = Some(Span { x: right - slider_width, width: slider_width });
                    right -= slider_width + gap;
                }
                right = tails(&item.tail, right, &mut place.tail);
                let mut x = BORDER + pad + i32::from(item.indent) * (icon_size + gap);
                if item.icon.is_some() {
                    place.icon = Some(x);
                    x += icon_size + gap;
                }
                let style = if item.chosen { Style::Bold } else { Style::Normal };
                place.name = Span { x, width: measure.width(&item.name, style).min((right - x).max(0)) };
                let x = place.name.x + place.name.width + gap / 2;
                let detail = if item.detail.is_empty() { 0 } else { measure.width(&item.detail, Style::Small) };
                place.detail = Span { x, width: detail.min((right - x).max(0)) };
            }
            Part::Text(_) => {
                place.height = line + 6;
                let x = BORDER + pad + icon_size + gap;
                place.name = Span { x, width: inner_right - x };
            }
            Part::Buttons(buttons) => {
                let boxed = buttons.iter().all(|b| b.icon.is_none());
                place.height = line + 14;
                let (left, right, between) =
                    if boxed { (BORDER + pad, inner_right, gap) } else { (BORDER, width - BORDER, 0) };
                let count = buttons.len().max(1) as i32;
                let each = (right - left - between * (count - 1)) / count;
                place.tail = (0..count).map(|i| Span { x: left + i * (each + between), width: each }).collect();
                // What is left over by the division.
                if let Some(last) = place.tail.last_mut() {
                    last.width = right - last.x;
                }
            }
            Part::Field { tail, .. } => {
                place.height = line + 12;
                let right = tails(tail, inner_right, &mut place.tail);
                let x = BORDER + pad + icon_size + gap;
                place.name = Span { x, width: (right - x).max(0) };
            }
        }
        y += place.height;
        placed.push(place);
    }
    Layout { width, height: y + BORDER, icon_size, rows: placed }
}

impl Layout {
    /// What is at a point, in the coordinates of the unscrolled panel.
    pub fn hit(&self, rows: &[Row], x: i32, y: i32) -> Option<Hit> {
        let row = self.rows.iter().position(|r| y >= r.y && y < r.y + r.height)?;
        if x < 0 || x >= self.width {
            return None;
        }
        let place = &self.rows[row];
        // A little more than what is seen, as it is small.
        let wide = |span: Span| Span { x: span.x - 4, width: span.width + 8 };
        if let Some(slider) = place.slider
            && wide(slider).has(x)
        {
            return Some(Hit { row, spot: Spot::Slider });
        }
        let buttons = matches!(rows.get(row).map(|r| &r.part), Some(Part::Buttons(_)));
        if let Some(i) = place.tail.iter().position(|&span| if buttons { span.has(x) } else { wide(span).has(x) }) {
            return Some(Hit { row, spot: Spot::Tail(i) });
        }
        if place.icon.is_some_and(|icon| wide(Span { x: icon, width: self.icon_size }).has(x)) {
            return Some(Hit { row, spot: Spot::Icon });
        }
        Some(Hit { row, spot: Spot::Row })
    }

    /// The volume a point on the slider of `row` means.
    pub fn volume_at(&self, row: usize, x: f64) -> Option<f32> {
        let slider = self.rows.get(row)?.slider?;
        let volume = (x - f64::from(slider.x)) / f64::from(slider.width.max(1));
        // Whole percents.
        Some(((volume * 100.0).round() / 100.0).clamp(0.0, 1.0) as f32)
    }

    pub fn clamp_scroll(&self, scroll: i32, height: i32) -> i32 {
        scroll.clamp(0, (self.height - height).max(0))
    }

    /// `scroll` changed so that `row` is visible in a panel `height` high.
    pub fn scroll_to(&self, row: usize, height: i32, scroll: i32) -> i32 {
        let Some(row) = self.rows.get(row) else { return scroll };
        self.clamp_scroll(scroll.clamp(row.y + row.height + BORDER - height, (row.y - BORDER).max(row.y + row.height + BORDER - height)), height)
    }
}

/// What the keyboard can be on: a row, or one of its buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stop {
    pub row: usize,
    pub button: Option<usize>,
}

/// Everything the keyboard goes through, from top to bottom.
pub fn stops(rows: &[Row]) -> Vec<Stop> {
    let of_row = |(row, r): (usize, &Row)| match &r.part {
        Part::Buttons(buttons) => (0..buttons.len()).map(|i| Stop { row, button: Some(i) }).collect(),
        Part::Item(item) if item.action.is_some() || item.toggle.is_some() || item.slider.is_some() => vec![Stop { row, button: None }],
        Part::Heading { action: Some(_), .. } => vec![Stop { row, button: None }],
        _ => Vec::new(),
    };
    rows.iter().enumerate().flat_map(of_row).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Up,
    Down,
    Left,
    Right,
}

/// Where the keyboard goes from `from`. Up and down go around; the buttons of a row are one step up or down.
pub fn step(rows: &[Row], from: Option<Stop>, way: Way) -> Option<Stop> {
    let stops = stops(rows);
    let Some(from) = from.filter(|f| stops.contains(f)) else {
        return if way == Way::Up { stops.last().copied() } else { stops.first().copied() };
    };
    let at = stops.iter().position(|s| *s == from)?;
    match way {
        Way::Left => stops[..at].last().filter(|s| s.row == from.row).copied().or(Some(from)),
        Way::Right => stops.get(at + 1).filter(|s| s.row == from.row).copied().or(Some(from)),
        Way::Down => stops[at..].iter().find(|s| s.row != from.row).or(stops.first()).copied(),
        Way::Up => {
            let row = stops[..at].iter().rev().find(|s| s.row != from.row).or(stops.last())?.row;
            stops.iter().find(|s| s.row == row).copied()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::icons::Icon;
    use super::super::view::{Action, Button, Item, Section, Slider};
    use super::*;

    /// Every character 7 wide, bold 8, small 6.
    struct Mono;

    impl Measure for Mono {
        fn width(&self, text: &str, style: Style) -> i32 {
            text.chars().count() as i32 * match style {
                Style::Normal => 7,
                Style::Bold => 8,
                Style::Small => 6,
            }
        }
    }

    fn row(key: &str, part: Part) -> Row {
        Row { key: key.into(), part }
    }

    fn device(name: &str) -> Row {
        row(name, Part::Item(Item {
            icon: Some(Icon::Speaker),
            name: name.into(),
            slider: Some(Slider { id: 1, volume: 0.5, muted: false, hot: true }),
            action: Some(Action::Submit),
            ..Item::default()
        }))
    }

    fn buttons(names: &[&str]) -> Row {
        let button = |name: &&str| Button { key: name.to_string(), icon: None, text: name.to_string(), on: false, strong: false, action: Action::Submit };
        row("buttons", Part::Buttons(names.iter().map(button).collect()))
    }

    #[test]
    fn places_a_device() {
        let rows = [row("h", Part::Heading { text: "Output".into(), note: String::new(), warn: false, tail: vec![Tail::Arrow(false)], action: None, toggle: None }), device("LG")];
        let l = layout(&rows, 18, &Mono);
        assert_eq!((l.width, l.height, l.icon_size), (468, 1 + 24 + 28 + 1, 16));
        let place = &l.rows[1];
        assert_eq!((place.y, place.height, place.icon), (25, 28, Some(13)));
        // "muted" is the widest value.
        assert_eq!(place.value, Span { x: 468 - 13 - 34, width: 34 });
        let slider = place.slider.unwrap();
        assert_eq!(slider, Span { x: 421 - 4 - 126, width: 126 });
        assert_eq!(l.volume_at(1, f64::from(slider.x + 63)), Some(0.5));
        assert_eq!((l.volume_at(1, 0.0), l.volume_at(1, 999.0), l.volume_at(0, 300.0)), (Some(0.0), Some(1.0), None));
        let spot = |x, y| l.hit(&rows, x, y).map(|h| (h.row, h.spot));
        assert_eq!(spot(300, 30), Some((1, Spot::Slider)));
        assert_eq!(spot(14, 30), Some((1, Spot::Icon)));
        assert_eq!(spot(100, 30), Some((1, Spot::Row)));
        assert_eq!(spot(450, 5), Some((0, Spot::Tail(0))));
        assert_eq!((spot(500, 30), spot(100, 54)), (None, None));
    }

    #[test]
    fn long_names_leave_room_for_what_is_right_of_them() {
        let mut long = device(&"x".repeat(100));
        if let Part::Item(item) = &mut long.part {
            item.detail = "detail".into();
            item.tail = vec![Tail::Chip("default".into(), Action::Fold(Section::Wifi))];
        }
        let l = layout(&[long], 18, &Mono);
        let place = &l.rows[0];
        assert!(place.name.x + place.name.width <= place.tail[0].x);
        assert!(place.tail[0].x + place.tail[0].width < place.slider.unwrap().x);
        assert_eq!(place.detail.width, 0);
    }

    #[test]
    fn buttons_fill_the_width() {
        let rows = [buttons(&["a", "b", "c"])];
        let l = layout(&rows, 18, &Mono);
        let tail = &l.rows[0].tail;
        assert_eq!((tail[0].x, tail[2].x + tail[2].width), (13, 455));
        assert_eq!(l.hit(&rows, 200, 10).map(|h| h.spot), Some(Spot::Tail(1)));
    }

    #[test]
    fn the_keyboard_goes_around() {
        let rows = [row("l", Part::Line), device("a"), row("t", Part::Text("t".into())), device("b"), buttons(&["x", "y", "z"])];
        let at = |row, button| Some(Stop { row, button });
        assert_eq!(step(&rows, None, Way::Down), at(1, None));
        assert_eq!(step(&rows, None, Way::Up), at(4, Some(2)));
        assert_eq!(step(&rows, at(1, None), Way::Down), at(3, None));
        assert_eq!(step(&rows, at(3, None), Way::Down), at(4, Some(0)));
        assert_eq!(step(&rows, at(4, Some(0)), Way::Right), at(4, Some(1)));
        assert_eq!(step(&rows, at(4, Some(2)), Way::Right), at(4, Some(2)));
        assert_eq!(step(&rows, at(4, Some(1)), Way::Left), at(4, Some(0)));
        assert_eq!(step(&rows, at(4, Some(1)), Way::Down), at(1, None));
        assert_eq!(step(&rows, at(4, Some(1)), Way::Up), at(3, None));
        assert_eq!(step(&rows, at(1, None), Way::Up), at(4, Some(0)));
        // A row that is gone.
        assert_eq!(step(&rows, at(9, None), Way::Down), at(1, None));
        assert_eq!(step(&[], None, Way::Down), None);
    }

    #[test]
    fn scrolls_on_low_screens() {
        let rows: Vec<Row> = (0..10).map(|i| device(&i.to_string())).collect();
        let l = layout(&rows, 18, &Mono);
        assert_eq!(l.height, 282);
        assert_eq!(l.clamp_scroll(999, 100), 182);
        assert_eq!(l.scroll_to(9, 100, 0), 182);
        assert_eq!(l.scroll_to(0, 100, 182), 0);
        assert_eq!(l.scroll_to(3, 300, 0), 0);
    }
}
