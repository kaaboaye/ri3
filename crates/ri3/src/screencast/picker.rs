//! The share picker: when an app asks to share the screen, ri3 dims the screen, outlines every output,
//! workspace, group and window that can be shared with a hint key, and lists all of them (also those on hidden
//! workspaces). Typing a hint or clicking a badge or a list row shares it, arrows and Enter work too, Escape
//! cancels.

use std::collections::HashMap;

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::input::keyboard::Keysym;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, Scale};

use ri3_tree::Rect;

use super::target::{Candidate, Kind as CandidateKind};
use crate::render::{Origin, OutputElements};
use crate::text::Text;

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
    /// Clickable areas from the last frame (absolute logical coordinates) and the candidate each chooses.
    targets: Vec<(Rect, usize)>,
    /// Color buffers kept between frames, so only what changed is drawn again.
    solids: HashMap<(String, u32), SolidColorBuffer>,
}

impl Picker {
    pub fn new(session: String, candidates: Vec<Candidate>, list_output: String) -> Picker {
        Picker {
            session,
            candidates,
            typed: String::new(),
            selected: 0,
            list_output,
            targets: Vec::new(),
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
        let hit = self.targets.iter().find(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height);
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
        if name == self.list_output {
            self.targets.clear();
        }
        let mut front: Vec<OutputElements<R>> = Vec::new();
        let mut solids: Vec<SolidColorRenderElement> = Vec::new();
        let mut texts: Vec<(crate::text::TextBuffer, Rect)> = Vec::new();
        let mut key = 0u32;
        let mut next_key = || {
            key += 1;
            key
        };

        // The list of everything, on the output that had the focus.
        if name == self.list_output {
            let line = text.font_height(font) + 8;
            let width = (output_rect.width - 80).clamp(200, 900);
            let max_rows = ((output_rect.height - 80) / line - 2).max(1) as usize;
            let rows = self.candidates.len().min(max_rows);
            let height = line * (rows as i32 + 2) + 8;
            let panel = Rect::new(
                output_rect.x + (output_rect.width - width) / 2,
                output_rect.y + (output_rect.height - height) / 2,
                width,
                height,
            );
            let title = "Share with an app: press a key, click, or use the arrows and Enter. Escape cancels.";
            texts.push((text_or_skip(text, title, font, WHITE, (width - 24, line), origin.scale), Rect::new(panel.x + 12, panel.y + 4, width - 24, line)));
            // Keep the selected row in view.
            let first = self.selected.saturating_sub(rows.saturating_sub(1));
            for (row, i) in (first..self.candidates.len()).take(rows).enumerate() {
                let c = self.candidates[i].clone();
                let y = panel.y + 4 + line * (row as i32 + 1) + line / 2;
                let row_rect = Rect::new(panel.x + 4, y, width - 8, line);
                if i == self.selected {
                    let selected = self.solid(output, next_key(), row_rect, SELECTED_ROW, origin);
                    solids.extend(selected);
                }
                let indent = 16 * c.depth as i32;
                let hint_x = panel.x + 12;
                texts.push((text_or_skip(text, &c.hint, Some(BADGE_FONT), kind_color(c.kind), (40, line), origin.scale), Rect::new(hint_x, y, 40, line)));
                let label_x = hint_x + 48 + indent;
                let label_width = ((width - (label_x - panel.x)) * 3 / 5).max(40);
                texts.push((text_or_skip(text, &c.label, font, WHITE, (label_width, line), origin.scale), Rect::new(label_x, y, label_width, line)));
                let detail_x = label_x + label_width + 12;
                let detail_width = (panel.x + width - 12 - detail_x).max(10);
                let detail = format!("{} · {}", c.kind.name(), c.detail);
                texts.push((text_or_skip(text, &detail, font, GREY, (detail_width, line), origin.scale), Rect::new(detail_x, y, detail_width, line)));
                self.targets.push((row_rect, i));
            }
            let border = 2;
            solids.extend(self.solid(output, next_key(), panel, PANEL, origin));
            let outer = Rect::new(panel.x - border, panel.y - border, panel.width + 2 * border, panel.height + 2 * border);
            solids.extend(self.solid(output, next_key(), outer, BORDER, origin));
        }

        // Hint badges and outlines of what is on this output. Nested candidates share the top-left corner, so
        // their badges move right with depth; windows get theirs in the middle.
        let on_this_output: Vec<usize> = (0..self.candidates.len())
            .filter(|&i| {
                let c = &self.candidates[i];
                c.output.as_deref() == Some(name.as_str()) && c.on_screen.is_some()
            })
            .collect();
        let badge_h = text.font_height(Some(BADGE_FONT)) + 6;
        for &i in &on_this_output {
            let c = self.candidates[i].clone();
            let r = c.on_screen.expect("filtered");
            let badge_w = 14 + 10 * c.hint.len() as i32;
            let badge = if c.kind == CandidateKind::Window {
                Rect::new(r.x + (r.width - badge_w) / 2, r.y + (r.height - badge_h) / 2, badge_w, badge_h)
            } else {
                Rect::new(r.x + 8 + (badge_w + 6) * c.depth as i32, r.y + 8, badge_w, badge_h)
            };
            let color = kind_color(c.kind);
            texts.push((text_or_skip(text, &c.hint, Some(BADGE_FONT), WHITE, (badge_w - 8, badge_h - 2), origin.scale), Rect::new(badge.x + 5, badge.y + 1, badge_w - 8, badge_h - 2)));
            solids.extend(self.solid(output, next_key(), Rect::new(badge.x + 2, badge.y + 2, badge.width - 4, badge.height - 4), PANEL, origin));
            solids.extend(self.solid(output, next_key(), badge, color, origin));
            self.targets.push((badge, i));
        }
        for &i in &on_this_output {
            let c = &self.candidates[i];
            let r = c.on_screen.expect("filtered");
            let (w, color) = if i == self.selected { (4, WHITE) } else { (2, kind_color(c.kind)) };
            let inset = if c.kind == CandidateKind::Output { 0 } else { 1 };
            let r = Rect::new(r.x + inset, r.y + inset, r.width - 2 * inset, r.height - 2 * inset);
            for edge in [
                Rect::new(r.x, r.y, r.width, w),
                Rect::new(r.x, r.y + r.height - w, r.width, w),
                Rect::new(r.x, r.y + w, w, r.height - 2 * w),
                Rect::new(r.x + r.width - w, r.y + w, w, r.height - 2 * w),
            ] {
                solids.extend(self.solid(output, next_key(), edge, color, origin));
            }
        }
        solids.extend(self.solid(output, next_key(), output_rect, DIM, origin));

        for (buffer, at) in texts {
            if buffer.size.0 <= 0 {
                continue;
            }
            let src = Rectangle::from_size((buffer.size.0 as f64, buffer.size.1 as f64).into());
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                origin.point(at.x, at.y).to_f64(),
                &buffer.buffer,
                None,
                Some(src),
                Some((at.width, at.height).into()),
                Kind::Unspecified,
            );
            if let Ok(e) = element {
                front.push(OutputElements::Text(e));
            }
        }
        front.extend(solids.into_iter().map(OutputElements::Solid));
        front
    }
}

/// Rendered text, or an empty buffer (skipped when drawing) if there is nothing to draw.
fn text_or_skip(
    text: &mut Text,
    s: &str,
    font: Option<&str>,
    color: [f32; 4],
    (width, height): (i32, i32),
    scale: f64,
) -> crate::text::TextBuffer {
    text.render(s, font, color, width, height, scale).unwrap_or_else(|| crate::text::TextBuffer {
        buffer: smithay::backend::renderer::element::memory::MemoryRenderBuffer::new(
            smithay::backend::allocator::Fourcc::Argb8888,
            (1, 1),
            1,
            smithay::utils::Transform::Normal,
            None,
        ),
        size: (0, 0),
    })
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
        Picker::new("s".into(), candidates, "OUT".into())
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
        p.targets = vec![(Rect::new(10, 10, 100, 20), 1)];
        assert_eq!(p.click((50.0, 15.0).into()), Action::Choose(1));
        assert_eq!(p.click((5.0, 15.0).into()), Action::None);
    }
}
