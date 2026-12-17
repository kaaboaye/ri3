//! Output geometry for commands: which output contains a point or rectangle, the next output in a
//! direction, and output names as commands accept them (i3's `randr.c` and `output.c` lookups). Every lookup
//! only sees the outputs of one owner.

use crate::con::*;
use crate::rect::Rect;
use crate::render::Direction;
use crate::tree::Tree;

impl Tree {
    /// An output's rectangle. The internal output (holding the scratchpad) gets the least common multiple of
    /// all outputs' sizes, like i3's `scratchpad_fix_resolution`, so scratchpad windows keep their relative
    /// position wherever they are shown.
    pub(crate) fn output_rect(&self, output: ConId) -> Rect {
        if !self.is_internal_output(output) {
            return self.get(output).rect;
        }
        fn gcd(a: i64, b: i64) -> i64 {
            if b == 0 { a } else { gcd(b, a % b) }
        }
        let lcm = |a: i64, b: i64| if a == 0 || b == 0 { a.max(b) } else { a / gcd(a, b) * b };
        let (w, h) = self
            .outputs()
            .iter()
            .map(|&o| self.get(o).rect)
            .fold((0i64, 0i64), |(w, h), r| (lcm(w, r.width as i64), lcm(h, r.height as i64)));
        Rect::new(0, 0, w.min(i32::MAX as i64) as i32, h.min(i32::MAX as i64) as i32)
    }

    /// The owner's output containing the point (i3's `get_output_containing`).
    pub(crate) fn output_containing(&self, x: i32, y: i32, owner: &Owner) -> Option<ConId> {
        self.outputs_of(owner).into_iter().find(|&o| self.get(o).rect.contains(x, y))
    }

    /// The owner's output with the largest overlap with `rect` (i3's `output_containing_rect`).
    pub(crate) fn output_containing_rect(&self, rect: Rect, owner: &Owner) -> Option<ConId> {
        let overlap = |o: ConId| {
            let r = self.get(o).rect;
            let w = (rect.x + rect.width).min(r.x + r.width) - rect.x.max(r.x);
            let h = (rect.y + rect.height).min(r.y + r.height) - rect.y.max(r.y);
            if w > 0 && h > 0 { w as i64 * h as i64 } else { 0 }
        };
        let mut best: Option<(ConId, i64)> = None;
        for o in self.outputs_of(owner) {
            let area = overlap(o);
            if area > 0 && best.is_none_or(|(_, a)| area > a) {
                best = Some((o, area));
            }
        }
        best.map(|(o, _)| o)
    }

    /// The owner's output containing the center of `rect`, else the one overlapping it most (i3's
    /// `get_output_from_rect`).
    pub(crate) fn output_from_rect(&self, rect: Rect, owner: &Owner) -> Option<ConId> {
        let (x, y) = rect.center();
        self.output_containing(x, y, owner).or_else(|| self.output_containing_rect(rect, owner))
    }

    /// The owner's closest (or farthest) output in `direction` that overlaps `current` on the other axis
    /// (i3's `get_output_next`).
    pub(crate) fn output_next(
        &self,
        direction: Direction,
        current: ConId,
        farthest: bool,
        owner: &Owner,
    ) -> Option<ConId> {
        let cur = self.get(current).rect;
        let mut best: Option<Rect> = None;
        let mut best_output = None;
        for o in self.outputs_of(owner) {
            let other = self.get(o).rect;
            let candidate = match direction {
                Direction::Right | Direction::Left => {
                    let ahead = if direction == Direction::Right { other.x > cur.x } else { other.x < cur.x };
                    ahead && other.y + other.height > cur.y && cur.y + cur.height > other.y
                }
                Direction::Down | Direction::Up => {
                    let ahead = if direction == Direction::Down { other.y > cur.y } else { other.y < cur.y };
                    ahead && other.x + other.width > cur.x && cur.x + cur.width > other.x
                }
            };
            if !candidate {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => {
                    let closer = match direction {
                        Direction::Right => other.x < b.x,
                        Direction::Left => other.x > b.x,
                        Direction::Down => other.y < b.y,
                        Direction::Up => other.y > b.y,
                    };
                    let farther = match direction {
                        Direction::Right => other.x > b.x,
                        Direction::Left => other.x < b.x,
                        Direction::Down => other.y > b.y,
                        Direction::Up => other.y < b.y,
                    };
                    if farthest { farther } else { closer }
                }
            };
            if better {
                best = Some(other);
                best_output = Some(o);
            }
        }
        best_output
    }

    /// The next output in `direction`, wrapping around to the farthest one in the opposite direction (i3's
    /// `get_output_next_wrap`).
    pub(crate) fn output_next_wrap(&self, direction: Direction, current: ConId, owner: &Owner) -> ConId {
        self.output_next(direction, current, false, owner)
            .or_else(|| self.output_next(direction.opposite(), current, true, owner))
            .unwrap_or(current)
    }

    /// Resolves an output name as commands use it (i3's `get_output_from_string`): `current`, the
    /// directions `left|right|up|down` (relative to `current`), `primary`, `nonprimary`, or a name; all
    /// case-insensitive and among the owner's outputs. The owner's first output counts as primary.
    pub(crate) fn output_from_string(&self, current: ConId, name: &str, owner: &Owner) -> Option<ConId> {
        let direction = match name.to_ascii_lowercase().as_str() {
            "current" => return self.focused_output(owner),
            "left" => Direction::Left,
            "right" => Direction::Right,
            "up" => Direction::Up,
            "down" => Direction::Down,
            _ => return self.output_named(name, owner),
        };
        Some(self.output_next_wrap(direction, current, owner))
    }

    /// The owner's output called `name` (case-insensitive), or `primary` / `nonprimary`.
    pub(crate) fn output_named(&self, name: &str, owner: &Owner) -> Option<ConId> {
        let outputs = self.outputs_of(owner);
        let primary = outputs.first().copied();
        if name.eq_ignore_ascii_case("primary") {
            return primary;
        }
        if name.eq_ignore_ascii_case("nonprimary") {
            return outputs.into_iter().find(|&o| Some(o) != primary);
        }
        outputs.into_iter().find(|&o| self.get(o).name().eq_ignore_ascii_case(name))
    }

    /// The output a workspace is assigned to, by its exact name, else by its number (i3's `get_assigned_output`).
    /// Only outputs that are there count: the first such one of `workspace 1 output DP-1 HDMI-A-1`. A workspace
    /// whose outputs are all missing opens anywhere, as if it was not assigned.
    pub(crate) fn output_assigned_to(&self, name: &str, num: i32, owner: &Owner) -> Option<ConId> {
        let mut by_number = None;
        for (workspace, outputs) in &self.settings.workspace_outputs {
            let exact = workspace == name;
            let same_number = num >= 0 && workspace.parse() == Ok(num);
            if !exact && !(same_number && by_number.is_none()) {
                continue;
            }
            let output = outputs.iter().find_map(|o| self.output_named(o, owner));
            if exact && output.is_some() {
                return output;
            }
            by_number = by_number.or(output);
        }
        by_number
    }

    /// Picks the output after `current` from a user-given list (i3's `user_output_names_find_next`): the
    /// next listed output that exists after the current one, wrapping around to the first that exists; the
    /// first existing one if the current output is not listed. `next` stands for all outputs and `nonprimary`
    /// for all but the primary one.
    pub(crate) fn output_from_list(&self, names: &[String], current: ConId, owner: &Owner) -> Option<ConId> {
        let outputs = self.outputs_of(owner);
        let mut expanded = Vec::new();
        for name in names {
            if name == "next" || name.eq_ignore_ascii_case("nonprimary") {
                let skip_primary = name != "next";
                for (i, &o) in outputs.iter().enumerate() {
                    if !(skip_primary && i == 0) {
                        expanded.push(self.get(o).name().to_string());
                    }
                }
            } else {
                expanded.push(name.clone());
            }
        }
        let resolve = |name: &str| self.output_from_string(current, name, owner);
        let first = expanded.iter().find_map(|n| resolve(n));
        let current_name = self.get(current).name();
        match expanded.iter().position(|n| n.eq_ignore_ascii_case(current_name)) {
            Some(i) => expanded[i + 1..].iter().find_map(|n| resolve(n)).or(first),
            None => first,
        }
    }
}
