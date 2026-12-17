//! `mark`, `unmark` and `swap` (i3's `cmd_mark`, `cmd_unmark`, `cmd_swap`, `con_mark`, `con_unmark`,
//! `con_swap`). A mark names one container: setting it removes it from wherever it was. Marks are scoped
//! to an owner, so an agent's marks never clash with the user's.

use ri3_config::command::{MarkMode, SwapTarget};

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::event::Event;
use crate::tree::Tree;

impl Tree {
    /// `mark [--add|--replace] [--toggle] <mark>`: needs exactly one target.
    pub(super) fn cmd_mark(&mut self, ctx: &Ctx, mark: &str, mode: MarkMode, toggle: bool, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let con = match targets[..] {
            [] => return out.error("Given criteria don't match a window"),
            [con] => con,
            _ => return out.error("A mark must not be put onto more than one window"),
        };
        if toggle && self.get(con).marks.iter().any(|m| m == mark) {
            self.unmark(Some(con), Some(mark), ctx.owner);
        } else {
            self.mark(con, mark, mode, ctx.owner);
        }
        out.ok();
    }

    /// `unmark [<mark>]`: from the matched containers, or from all of the owner's containers without
    /// criteria.
    pub(super) fn cmd_unmark(&mut self, ctx: &Ctx, mark: Option<&str>, out: &mut CommandOutcome) {
        if !ctx.has_criteria() {
            self.unmark(None, mark, ctx.owner);
            return out.ok();
        }
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            self.unmark(Some(con), mark, ctx.owner);
        }
        out.ok();
    }

    /// i3's `con_mark`: takes the mark away from any other container, replaces the container's marks unless
    /// `Add`, and appends the mark.
    pub(crate) fn mark(&mut self, con: ConId, mark: &str, mode: MarkMode, owner: &Owner) {
        self.unmark(None, Some(mark), owner);
        if mode == MarkMode::Replace {
            while let Some(first) = self.get(con).marks.first().cloned() {
                self.unmark(Some(con), Some(&first), owner);
            }
        }
        self.get_mut(con).marks.push(mark.to_string());
        self.push_event(Event::window("mark", con));
    }

    /// i3's `con_unmark`: removes `mark` (all marks if `None`) from `con`, or from whichever of the owner's
    /// containers has it. Every removed mark sends a `mark` event.
    pub(crate) fn unmark(&mut self, con: Option<ConId>, mark: Option<&str>, owner: &Owner) {
        match mark {
            None => {
                let cons = match con {
                    Some(c) => vec![c],
                    None => self.cons_of(owner),
                };
                for c in cons {
                    while !self.get(c).marks.is_empty() {
                        self.get_mut(c).marks.remove(0);
                        self.push_event(Event::window("mark", c));
                    }
                }
            }
            Some(mark) => {
                let Some(c) = con.or_else(|| self.con_with_mark(mark, owner)) else { return };
                if let Some(i) = self.get(c).marks.iter().position(|m| m == mark) {
                    self.get_mut(c).marks.remove(i);
                    self.push_event(Event::window("mark", c));
                }
            }
        }
    }

    /// The owner's container with `mark` (i3's `con_by_mark`).
    pub(crate) fn con_with_mark(&self, mark: &str, owner: &Owner) -> Option<ConId> {
        self.cons_of(owner).into_iter().find(|&c| self.get(c).marks.iter().any(|m| m == mark))
    }

    /// `swap [container] [with] id|con_id|mark <arg>`: swaps the first target with another container.
    pub(super) fn cmd_swap(&mut self, ctx: &Ctx, target: &SwapTarget, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let Some(&first) = targets.first() else { return out.error("No match found for swapping.") };
        let owned = |c: ConId| self.try_get(c).is_some_and(|c| &c.owner == ctx.owner);
        let (mode, arg, other) = match target {
            SwapTarget::WindowId(None) => return out.error("Failed to parse the argument into a window id."),
            SwapTarget::ConId(None) => return out.error("Failed to parse the argument into a container id."),
            SwapTarget::WindowId(Some(id)) => {
                let found = self
                    .cons_of(ctx.owner)
                    .into_iter()
                    .find(|&c| self.get(c).window.as_ref().is_some_and(|w| w.x11_id.map(u64::from) == Some(*id)));
                ("id", id.to_string(), found)
            }
            SwapTarget::ConId(Some(id)) => ("con_id", id.to_string(), Some(ConId(*id)).filter(|&c| owned(c))),
            SwapTarget::Mark(mark) => ("mark", mark.clone(), self.con_with_mark(mark, ctx.owner)),
        };
        let Some(other) = other else { return out.error(format!("Could not find container for {mode} = {arg}")) };
        let swapped = self.swap(first, other, ctx.owner);
        out.result(swapped);
    }

    /// i3's `con_swap`: exchanges the places of two containers (neither containing the other), with their
    /// sizes, floating state and fullscreen modes. Focus stays where it was, or follows the focused one when
    /// they are on different workspaces.
    pub(crate) fn swap(&mut self, first: ConId, second: ConId, owner: &Owner) -> bool {
        if self.get(first).kind != ConKind::Con || self.get(second).kind != ConKind::Con || first == second {
            return false;
        }
        if self.has_ancestor(first, second) || self.has_ancestor(second, first) {
            return false;
        }
        let ws1 = self.workspace_of(first);
        let ws2 = self.workspace_of(second);
        let focused = self.focused(owner);
        let focused_ws = focused.and_then(|f| self.workspace_of(f));
        let inside = |c: ConId| focused.is_some_and(|f| f == c || self.has_ancestor(f, c));
        let restore_focus = if ws1 == ws2 && ws1 == focused_ws {
            focused
        } else if inside(first) {
            Some(second)
        } else if inside(second) {
            Some(first)
        } else {
            None
        };

        let p1 = self.get(first).parent.unwrap();
        let p2 = self.get(second).parent.unwrap();
        for list in [ConListKind::Nodes, ConListKind::Focus] {
            self.exchange_in_list(p1, first, p2, second, list);
        }
        self.get_mut(first).parent = Some(p2);
        self.get_mut(second).parent = Some(p1);
        let (a, b) = (self.get(first).clone(), self.get(second).clone());
        {
            let f = self.get_mut(first);
            f.floating = b.floating;
            f.rect = b.rect;
            f.window_rect = b.window_rect;
            f.percent = b.percent;
        }
        {
            let s = self.get_mut(second);
            s.floating = a.floating;
            s.rect = a.rect;
            s.window_rect = a.window_rect;
            s.percent = a.percent;
        }
        if let Some(f) = restore_focus {
            self.focus(f, owner);
        }
        for c in [first, second] {
            let urgent = self.get(c).urgent;
            self.set_urgent(c, urgent);
        }
        // Exchange fullscreen modes.
        let (mode1, mode2) = (a.fullscreen, b.fullscreen);
        for (con, mode) in [(second, mode1), (first, mode2)] {
            if mode == FullscreenMode::None {
                self.disable_fullscreen(con);
            } else {
                self.enable_fullscreen(con, mode, owner);
            }
        }
        self.fix_percent(p1);
        self.fix_percent(p2);
        true
    }

    /// Puts `second` where `first` was in `p1`'s list and `first` where `second` was in `p2`'s.
    fn exchange_in_list(&mut self, p1: ConId, first: ConId, p2: ConId, second: ConId, kind: ConListKind) {
        let i = kind.of(self.get_mut(p1)).iter().position(|&c| c == first);
        let j = kind.of(self.get_mut(p2)).iter().position(|&c| c == second);
        if let Some(i) = i {
            kind.of(self.get_mut(p1))[i] = second;
        }
        if let Some(j) = j {
            kind.of(self.get_mut(p2))[j] = first;
        }
    }
}

/// Which child list of a container to update.
#[derive(Clone, Copy)]
enum ConListKind {
    Nodes,
    Focus,
}

impl ConListKind {
    fn of(self, con: &mut Con) -> &mut Vec<ConId> {
        match self {
            ConListKind::Nodes => &mut con.nodes,
            ConListKind::Focus => &mut con.focus,
        }
    }
}
