//! The picker for screen casts and screenshots: ri3 dims the screen, outlines every output, workspace, group and window
//! that can be chosen with a hint key, and lists all of them (also those on hidden workspaces). Typing a hint or
//! clicking a badge or a list row chooses it, arrows and Enter work too, Escape cancels. For a screenshot one can also
//! drag over an area.

use std::collections::HashMap;

use serde_json::{Value, json};
use smithay::input::keyboard::Keysym;
use smithay::utils::{Logical, Point, Rectangle};

use ri3_tree::{ConId, Rect};

use super::target::{Candidate, Kind as CandidateKind, Target};
use crate::prompt::Action;
use crate::prompt::draw::{Canvas, DIM, GREY, PANEL, SELECTED_ROW, WHITE, hit};

fn kind_color(kind: CandidateKind) -> [f32; 4] {
    match kind {
        CandidateKind::Screen | CandidateKind::Output => [0.298, 0.471, 0.6, 1.0],
        CandidateKind::Workspace => [0.561, 0.702, 0.224, 1.0],
        CandidateKind::Group => [0.898, 0.647, 0.039, 1.0],
        CandidateKind::Window => [0.180, 0.620, 0.957, 1.0],
    }
}

pub struct Picker {
    pub candidates: Vec<Candidate>,
    /// Hint keys typed so far.
    typed: String,
    /// The highlighted candidate (arrow keys).
    pub selected: usize,
    /// The output showing the list.
    list_output: String,
    title: String,
    /// Clickable areas of each output's last frame, front to back (absolute logical coordinates), and the
    /// candidate each chooses.
    targets: HashMap<String, Vec<(Rect, usize)>>,
    /// An area may be chosen too.
    areas: bool,
    /// Where dragging over an area started, and where the pointer is.
    drag: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
}

/// A press that moves less (logical pixels) is a click.
const SMALLEST_AREA: f64 = 3.0;

impl Picker {
    /// `selected` is highlighted first.
    pub fn new(title: String, candidates: Vec<Candidate>, selected: usize, list_output: String) -> Picker {
        Picker {
            candidates,
            typed: String::new(),
            selected,
            list_output,
            title,
            targets: HashMap::new(),
            areas: false,
            drag: None,
        }
    }

    /// Lets the user drag over an area too.
    pub fn with_areas(self) -> Picker {
        Picker { areas: true, ..self }
    }

    pub fn takes_areas(&self) -> bool {
        self.areas
    }

    /// A key press.
    pub fn key(&mut self, sym: Keysym) -> Action {
        match sym {
            Keysym::Escape if self.drag.is_some() => {
                self.drag = None;
                Action::Redraw
            }
            Keysym::Escape => Action::Cancel,
            Keysym::Return | Keysym::KP_Enter => Action::Choose(self.selected),
            Keysym::Up | Keysym::Left => {
                self.selected = self.selected.checked_sub(1).unwrap_or(self.candidates.len().saturating_sub(1));
                Action::Redraw
            }
            Keysym::Down | Keysym::Right | Keysym::Tab => {
                self.selected = (self.selected + 1) % self.candidates.len().max(1);
                Action::Redraw
            }
            Keysym::BackSpace => {
                self.typed.pop();
                Action::Redraw
            }
            _ => match sym.key_char().filter(char::is_ascii_alphanumeric) {
                Some(c) => self.typed_char(c.to_ascii_lowercase()),
                None => Action::None,
            },
        }
    }

    fn typed_char(&mut self, c: char) -> Action {
        self.typed.push(c);
        if let Some(i) = self.candidates.iter().position(|cand| cand.hint == self.typed) {
            return Action::Choose(i);
        }
        if let Some(i) = self.candidates.iter().position(|cand| cand.hint.starts_with(&self.typed)) {
            self.selected = i;
        } else {
            self.typed.clear();
        }
        Action::Redraw
    }

    /// A click at an absolute logical position.
    pub fn click(&mut self, at: Point<f64, Logical>) -> Action {
        match self.targets.values().find_map(|targets| hit(targets, at)) {
            Some(i) => Action::Choose(i),
            None => {
                self.drag = self.areas.then_some((at, at));
                Action::None
            }
        }
    }

    pub fn motion(&mut self, at: Point<f64, Logical>) -> Action {
        let Some((_, end)) = &mut self.drag else { return Action::None };
        *end = at;
        Action::Redraw
    }

    /// The button was released.
    pub fn release(&mut self, at: Point<f64, Logical>) -> Action {
        self.motion(at);
        match self.area() {
            Some(area) => Action::Area(area),
            None => {
                self.drag = None;
                Action::Redraw
            }
        }
    }

    /// The area dragged over, once it is more than a click.
    fn area(&self) -> Option<Rectangle<f64, Logical>> {
        let (a, b) = self.drag?;
        let corner = (a.x.min(b.x), a.y.min(b.y));
        let size = ((a.x - b.x).abs(), (a.y - b.y).abs());
        (size.0 >= SMALLEST_AREA && size.1 >= SMALLEST_AREA).then(|| Rectangle::new(corner.into(), size.into()))
    }

    /// The screen while dragging: everything but the area is dim.
    fn draw_area(canvas: &mut Canvas, area: Rectangle<f64, Logical>) {
        let screen = canvas.output;
        let end = |start: f64, length: f64| (start + length).ceil() as i32;
        let (left, top) = (area.loc.x.floor() as i32, area.loc.y.floor() as i32);
        let (right, bottom) = (end(area.loc.x, area.size.w), end(area.loc.y, area.size.h));
        let (screen_right, screen_bottom) = (screen.x + screen.width, screen.y + screen.height);
        let x = |x: i32| x.clamp(screen.x, screen_right);
        let y = |y: i32| y.clamp(screen.y, screen_bottom);
        let between = |x1: i32, y1: i32, x2: i32, y2: i32| Rect::new(x(x1), y(y1), x(x2) - x(x1), y(y2) - y(y1));

        let pixels = |length: f64| (length * canvas.origin.scale).round() as i32;
        let label = format!("{} × {}", pixels(area.size.w), pixels(area.size.h));
        let (width, height) = (canvas.text_width(&label) + 16, canvas.line_height() + 6);
        let below = if bottom + height + 8 <= screen_bottom { bottom + 6 } else { top - height - 6 };
        if x(left) == left && left < screen_right {
            canvas.text(&label, WHITE, Rect::new(left + 8, below, width - 8, height));
            canvas.fill(Rect::new(left, below, width, height), PANEL);
        }
        canvas.behind();
        // The border is outside, so that all of the area can be seen.
        for edge in [
            between(left - 1, top - 1, right + 1, top),
            between(left - 1, bottom, right + 1, bottom + 1),
            between(left - 1, top, left, bottom),
            between(right, top, right + 1, bottom),
        ] {
            canvas.fill(edge, WHITE);
        }
        canvas.behind();
        for dim in [
            between(screen.x, screen.y, screen_right, top),
            between(screen.x, bottom, screen_right, screen_bottom),
            between(screen.x, top, left, bottom),
            between(right, top, screen_right, bottom),
        ] {
            canvas.fill(dim, DIM);
        }
    }

    /// The choice an IPC request names by `hint`, `con_id` or `output`.
    pub fn find(&self, request: &Value) -> Option<usize> {
        self.candidates.iter().position(|c| {
            request["hint"].as_str().is_some_and(|h| c.hint == h)
                || request["con_id"].as_u64().is_some_and(|id| c.target == Target::Con(ConId(id)))
                || request["output"].as_str().is_some_and(|o| match &c.target {
                    Target::Screen => o == "*",
                    Target::Output(name) => name == o,
                    Target::Con(_) => false,
                })
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "selected": self.selected,
            "candidates": self.candidates.iter().map(Candidate::to_json).collect::<Vec<_>>(),
        })
    }

    /// What the picker shows on an output.
    pub fn draw(&mut self, canvas: &mut Canvas) {
        if let Some(area) = self.area() {
            return Picker::draw_area(canvas, area);
        }
        let output_rect = canvas.output;
        let mut targets: Vec<(Rect, usize)> = Vec::new();

        // In front: the list of everything, on the output that had the focus.
        if canvas.name == self.list_output {
            let line = canvas.line_height() + 8;
            let width = (output_rect.width - 80).clamp(200, 900);
            let rows = self.candidates.len().min(((output_rect.height - 80) / line - 2).max(1) as usize);
            let height = line * (rows as i32 + 1) + 16;
            let panel = Rect::new(
                output_rect.x + (output_rect.width - width) / 2,
                output_rect.y + (output_rect.height - height) / 2,
                width,
                height,
            );
            canvas.text(&self.title, WHITE, Rect::new(panel.x + 12, panel.y + 4, width - 24, line));
            // The label and what it is share the width 3:2; long lists scroll to the selected row.
            let detail_x = panel.x + width * 3 / 5;
            let first = (self.selected + 1).saturating_sub(rows);
            for (row, i) in (first..self.candidates.len()).take(rows).enumerate() {
                let c = &self.candidates[i];
                let y = panel.y + 12 + line * (row as i32 + 1);
                let row_rect = Rect::new(panel.x + 4, y, width - 8, line);
                if i == self.selected {
                    canvas.fill(row_rect, SELECTED_ROW);
                }
                let label_x = panel.x + 60 + 16 * c.depth as i32;
                canvas.badge(&c.hint, kind_color(c.kind), Rect::new(panel.x + 12, y, 44, line));
                canvas.text(&c.label, WHITE, Rect::new(label_x, y, detail_x - 12 - label_x, line));
                let detail = format!("{} · {}", c.kind.name(), c.detail);
                canvas.text(&detail, GREY, Rect::new(detail_x, y, panel.x + width - 12 - detail_x, line));
                targets.push((row_rect, i));
            }
            canvas.panel(panel);
        }

        // Behind it: hint badges and outlines of what is visible here. Nested candidates share the top-left
        // corner, so their badges move right with depth; windows get theirs in the middle of their top edge.
        let visible: Vec<(usize, &Candidate, Rect)> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.output.as_deref() == Some(canvas.name.as_str()))
            .filter_map(|(i, c)| Some((i, c, c.on_screen?)))
            .collect();
        canvas.behind();
        let badge_h = canvas.badge_height() + 6;
        for (i, c, r) in &visible {
            let badge_w = 14 + 10 * c.hint.len() as i32;
            let x = match c.kind {
                CandidateKind::Window => r.x + (r.width - badge_w) / 2,
                _ => r.x + 8 + (badge_w + 6) * c.depth as i32,
            };
            let badge = Rect::new(x, r.y + 8, badge_w, badge_h);
            canvas.badge(&c.hint, WHITE, Rect::new(badge.x + 7, badge.y + 1, badge.width - 8, badge.height - 2));
            canvas.fill(Rect::new(badge.x + 2, badge.y + 2, badge.width - 4, badge.height - 4), PANEL);
            canvas.fill(badge, kind_color(c.kind));
            targets.push((badge, *i));
        }

        canvas.behind();
        // Outlines of nested candidates touch: the selected one first (in front), then from the inside out.
        let selected = self.selected;
        let selected_first = visible.iter().filter(|(i, ..)| *i == selected).chain(visible.iter().rev());
        for (i, c, r) in selected_first {
            let (width, color) = if *i == selected { (4, WHITE) } else { (2, kind_color(c.kind)) };
            canvas.outline(*r, width, color);
        }
        canvas.fill(output_rect, DIM);
        self.targets.insert(canvas.name.clone(), targets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(n: usize) -> Picker {
        let candidates = super::super::target::hints(n)
            .into_iter()
            .enumerate()
            .map(|(i, hint)| Candidate {
                target: Target::Con(ri3_tree::ConId(i as u64)),
                kind: CandidateKind::Window,
                hint,
                label: format!("w{i}"),
                detail: String::new(),
                depth: 1,
                output: None,
                on_screen: None,
            })
            .collect();
        Picker::new("Share".into(), candidates, 0, "OUT".into())
    }

    #[test]
    fn a_hint_key_chooses() {
        let mut p = picker(3);
        assert_eq!(p.key(Keysym::b), Action::Choose(1));
        assert_eq!(p.key(Keysym::Escape), Action::Cancel);
    }

    #[test]
    fn two_letter_hints_narrow_down() {
        let mut p = picker(40);
        assert_eq!(p.key(Keysym::b), Action::Redraw);
        assert_eq!(p.selected, 26, "first hint starting with b");
        assert_eq!(p.key(Keysym::c), Action::Choose(28));
        // A key matching nothing starts over.
        let mut p = picker(40);
        assert_eq!(p.key(Keysym::z), Action::Redraw);
        assert_eq!(p.key(Keysym::a), Action::Redraw);
        assert_eq!(p.key(Keysym::b), Action::Choose(1));
    }

    #[test]
    fn arrows_and_enter() {
        let mut p = picker(3);
        p.key(Keysym::Up);
        assert_eq!(p.selected, 2, "wraps around");
        p.key(Keysym::Down);
        assert_eq!(p.key(Keysym::Return), Action::Choose(0));
    }

    #[test]
    fn an_area_can_be_dragged() {
        let mut p = picker(2).with_areas();
        assert_eq!(p.click((100.0, 100.0).into()), Action::None);
        assert_eq!(p.motion((101.0, 100.0).into()), Action::Redraw);
        assert_eq!(p.release((101.0, 100.0).into()), Action::Redraw, "just a click");
        assert_eq!(p.motion((50.0, 20.0).into()), Action::None, "the button is up");
        p.click((100.0, 100.0).into());
        let area = Rectangle::new((50.0, 20.5).into(), (50.0, 79.5).into());
        assert_eq!(p.release((50.0, 20.5).into()), Action::Area(area), "in any direction");
        p.click((100.0, 100.0).into());
        assert_eq!(p.key(Keysym::Escape), Action::Redraw, "starts over");
        assert_eq!(p.key(Keysym::Escape), Action::Cancel);
        let mut p = picker(2);
        p.click((100.0, 100.0).into());
        assert_eq!(p.release((200.0, 200.0).into()), Action::Redraw, "not for screen casts");
    }

    #[test]
    fn clicks_hit_rows_and_badges() {
        let mut p = picker(2);
        p.targets.insert("OUT".into(), vec![(Rect::new(10, 10, 100, 20), 1)]);
        assert_eq!(p.click((50.0, 15.0).into()), Action::Choose(1));
        assert_eq!(p.click((5.0, 15.0).into()), Action::None);
    }
}
