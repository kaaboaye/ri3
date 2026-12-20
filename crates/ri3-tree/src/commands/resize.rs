//! `resize grow|shrink …` and `resize set …` (i3's `cmd_resize*`, `resize_neighboring_cons`,
//! `percent_for_1px`). Tiling containers trade size with their neighbours in percentage points (or pixels
//! converted to them); floating windows change size in pixels.

use ri3_config::command::{ResizeDirection, ResizeWay, Unit};

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::render::Direction;
use crate::tree::Tree;

impl Tree {
    /// `resize grow|shrink <direction> [<px> px] [or <ppt> ppt]`.
    pub(super) fn cmd_resize(
        &mut self,
        ctx: &Ctx,
        way: ResizeWay,
        direction: ResizeDirection,
        px: i64,
        ppt: i64,
        out: &mut CommandOutcome,
    ) {
        let sign = if way == ResizeWay::Shrink { -1 } else { 1 };
        let (px, ppt) = (px * sign, ppt * sign);
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            if let Some(fc) = self.floating_con_of(con) {
                self.resize_floating(fc, direction, px as i32);
                continue;
            }
            let resized = match direction {
                ResizeDirection::Width | ResizeDirection::Height => self.resize_tiling_width_height(
                    con,
                    direction == ResizeDirection::Width,
                    px as i32,
                    ppt as f64 / 100.0,
                    out,
                ),
                ResizeDirection::Left => self.resize_tiling_direction(con, Direction::Left, px, ppt, out),
                ResizeDirection::Right => self.resize_tiling_direction(con, Direction::Right, px, ppt, out),
                ResizeDirection::Up => self.resize_tiling_direction(con, Direction::Up, px, ppt, out),
                ResizeDirection::Down => self.resize_tiling_direction(con, Direction::Down, px, ppt, out),
            };
            if !resized {
                return out.error("Cannot resize.");
            }
        }
        out.ok();
    }

    /// Grows a floating container by `px` towards `direction` (`width`/`height` grow to the right/bottom),
    /// within the size limits (i3's `cmd_resize_floating`).
    fn resize_floating(&mut self, fc: ConId, direction: ResizeDirection, px: i32) {
        let old = self.get(fc).rect;
        let vertical = matches!(direction, ResizeDirection::Up | ResizeDirection::Down | ResizeDirection::Height);
        {
            let r = &mut self.get_mut(fc).rect;
            if vertical {
                r.height += px;
            } else {
                r.width += px;
            }
        }
        self.floating_check_size(fc);
        let r = self.get(fc).rect;
        if r == old {
            return;
        }
        self.floating_decided(fc, true);
        match direction {
            ResizeDirection::Up => self.get_mut(fc).rect.y -= r.height - old.height,
            ResizeDirection::Left => self.get_mut(fc).rect.x -= r.width - old.width,
            _ => {}
        }
        self.mark_scratchpad_changed(fc);
    }

    /// Moves the edge between the container and its neighbour in `direction` (i3's
    /// `cmd_resize_tiling_direction`); `ppt` wins over `px` when both are given.
    fn resize_tiling_direction(
        &mut self,
        con: ConId,
        direction: Direction,
        px: i64,
        ppt: i64,
        out: &mut CommandOutcome,
    ) -> bool {
        let (first, second) = self.resize_participants(con, direction, false);
        let Some(second) = second else {
            out.error("No second container found in this direction.");
            return false;
        };
        let px = if ppt != 0 { 0 } else { px };
        self.resize_neighboring_cons(first, second, px as i32, ppt as i32)
    }

    /// i3's `resize_neighboring_cons`: `first` grows by `px` or `ppt` at the expense of `second`, unless
    /// either would end up smaller than one pixel.
    pub(crate) fn resize_neighboring_cons(&mut self, first: ConId, second: ConId, px: i32, ppt: i32) -> bool {
        let parent = self.get(first).parent.unwrap();
        let delta = if ppt != 0 {
            ppt as f64 / 100.0
        } else {
            let size = self.size_in_orientation(parent);
            if size <= 0 {
                return false;
            }
            px as f64 / size as f64
        };
        let new_first = self.get(first).percent + delta;
        let new_second = self.get(second).percent - delta;
        if new_first < self.percent_for_1px(first) || new_second < self.percent_for_1px(second) {
            return false;
        }
        self.get_mut(first).percent = new_first;
        self.get_mut(second).percent = new_second;
        self.fix_percent(parent);
        true
    }

    /// i3's `cmd_resize_tiling_width_height`: grows the container by `ppt` (or `px` converted to a share of
    /// its parent) and shrinks all its siblings evenly.
    fn resize_tiling_width_height(
        &mut self,
        con: ConId,
        width: bool,
        px: i32,
        ppt: f64,
        out: &mut CommandOutcome,
    ) -> bool {
        let direction = if width { Direction::Left } else { Direction::Down };
        let (current, second) = self.resize_participants(con, direction, true);
        if second.is_none() {
            out.error("Failed to find appropriate tiling containers for resize operation");
            return false;
        }
        let parent = self.get(current).parent.unwrap();
        let children = self.get(parent).nodes.clone();
        let default_percent = 1.0 / children.len() as f64;
        for &child in &children {
            if self.get(child).percent == 0.0 {
                self.get_mut(child).percent = default_percent;
            }
        }
        let ppt = if ppt != 0.0 {
            ppt
        } else {
            let size = self.size_in_orientation(parent);
            if size <= 0 {
                out.error("Not resizing, container would end with less than 1px");
                return false;
            }
            px as f64 / size as f64
        };
        let new_current = self.get(current).percent + ppt;
        let subtract = ppt / (children.len() - 1) as f64;
        if ppt < 0.0 && new_current < self.percent_for_1px(current) {
            out.error("Not resizing, container would end with less than 1px");
            return false;
        }
        if subtract >= 0.0 {
            for &child in children.iter().filter(|&&c| c != current) {
                let remaining = self.get(child).percent - subtract;
                if remaining < self.percent_for_1px(child) {
                    out.error(format!(
                        "Not resizing, already at minimum size (child {} would end up with a size of {remaining:.0}",
                        child.0
                    ));
                    return false;
                }
            }
        }
        self.get_mut(current).percent = new_current;
        for &child in children.iter().filter(|&&c| c != current) {
            self.get_mut(child).percent -= subtract;
        }
        true
    }

    /// `resize set [width] <w> [px|ppt] [height] <h> [px|ppt]`; 0 keeps a dimension.
    pub(super) fn cmd_resize_set(
        &mut self,
        ctx: &Ctx,
        (width, width_unit): (i64, Unit),
        (height, height_unit): (i64, Unit),
        out: &mut CommandOutcome,
    ) {
        if width < 0 || height < 0 {
            return out.error("Dimensions cannot be negative.");
        }
        let Some(targets) = self.targets(ctx, out) else { return };
        let mut success = true;
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            if let Some(fc) = self.floating_con_of(con) {
                let output = self.output_of(fc).map(|o| self.output_rect(o)).unwrap_or_default();
                let size = |value: i64, unit: Unit, current: i32, output: i32| match (value, unit) {
                    (0, _) => current,
                    (v, Unit::Ppt) => (output as f64 * (v as f64 / 100.0)) as i32,
                    (v, Unit::Px) => v as i32,
                };
                let r = self.get(fc).rect;
                let w = size(width, width_unit, r.width, output.width);
                let h = size(height, height_unit, r.height, output.height);
                self.floating_resize(fc, w, h);
                continue;
            }
            if width > 0 {
                success &= self.resize_set_tiling(con, true, width_unit == Unit::Ppt, width, out);
            }
            if height > 0 {
                success &= self.resize_set_tiling(con, false, height_unit == Unit::Ppt, height, out);
            }
        }
        out.result(success);
    }

    /// i3's `resize_set_tiling`: resizes the container that can change size in that orientation to `size`.
    fn resize_set_tiling(
        &mut self,
        con: ConId,
        width: bool,
        is_ppt: bool,
        size: i64,
        out: &mut CommandOutcome,
    ) -> bool {
        let direction = if width { Direction::Left } else { Direction::Down };
        let (target, _) = self.resize_participants(con, direction, true);
        let (px, ppt) = if is_ppt {
            (0, size as f64 / 100.0 - self.get(target).percent)
        } else {
            let r = self.get(target).rect;
            ((size - if width { r.width } else { r.height } as i64) as i32, 0.0)
        };
        self.resize_tiling_width_height(target, width, px, ppt, out)
    }

    /// The share of its parent that is one pixel of `con` (one pixel plus the titlebar in vertical splits),
    /// the smallest a resize may leave (i3's `percent_for_1px`).
    fn percent_for_1px(&self, con: ConId) -> f64 {
        let parent = self.get(con).parent.unwrap();
        let size = self.size_in_orientation(parent);
        if size <= 0 {
            // A parent that was never laid out (behind a fullscreen window): i3 divides by zero and refuses
            // (i3/src/resize.c:131-136).
            return f64::INFINITY;
        }
        let vertical = self.get(parent).layout.navigation_orientation() == Orientation::Vertical;
        let min = if vertical { 1 + self.get(con).deco_rect.height } else { 1 };
        min as f64 / size as f64
    }

    /// Width for horizontal containers, height for vertical ones (i3's `con_rect_size_in_orientation`).
    fn size_in_orientation(&self, con: ConId) -> i32 {
        let c = self.get(con);
        if c.layout.navigation_orientation() == Orientation::Horizontal { c.rect.width } else { c.rect.height }
    }
}
