//! Picking a color of the screen: the pointer gets a magnifying glass, a click or Enter takes the pixel in its middle,
//! arrows move by one.

use ri3_tree::Rect;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use smithay::input::keyboard::Keysym;
use smithay::utils::{Logical, Point, Transform};

use crate::backend::Screenshot;
use crate::prompt::Action;
use crate::prompt::draw::{Canvas, WHITE};
use crate::text::TextBuffer;

/// Pixels in a row of the magnifying glass; the one in the middle counts.
pub const PIXELS: i32 = 13;
/// How large it shows one, in logical pixels.
const CELL: i32 = 10;
/// Its distance from the pointer.
const DISTANCE: i32 = 24;

pub struct ColorPicker {
    app: String,
    at: Point<f64, Logical>,
    /// What is around the pointer, `PIXELS` in both directions.
    around: Option<Screenshot>,
}

impl ColorPicker {
    pub fn new(app: &str, at: Point<f64, Logical>) -> ColorPicker {
        ColorPicker { app: app.to_string(), at, around: None }
    }

    /// The pointer is here now. Returns whether it was elsewhere.
    pub fn move_to(&mut self, at: Point<f64, Logical>) -> bool {
        std::mem::replace(&mut self.at, at) != at
    }

    /// This is around the pointer now. Returns whether it looks different.
    pub fn show(&mut self, around: Option<Screenshot>) -> bool {
        let pixels = |shot: &Option<Screenshot>| shot.as_ref().map(|s| s.rgba.clone());
        let changed = pixels(&self.around) != pixels(&around);
        self.around = around;
        changed
    }

    /// The color at the pointer, as `rrggbb`.
    pub fn shown(&self) -> Option<String> {
        self.around.as_ref().map(middle).map(|[r, g, b]| format!("{r:02x}{g:02x}{b:02x}"))
    }

    pub fn key(&self, key: Keysym) -> Action {
        match key {
            Keysym::Escape => Action::Cancel,
            Keysym::Return | Keysym::KP_Enter | Keysym::space => Action::Point(self.at),
            Keysym::Left => Action::Move(-1, 0),
            Keysym::Right => Action::Move(1, 0),
            Keysym::Up => Action::Move(0, -1),
            Keysym::Down => Action::Move(0, 1),
            _ => Action::None,
        }
    }

    pub fn draw(&self, canvas: &mut Canvas) {
        let Some(around) = &self.around else { return };
        let screen = canvas.output;
        let (x, y) = (self.at.x.floor() as i32, self.at.y.floor() as i32);
        if x < screen.x || x >= screen.x + screen.width || y < screen.y || y >= screen.y + screen.height {
            return;
        }
        let glass = PIXELS * CELL;
        let line = canvas.line_height() + 8;
        let lines = [format!("{}  for {}", hex(middle(around)), self.app), "click or Enter, Escape cancels".to_string()];
        let width = lines.iter().map(|text| canvas.text_width(text) + 16).max().unwrap_or(0).max(glass + 8);
        let height = glass + 8 + 2 * line;
        // Below and to the right of the pointer, unless the screen ends there.
        let beside = |at: i32, size: i32, start: i32, length: i32| {
            let after = at + DISTANCE;
            if after + size <= start + length - 4 { after } else { (at - DISTANCE - size).max(start + 4) }
        };
        let panel =
            Rect::new(beside(x, width, screen.x, screen.width), beside(y, height, screen.y, screen.height), width, height);
        let place = Rect::new(panel.x + (width - glass) / 2, panel.y + 4, glass, glass);
        for (i, text) in lines.iter().enumerate() {
            canvas.text(text, WHITE, Rect::new(panel.x + 8, place.y + glass + line * i as i32, width - 16, line));
        }
        let cell = Rect::new(place.x + glass / 2 - CELL / 2, place.y + glass / 2 - CELL / 2, CELL, CELL);
        canvas.outline(Rect::new(cell.x - 1, cell.y - 1, CELL + 2, CELL + 2), 1, [0.0, 0.0, 0.0, 1.0]);
        canvas.outline(Rect::new(cell.x - 2, cell.y - 2, CELL + 4, CELL + 4), 1, WHITE);
        canvas.behind();
        canvas.picture(enlarge(around, (f64::from(glass) * canvas.origin.scale).round() as i32), place);
        canvas.panel(panel);
    }
}

/// The color of the pixel in the middle.
pub fn middle(around: &Screenshot) -> [u8; 3] {
    let at = ((around.height / 2 * around.width + around.width / 2) * 4) as usize;
    around.rgba.get(at..at + 3).map_or([0; 3], |rgb| [rgb[0], rgb[1], rgb[2]])
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Every pixel as a square, `size` pixels in a row in all.
fn enlarge(around: &Screenshot, size: i32) -> TextBuffer {
    let size = size.max(1) as usize;
    let pixel = |i: usize, count: u32| i * count as usize / size;
    let mut argb = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let at = (pixel(y, around.height) * around.width as usize + pixel(x, around.width)) * 4;
            let rgb = &around.rgba[at..at + 3];
            argb.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 0xff]);
        }
    }
    let size = (size as i32, size as i32);
    let buffer = MemoryRenderBuffer::from_slice(&argb, Fourcc::Argb8888, size, 1, Transform::Normal, None);
    TextBuffer { buffer, size }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pixel_in_the_middle_counts() {
        let count = PIXELS as u32 * PIXELS as u32;
        let mut rgba = [[0, 0, 0, 255u8]].repeat(count as usize);
        rgba[(count / 2) as usize] = [1, 171, 205, 255];
        let around = Screenshot { width: PIXELS as u32, height: PIXELS as u32, rgba: rgba.concat() };
        assert_eq!(hex(middle(&around)), "#01ABCD");
        assert_eq!(enlarge(&around, 195).size, (195, 195));
    }
}
