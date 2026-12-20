//! `focus …` commands and focus moves shared by other commands (i3's `cmd_focus*`, `tree_next`,
//! `level_up`/`level_down`, `con_activate_unblock`, `con_fullscreen_permits_focusing`).

use ri3_config::command::{FocusDirection, FocusLevel, FocusWindowMode, SiblingDirection};

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::render::Direction;
use crate::settings::FocusWrapping;
use crate::tree::Tree;

impl Tree {
    /// Focuses `con` and raises its floating container (i3's `con_activate`).
    pub(crate) fn activate(&mut self, con: ConId, owner: &Owner) {
        self.focus(con, owner);
        if let Some(fc) = self.floating_con_of(con) {
            self.raise_floating(fc);
        }
    }

    /// Focuses `con` wherever it is (i3's `con_activate_unblock`): leaves a fullscreen container that hides
    /// it and switches to its workspace.
    pub(crate) fn activate_unblock(&mut self, con: ConId, owner: &Owner) {
        let ws = self.workspace_of(con);
        let previous = self.focused(owner);
        if let Some(fs) = ws.and_then(|w| self.fullscreen_covering(w))
            && fs != con
            && !self.has_ancestor(con, fs)
        {
            self.disable_fullscreen(fs);
        }
        self.activate(con, owner);
        if let (Some(ws), Some(previous)) = (ws, previous)
            && Some(ws) != self.workspace_of(previous)
        {
            self.activate(previous, owner);
            self.show_workspace(ws, owner);
            self.activate(con, owner);
        }
    }

    /// Like [`Tree::descend_focused`], but stops at `owner`'s focused container (i3's `con_descend_focused`
    /// stops at the global focus, which matters when a split container is focused).
    pub(crate) fn descend_focused_for(&self, con: ConId, owner: &Owner) -> ConId {
        let focused = self.focused(owner);
        let mut next = con;
        while Some(next) != focused {
            match self.get(next).focus.first() {
                Some(&first) => next = first,
                None => break,
            }
        }
        next
    }

    /// i3's `con_descend_tiling_focused`: the focused tiling container in `con`, or `owner`'s focused container where
    /// the way down passes it.
    pub(crate) fn descend_tiling_focused_for(&self, con: ConId, owner: &Owner) -> ConId {
        let focused = self.focused(owner);
        let mut next = con;
        while Some(next) != focused {
            match self.get(next).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon) {
                Some(child) => next = child,
                None => break,
            }
        }
        next
    }

    /// Whether focusing `con` keeps the owner inside its fullscreen container (i3's
    /// `con_fullscreen_permits_focusing`): always outside fullscreen, for the fullscreen container itself
    /// and its descendants, and for other workspaces when the fullscreen is per output.
    pub(crate) fn fullscreen_permits_focusing(&self, con: ConId, owner: &Owner) -> bool {
        let Some(focused) = self.focused(owner) else { return true };
        let Some(fs) = self
            .ancestors(focused)
            .find(|&c| self.get(c).kind == ConKind::Workspace || self.fullscreen_mode(c) != FullscreenMode::None)
        else {
            return true;
        };
        if self.get(fs).kind == ConKind::Workspace || con == fs {
            return true;
        }
        if self.get(fs).fullscreen == FullscreenMode::Output && self.workspace_of(con) != self.workspace_of(fs) {
            return true;
        }
        self.has_ancestor(con, fs)
    }

    /// `[criteria] focus [workspace]`: focuses the matched containers (the last one wins), showing
    /// scratchpad windows; with `workspace`, only switches to their workspaces.
    pub(super) fn cmd_focus(&mut self, ctx: &Ctx, workspace: bool, out: &mut CommandOutcome) {
        let Some(matched) = ctx.matched else {
            return out.error("You have to specify which window/container should be focused");
        };
        let matched = match matched {
            Ok(m) => m.iter().copied().filter(|&c| self.exists(c)).collect::<Vec<_>>(),
            Err(e) => return out.error(format!("Invalid match: {e}")),
        };
        if matched.is_empty() {
            return out.error("No window matches given criteria");
        }
        for con in matched {
            if !self.exists(con) {
                continue;
            }
            let Some(ws) = self.workspace_of(con) else { continue };
            if ws == self.scratch_workspace && !workspace {
                self.scratchpad_show(Some(con), ctx.owner);
                break;
            }
            if workspace {
                let target = self.maybe_auto_back_and_forth(ws, ctx.owner);
                self.show_workspace(target, ctx.owner);
            } else {
                self.activate_unblock(con, ctx.owner);
            }
        }
        out.ok();
    }

    /// `focus left|right|up|down|prev|next` (i3's `cmd_focus_direction`): `prev`/`next` follow the
    /// orientation of the container's parent.
    pub(super) fn cmd_focus_direction(&mut self, ctx: &Ctx, direction: FocusDirection, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) || self.workspace_of(con).is_none_or(|ws| self.get(ws).is_internal()) {
                continue;
            }
            let direction = match direction {
                FocusDirection::Left => Direction::Left,
                FocusDirection::Right => Direction::Right,
                FocusDirection::Up => Direction::Up,
                FocusDirection::Down => Direction::Down,
                FocusDirection::Prev | FocusDirection::Next => {
                    let parent = self.get(con).parent.expect("workspace content without parent");
                    let orientation = self.get(parent).layout.navigation_orientation();
                    Direction::along(orientation, direction == FocusDirection::Prev)
                }
            };
            self.focus_next_in_direction(con, direction, ctx.owner);
        }
        out.ok();
    }

    /// i3's `tree_next`: moves focus from `con` to the next container in `direction`.
    fn focus_next_in_direction(&mut self, con: ConId, direction: Direction, owner: &Owner) {
        let Some(next) = self.next_in_direction(con, direction, owner) else { return };
        match self.get(next).kind {
            ConKind::Workspace => {
                // Prefer the focused tiling container unless a floating one is fullscreen.
                let mut focus = self.descend_focused(next);
                if self.get(focus).fullscreen == FullscreenMode::None {
                    let tiling = self.descend_tiling_focused(next);
                    if tiling != next {
                        focus = tiling;
                    }
                }
                self.show_workspace(next, owner);
                self.activate(focus, owner);
                return;
            }
            ConKind::FloatingCon => {
                // Raise it, keeping the relative stacking order of the others.
                let ws = self.get(next).parent.unwrap();
                let list = &mut self.get_mut(ws).floating_nodes;
                while list.last() != Some(&next) {
                    let last = list.pop().unwrap();
                    list.insert(0, last);
                }
            }
            _ => {}
        }
        if let Some(ws) = self.workspace_of(next) {
            self.show_workspace(ws, owner);
        }
        let leaf = self.descend_focused_for(next, owner);
        self.activate(leaf, owner);
    }

    /// i3's `get_tree_next`: the container focus moves to from `con` in `direction`, honouring
    /// `focus_wrapping` and fullscreen containers, or the visible workspace of the next output.
    fn next_in_direction(&self, con: ConId, direction: Direction, owner: &Owner) -> Option<ConId> {
        let backwards = direction.is_backwards();
        let orientation = direction.orientation();
        let wrapping = self.settings.focus_wrapping;
        let mut first_wrap = None;
        let mut con = con;

        if self.get(con).kind != ConKind::Workspace {
            while self.get(con).kind != ConKind::Workspace {
                match self.get(con).fullscreen {
                    FullscreenMode::Output => {
                        // Directional focus leaves an output fullscreen container on the workspace level.
                        con = self.workspace_of(con)?;
                        break;
                    }
                    FullscreenMode::Global => return first_wrap,
                    FullscreenMode::None => {}
                }
                let parent = self.get(con).parent?;
                if self.get(con).kind == ConKind::FloatingCon {
                    if orientation != Orientation::Horizontal {
                        return None;
                    }
                    let list = &self.get(parent).floating_nodes;
                    let i = list.iter().position(|&c| c == con)?;
                    let next = if backwards { i.checked_sub(1) } else { Some(i + 1).filter(|&j| j < list.len()) };
                    let wrapped = if backwards { list.len() - 1 } else { 0 };
                    return Some(list[next.unwrap_or(wrapped)]);
                }
                let p = self.get(parent);
                if p.nodes.len() > 1 && p.layout.navigation_orientation() == orientation {
                    let i = p.nodes.iter().position(|&c| c == con)?;
                    let next =
                        if backwards { i.checked_sub(1).map(|j| p.nodes[j]) } else { p.nodes.get(i + 1).copied() };
                    if let Some(next) = next.filter(|&n| self.fullscreen_permits_focusing(n, owner)) {
                        return Some(next);
                    }
                    let wrap = if backwards { *p.nodes.last().unwrap() } else { p.nodes[0] };
                    match wrapping {
                        FocusWrapping::Off => {}
                        FocusWrapping::On | FocusWrapping::Workspace => {
                            if first_wrap.is_none() && self.fullscreen_permits_focusing(wrap, owner) {
                                first_wrap = Some(wrap);
                            }
                        }
                        FocusWrapping::Force => {
                            if next.is_some() {
                                return None;
                            }
                            return self.fullscreen_permits_focusing(wrap, owner).then_some(wrap);
                        }
                    }
                }
                con = parent;
            }
            if wrapping == FocusWrapping::Workspace {
                return first_wrap;
            }
        }
        self.next_workspace_in_direction(con, direction, owner).or(first_wrap)
    }

    /// The visible workspace of the owner's next output in `direction` from the output `con` is on (i3's
    /// `get_tree_next_workspace`). Not while something is fullscreen across outputs.
    fn next_workspace_in_direction(&self, con: ConId, direction: Direction, owner: &Owner) -> Option<ConId> {
        if self.fullscreen_con(con, FullscreenMode::Global).is_some() {
            return None;
        }
        // The output under the container's center (i3 uses it for negative gaps); its own output before
        // the first layout pass.
        let rect = self.get(con).rect;
        let (x, y) = rect.center();
        let under = (rect.width > 0 && rect.height > 0).then(|| self.output_containing(x, y, owner)).flatten();
        let current = under.or_else(|| self.output_of(con))?;
        let next = self.output_next(direction, current, false, owner)?;
        self.visible_workspace(next)
    }

    /// `focus parent|child` (i3's `level_up`/`level_down`). Never leaves a fullscreen container upwards.
    pub(super) fn cmd_focus_level(&mut self, ctx: &Ctx, level: FocusLevel, out: &mut CommandOutcome) {
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        let success = match level {
            FocusLevel::Parent => {
                let parent = self.get(focused).parent;
                match parent {
                    Some(p) if self.fullscreen_permits_focusing(p, ctx.owner) => self.level_up(focused, ctx.owner),
                    _ => false,
                }
            }
            FocusLevel::Child => self.level_down(focused, ctx.owner),
        };
        out.result(success);
    }

    fn level_up(&mut self, focused: ConId, owner: &Owner) -> bool {
        let parent = self.get(focused).parent.unwrap();
        if self.get(parent).kind == ConKind::FloatingCon {
            let ws = self.get(parent).parent.unwrap();
            self.activate(ws, owner);
            return true;
        }
        if !matches!(self.get(parent).kind, ConKind::Con | ConKind::Workspace)
            || self.get(focused).kind == ConKind::Workspace
        {
            return false;
        }
        self.activate(parent, owner);
        true
    }

    fn level_down(&mut self, focused: ConId, owner: &Owner) -> bool {
        let Some(&first) = self.get(focused).focus.first() else { return false };
        let mut next = first;
        if self.get(next).kind == ConKind::FloatingCon {
            match self.get(next).focus.first() {
                Some(&child) => next = child,
                None => return false,
            }
        }
        self.activate(next, owner);
        true
    }

    /// `focus prev|next sibling`: the neighbouring container in the parent, even across orientations.
    pub(super) fn cmd_focus_sibling(&mut self, ctx: &Ctx, direction: SiblingDirection, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) || self.workspace_of(con).is_none_or(|ws| self.get(ws).is_internal()) {
                continue;
            }
            let Some(parent) = self.get(con).parent else { continue };
            let nodes = &self.get(parent).nodes;
            let Some(i) = nodes.iter().position(|&c| c == con) else { continue };
            let sibling = match direction {
                SiblingDirection::Prev => i.checked_sub(1).map(|j| nodes[j]),
                SiblingDirection::Next => nodes.get(i + 1).copied(),
            };
            let Some(next) = sibling.filter(|&n| self.fullscreen_permits_focusing(n, ctx.owner)) else { continue };
            if self.get(next).kind == ConKind::Workspace {
                self.show_workspace(next, ctx.owner);
                self.focus(next, ctx.owner);
            } else {
                self.activate(next, ctx.owner);
            }
        }
        out.ok();
    }

    /// `focus tiling|floating|mode_toggle`: the most recently focused tiling or floating container of the
    /// focused workspace.
    pub(super) fn cmd_focus_window_mode(&mut self, ctx: &Ctx, mode: FocusWindowMode, out: &mut CommandOutcome) {
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        let to_floating = match mode {
            FocusWindowMode::ModeToggle => self.floating_con_of(focused).is_none(),
            FocusWindowMode::Floating => true,
            FocusWindowMode::Tiling => false,
        };
        let Some(ws) = self.workspace_of(focused) else { return out.error("Not on a workspace") };
        let found =
            self.get(ws).focus.iter().copied().find(|&c| (self.get(c).kind == ConKind::FloatingCon) == to_floating);
        match found {
            Some(con) => {
                let leaf = self.descend_focused(con);
                self.activate_unblock(leaf, ctx.owner);
                out.ok();
            }
            None => out.error(format!(
                "Failed to find a {} container in workspace.",
                if to_floating { "floating" } else { "tiling" }
            )),
        }
    }

    /// `focus output <outputs…>`: shows the visible workspace of the next listed output.
    pub(super) fn cmd_focus_output(&mut self, ctx: &Ctx, names: &[String], out: &mut CommandOutcome) {
        if names.is_empty() {
            return out.error("At least one output must be specified");
        }
        let Some(targets) = self.targets(ctx, out) else { return };
        if targets.is_empty() {
            return out.ok();
        }
        let outside_internal = |c: ConId| self.workspace_of(c).is_some_and(|ws| !self.get(ws).is_internal());
        let Some(con) = targets.iter().copied().find(|&c| outside_internal(c)).or(self.focused(ctx.owner)) else {
            return out.error("No output matched");
        };
        let target = self.output_of(con).and_then(|current| self.output_from_list(names, current, ctx.owner));
        let Some(ws) = target.and_then(|o| self.visible_workspace(o)) else { return out.error("No output matched") };
        self.show_workspace(ws, ctx.owner);
        out.ok();
    }
}
