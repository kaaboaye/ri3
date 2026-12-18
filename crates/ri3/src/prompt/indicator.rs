//! On-screen status pills shown while a RemoteDesktop or InputCapture session is active.
//!
//! Drawn directly by ri3 in the top-right corner of each monitor (excluded from screen casts and screenshots, hidden
//! behind the lock screen, and completely zero-cost when no session is active). Clicking the `[Stop]` button ends the
//! session immediately.

use std::collections::HashMap;

use ri3_tree::Rect;
use smithay::utils::{Logical, Point};

use crate::prompt::draw::{Canvas, WHITE, hit};

const RED: [f32; 4] = [0.75, 0.14, 0.14, 0.95];
const AMBER: [f32; 4] = [0.75, 0.45, 0.05, 0.95];
const STOP_BG: [f32; 4] = [0.12, 0.12, 0.12, 0.95];
const PILL_BORDER: [f32; 4] = [1.0, 1.0, 1.0, 0.4];

/// What clicking a pill's `[Stop]` button terminates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopTarget {
    RemoteDesktop(u64),
    InputCapture(u64),
}

/// One active session pill to render.
#[derive(Debug, Clone)]
pub struct Pill {
    pub label: String,
    pub urgent: bool,
    pub stop: StopTarget,
}

#[derive(Default)]
pub struct Indicator {
    /// Clickable `[Stop]` button rectangles per output (absolute logical coordinates).
    stop_targets: HashMap<String, Vec<(Rect, StopTarget)>>,
}

impl Indicator {
    pub fn clear(&mut self) {
        self.stop_targets.clear();
    }

    /// Returns the session to stop if `at` hits a pill's `[Stop]` button.
    pub fn hit_stop(&self, at: Point<f64, Logical>) -> Option<StopTarget> {
        self.stop_targets.values().find_map(|targets| hit(targets, at))
    }

    pub fn draw(&mut self, canvas: &mut Canvas, pills: &[Pill]) {
        if pills.is_empty() {
            self.stop_targets.remove(&canvas.name);
            return;
        }
        let screen = canvas.output;
        let line = canvas.line_height() + 8;
        let stop_text = "Stop";
        let stop_w = canvas.text_width(stop_text) + 16;
        let mut y = screen.y + 8;
        let mut targets = Vec::new();
        for pill in pills {
            let text_w = canvas.text_width(&pill.label);
            let total_w = (text_w + stop_w + 32).min(screen.width - 16);
            let x = screen.x + screen.width - total_w - 8;
            let rect = Rect::new(x, y, total_w, line);
            let stop_rect = Rect::new(rect.x + rect.width - stop_w - 4, rect.y + 3, stop_w, line - 6);
            let label_rect = Rect::new(rect.x + 10, rect.y, (rect.width - stop_w - 20).max(0), line);

            canvas.text(stop_text, WHITE, Rect::new(stop_rect.x + 8, stop_rect.y, stop_w - 8, stop_rect.height));
            canvas.fill(stop_rect, STOP_BG);
            canvas.text(&pill.label, WHITE, label_rect);
            canvas.fill(rect, if pill.urgent { RED } else { AMBER });
            canvas.fill(Rect::new(rect.x - 1, rect.y - 1, rect.width + 2, rect.height + 2), PILL_BORDER);

            targets.push((stop_rect, pill.stop));
            y += line + 6;
        }
        self.stop_targets.insert(canvas.name.clone(), targets);
    }
}
