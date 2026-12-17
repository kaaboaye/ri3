//! The share picker: when an app asks to share the screen, ri3 dims the screen, outlines every output,
//! workspace, group and window that can be shared with a hint key, and lists all of them (also those on hidden
//! workspaces). Typing a hint or clicking a badge or a list row shares it, arrows and Enter work too, Escape
//! cancels.

use std::collections::HashMap;

use serde_json::{Value, json};
use smithay::input::keyboard::Keysym;
use smithay::utils::{Logical, Point};

use ri3_tree::{ConId, Rect};

use super::target::{Candidate, Kind as CandidateKind, Target};
use crate::prompt::Action;
use crate::prompt::draw::{Canvas, DIM, GREY, PANEL, SELECTED_ROW, WHITE, hit};

fn kind_color(kind: CandidateKind) -> [f32; 4] {
    match kind {
        CandidateKind::Output => [0.298, 0.471, 0.6, 1.0],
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
}

impl Picker {
    /// `selected` is highlighted first.
    pub fn new(title: String, candidates: Vec<Candidate>, selected: usize, list_output: String) -> Picker {
        Picker { candidates, typed: String::new(), selected, list_output, title, targets: HashMap::new() }
    }

    /// A key press.
    pub fn key(&mut self, sym: Keysym) -> Action {
        match sym {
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
    pub fn click(&self, at: Point<f64, Logical>) -> Action {
        self.targets.values().find_map(|targets| hit(targets, at)).map_or(Action::None, Action::Choose)
    }

    /// The choice an IPC request names by `hint`, `con_id` or `output`.
    pub fn find(&self, request: &Value) -> Option<usize> {
        self.candidates.iter().position(|c| {
            request["hint"].as_str().is_some_and(|h| c.hint == h)
                || request["con_id"].as_u64().is_some_and(|id| c.target == Target::Con(ConId(id)))
                || request["output"].as_str().is_some_and(|o| c.target == Target::Output(o.to_string()))
        })
    }

    pub fn to_json(&self, session: &str) -> Value {
        json!({
            "session": session,
            "selected": self.selected,
            "candidates": self.candidates.iter().map(Candidate::to_json).collect::<Vec<_>>(),
        })
    }

    /// What the picker shows on an output.
    pub fn draw(&mut self, canvas: &mut Canvas) {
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
    fn clicks_hit_rows_and_badges() {
        let mut p = picker(2);
        p.targets.insert("OUT".into(), vec![(Rect::new(10, 10, 100, 20), 1)]);
        assert_eq!(p.click((50.0, 15.0).into()), Action::Choose(1));
        assert_eq!(p.click((5.0, 15.0).into()), Action::None);
    }
}
