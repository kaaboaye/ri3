//! The share picker: when an app asks to share the screen, ri3 dims the screen, outlines every output,
//! workspace, group and window that can be shared with a hint key, and lists all of them (also those on hidden
//! workspaces). Typing a hint or clicking a badge or a list row shares it, arrows and Enter work too, Escape
//! cancels.

use std::collections::HashMap;

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::input::keyboard::Keysym;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Scale};

use ri3_tree::Rect;

use super::target::{Candidate, Kind as CandidateKind};
use crate::render::{Deco, Origin, OutputElements, push_decos};
use crate::text::{Text, TextBuffer};

const DIM: [f32; 4] = [0.0, 0.0, 0.0, 0.5];
const PANEL: [f32; 4] = [0.133, 0.133, 0.133, 1.0];
const BORDER: [f32; 4] = [0.298, 0.471, 0.6, 1.0];
const SELECTED_ROW: [f32; 4] = [0.157, 0.333, 0.467, 1.0];
const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const GREY: [f32; 4] = [0.6, 0.6, 0.6, 1.0];
const BADGE_FONT: &str = "pango:monospace bold 12";

fn kind_color(kind: CandidateKind) -> [f32; 4] {
    match kind {
        CandidateKind::Output => [0.298, 0.471, 0.6, 1.0],
        CandidateKind::Workspace => [0.561, 0.702, 0.224, 1.0],
        CandidateKind::Group => [0.898, 0.647, 0.039, 1.0],
        CandidateKind::Window => [0.180, 0.620, 0.957, 1.0],
    }
}

/// What a key or click did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    Choose(usize),
    Cancel,
}

pub struct Picker {
    /// The portal session whose `Start` this answers.
    pub session: String,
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
    /// Color buffers kept between frames, so only what changed is drawn again.
    solids: HashMap<(String, u32), SolidColorBuffer>,
}

impl Picker {
    /// `app_id` may be empty (apps outside a sandbox often have none); `selected` is highlighted first.
    pub fn new(session: String, app_id: &str, candidates: Vec<Candidate>, selected: usize, list_output: String) -> Picker {
        let app = if app_id.is_empty() { "an app" } else { app_id };
        Picker {
            session,
            candidates,
            typed: String::new(),
            selected,
            list_output,
            title: format!("Share with {app}: press a key or click. Arrows and Enter work too, Escape cancels."),
            targets: HashMap::new(),
            solids: HashMap::new(),
        }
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
        let (x, y) = (at.x.floor() as i32, at.y.floor() as i32);
        let hit = self.targets.values().flatten().find(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height);
        match hit {
            Some(&(_, i)) => Action::Choose(i),
            None => Action::None,
        }
    }

    fn solid(&mut self, output: &Output, key: u32, r: Rect, color: [f32; 4], origin: Origin) -> Option<SolidColorRenderElement> {
        if r.width <= 0 || r.height <= 0 {
            return None;
        }
        let physical = origin.rect(r);
        let size = (physical.size.w, physical.size.h);
        let buffer =
            self.solids.entry((output.name(), key)).or_insert_with(|| SolidColorBuffer::new(size, color));
        buffer.update(size, color);
        Some(SolidColorRenderElement::from_buffer(buffer, physical.loc, Scale::from(1.0), 1.0, Kind::Unspecified))
    }

    /// The picker's elements for `output`, front to back.
    pub fn elements<R>(
        &mut self,
        renderer: &mut R,
        output: &Output,
        output_rect: Rect,
        origin: Origin,
        text: &mut Text,
        font: Option<&str>,
    ) -> Vec<OutputElements<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let name = output.name();
        let mut next_key = 0u32..;
        let mut key = || next_key.next().expect("endless");
        let mut targets: Vec<(Rect, usize)> = Vec::new();
        let mut elements: Vec<OutputElements<R>> = Vec::new();

        // In front: the list of everything, on the output that had the focus.
        if name == self.list_output {
            let mut layer = Layer::default();
            let line = text.font_height(font) + 8;
            let width = (output_rect.width - 80).clamp(200, 900);
            let rows = self.candidates.len().min(((output_rect.height - 80) / line - 2).max(1) as usize);
            let height = line * (rows as i32 + 1) + 16;
            let panel = Rect::new(
                output_rect.x + (output_rect.width - width) / 2,
                output_rect.y + (output_rect.height - height) / 2,
                width,
                height,
            );
            let title = Rect::new(panel.x + 12, panel.y + 4, width - 24, line);
            layer.text(text.render(&self.title, font, WHITE, title.width, title.height, origin.scale), title);
            // The label and what it is share the width 3:2; long lists scroll to the selected row.
            let detail_x = panel.x + width * 3 / 5;
            let first = (self.selected + 1).saturating_sub(rows);
            for (row, i) in (first..self.candidates.len()).take(rows).enumerate() {
                let c = self.candidates[i].clone();
                let y = panel.y + 12 + line * (row as i32 + 1);
                let row_rect = Rect::new(panel.x + 4, y, width - 8, line);
                if i == self.selected {
                    layer.solids.extend(self.solid(output, key(), row_rect, SELECTED_ROW, origin));
                }
                let label_x = panel.x + 60 + 16 * c.depth as i32;
                let detail = format!("{} · {}", c.kind.name(), c.detail);
                for (string, font, color, x, end) in [
                    (&c.hint, Some(BADGE_FONT), kind_color(c.kind), panel.x + 12, panel.x + 56),
                    (&c.label, font, WHITE, label_x, detail_x - 12),
                    (&detail, font, GREY, detail_x, panel.x + width - 12),
                ] {
                    let at = Rect::new(x, y, end - x, line);
                    layer.text(text.render(string, font, color, at.width, at.height, origin.scale), at);
                }
                targets.push((row_rect, i));
            }
            layer.solids.extend(self.solid(output, key(), panel, PANEL, origin));
            let outer = Rect::new(panel.x - 2, panel.y - 2, panel.width + 4, panel.height + 4);
            layer.solids.extend(self.solid(output, key(), outer, BORDER, origin));
            layer.push_to(renderer, origin, &mut elements);
        }

        // Behind it: hint badges and outlines of what is visible here. Nested candidates share the top-left
        // corner, so their badges move right with depth; windows get theirs in the middle of their top edge.
        let visible: Vec<(usize, Candidate, Rect)> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.output.as_deref() == Some(name.as_str()))
            .filter_map(|(i, c)| Some((i, c.clone(), c.on_screen?)))
            .collect();
        let mut badges = Layer::default();
        let badge_h = text.font_height(Some(BADGE_FONT)) + 6;
        for (i, c, r) in &visible {
            let badge_w = 14 + 10 * c.hint.len() as i32;
            let x = match c.kind {
                CandidateKind::Window => r.x + (r.width - badge_w) / 2,
                _ => r.x + 8 + (badge_w + 6) * c.depth as i32,
            };
            let badge = Rect::new(x, r.y + 8, badge_w, badge_h);
            let inside = Rect::new(badge.x + 2, badge.y + 2, badge.width - 4, badge.height - 4);
            let letter = Rect::new(badge.x + 7, badge.y + 1, badge.width - 8, badge.height - 2);
            badges.text(text.render(&c.hint, Some(BADGE_FONT), WHITE, letter.width, letter.height, origin.scale), letter);
            badges.solids.extend(self.solid(output, key(), inside, PANEL, origin));
            badges.solids.extend(self.solid(output, key(), badge, kind_color(c.kind), origin));
            targets.push((badge, *i));
        }
        badges.push_to(renderer, origin, &mut elements);

        let mut back = Layer::default();
        // Outlines of nested candidates touch: the selected one first (in front), then from the inside out.
        let selected = self.selected;
        let selected_first = visible.iter().filter(|(i, ..)| *i == selected).chain(visible.iter().rev());
        for (i, c, r) in selected_first {
            let (w, color) = if *i == selected { (4, WHITE) } else { (2, kind_color(c.kind)) };
            for edge in [
                Rect::new(r.x, r.y, r.width, w),
                Rect::new(r.x, r.y + r.height - w, r.width, w),
                Rect::new(r.x, r.y + w, w, r.height - 2 * w),
                Rect::new(r.x + r.width - w, r.y + w, w, r.height - 2 * w),
            ] {
                back.solids.extend(self.solid(output, key(), edge, color, origin));
            }
        }
        back.solids.extend(self.solid(output, key(), output_rect, DIM, origin));
        back.push_to(renderer, origin, &mut elements);

        self.targets.insert(name, targets);
        elements
    }
}

/// Text in front of solid rectangles, each front to back.
#[derive(Default)]
struct Layer {
    texts: Vec<(TextBuffer, Rect)>,
    solids: Vec<SolidColorRenderElement>,
}

impl Layer {
    fn text(&mut self, buffer: Option<TextBuffer>, at: Rect) {
        self.texts.extend(buffer.map(|b| (b, at)));
    }

    fn push_to<R>(self, renderer: &mut R, origin: Origin, elements: &mut Vec<OutputElements<R>>)
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let decos = self.texts.into_iter().map(|(buffer, at)| Deco::Text(buffer, origin.point(at.x, at.y), (at.width, at.height)));
        push_decos(renderer, &mut decos.chain(self.solids.into_iter().map(Deco::Solid)).collect(), elements);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screencast::target::Target;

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
        Picker::new("s".into(), "", candidates, 0, "OUT".into())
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
