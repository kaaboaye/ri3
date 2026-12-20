//! Moving containers to another place in the tree: `move … to workspace|output|mark` (i3's
//! `_con_move_to_con`, `con_move_to_workspace`, `con_move_to_target`, `con_move_to_output`).

use ri3_config::command::RelativeWorkspace;

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::event::Event;
use crate::tree::Tree;

impl Tree {
    /// `move … workspace next|prev|next_on_output|prev_on_output|current`.
    pub(super) fn cmd_move_con_to_workspace(&mut self, ctx: &Ctx, which: RelativeWorkspace, out: &mut CommandOutcome) {
        let Some(targets) = self.movable_targets(ctx, out) else { return };
        let Some(current) = self.focused(ctx.owner).and_then(|f| self.workspace_of(f)) else {
            return out.error("Not on a workspace");
        };
        let Some(ws) = self.relative_workspace(current, which, ctx.owner) else {
            return out.error("No workspace found");
        };
        self.move_all_to_workspace(&targets, ws, ctx.owner);
        out.ok();
    }

    /// `move … workspace back_and_forth`.
    pub(super) fn cmd_move_con_to_workspace_back_and_forth(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        let Some(ws) = self.back_and_forth_workspace(ctx.owner) else {
            return out.error("No workspace was previously active.");
        };
        let Some(targets) = self.targets(ctx, out) else { return };
        self.move_all_to_workspace(&targets, ws, ctx.owner);
        out.ok();
    }

    /// `move [--no-auto-back-and-forth] … workspace <name>`.
    pub(super) fn cmd_move_con_to_workspace_name(
        &mut self,
        ctx: &Ctx,
        name: &str,
        no_auto_back_and_forth: bool,
        out: &mut CommandOutcome,
    ) {
        if name.get(..2).is_some_and(|p| p == "__") {
            return out.error(format!("You cannot move containers to i3-internal workspaces (\"{name}\")."));
        }
        let Some(targets) = self.movable_targets(ctx, out) else { return };
        let mut ws = self.get_or_create_workspace(name, ctx.owner);
        if !no_auto_back_and_forth {
            ws = self.maybe_auto_back_and_forth(ws, ctx.owner);
        }
        self.move_all_to_workspace(&targets, ws, ctx.owner);
        out.ok();
    }

    /// `move [--no-auto-back-and-forth] … workspace number <name>`.
    pub(super) fn cmd_move_con_to_workspace_number(
        &mut self,
        ctx: &Ctx,
        number: Option<u32>,
        name: &str,
        no_auto_back_and_forth: bool,
        out: &mut CommandOutcome,
    ) {
        let Some(targets) = self.movable_targets(ctx, out) else { return };
        let Some(number) = number else { return out.error(format!("Could not parse number \"{name}\"")) };
        let mut ws = match self.workspace_numbered(ctx.owner, number as i32) {
            Some(ws) => ws,
            None => self.get_or_create_workspace(name, ctx.owner),
        };
        if !no_auto_back_and_forth {
            ws = self.maybe_auto_back_and_forth(ws, ctx.owner);
        }
        self.move_all_to_workspace(&targets, ws, ctx.owner);
        out.ok();
    }

    /// `move … to output <outputs…>` and `move workspace to output <outputs…>`.
    pub(super) fn cmd_move_con_to_output(
        &mut self,
        ctx: &Ctx,
        names: &[String],
        workspace: bool,
        out: &mut CommandOutcome,
    ) {
        let Some(targets) = self.targets(ctx, out) else { return };
        if names.is_empty() {
            return out.error("At least one output must be specified");
        }
        let mut success = false;
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            let Some(ws) = self.workspace_of(con).filter(|&ws| !self.get(ws).is_internal()) else { continue };
            let Some(current) = self.output_of(ws) else { continue };
            let Some(output) = self.output_from_list(names, current, ctx.owner) else { continue };
            if workspace {
                self.workspace_move_to_output(ws, output, ctx.owner);
            } else {
                self.move_con_to_output(con, output, true, ctx.owner);
            }
            success = true;
        }
        if success { out.ok() } else { out.error("No output matched") }
    }

    /// `move … to mark <mark>`.
    pub(super) fn cmd_move_con_to_mark(&mut self, ctx: &Ctx, mark: &str, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let mut success = true;
        for con in targets {
            if self.exists(con) {
                success &= self.move_con_to_mark(con, mark, ctx.owner);
            }
        }
        out.result(success);
    }

    /// i3's `CHECK_MOVE_CON_TO_WORKSPACE`: the targets without empty workspaces, or an error.
    fn movable_targets(&self, ctx: &Ctx, out: &mut CommandOutcome) -> Option<Vec<ConId>> {
        let targets = self.targets(ctx, out)?;
        if targets.is_empty() {
            out.error("Nothing to move: specified criteria don't match any window");
            return None;
        }
        let movable: Vec<ConId> = targets
            .into_iter()
            .filter(|&c| self.get(c).kind != ConKind::Workspace || self.get(c).has_children())
            .collect();
        if movable.is_empty() {
            out.error("Nothing to move: workspace empty");
            return None;
        }
        Some(movable)
    }

    fn move_all_to_workspace(&mut self, targets: &[ConId], ws: ConId, owner: &Owner) {
        for &con in targets {
            if self.exists(con) && self.exists(ws) {
                self.move_con_to_workspace(con, ws, true, false, owner);
            }
        }
    }

    /// Moves `con` next to the focused container of `ws` (i3's `con_move_to_workspace`).
    pub(crate) fn move_con_to_workspace(
        &mut self,
        con: ConId,
        ws: ConId,
        fix_coordinates: bool,
        ignore_focus: bool,
        owner: &Owner,
    ) -> bool {
        if self.workspace_of(con) == Some(ws) {
            return false;
        }
        let target = self.descend_focused_for(ws, owner);
        self.move_con_to_con(con, target, true, fix_coordinates, ignore_focus, owner)
    }

    /// Moves `con` to the focused container of the visible workspace on `output` (i3's
    /// `con_move_to_output`).
    pub(crate) fn move_con_to_output(&mut self, con: ConId, output: ConId, fix_coordinates: bool, owner: &Owner) {
        if let Some(ws) = self.visible_workspace(output) {
            self.move_con_to_workspace(con, ws, fix_coordinates, false, owner);
        }
    }

    /// Moves `con` to the container with `mark` (i3's `con_move_to_mark`).
    pub(crate) fn move_con_to_mark(&mut self, con: ConId, mark: &str, owner: &Owner) -> bool {
        let Some(target) = self.con_with_mark(mark, owner) else { return false };
        self.move_con_to_target(con, target, owner)
    }

    /// i3's `con_move_to_target`: into the scratchpad, onto the workspace of a floating or empty-workspace
    /// target, or right after the target (after the focused child of a split container).
    pub(crate) fn move_con_to_target(&mut self, con: ConId, mut target: ConId, owner: &Owner) -> bool {
        if self.workspace_of(target) == Some(self.scratch_workspace) {
            self.scratchpad_move(con, owner);
            return true;
        }
        if self.get(target).floating.is_on() {
            if let Some(ws) = self.workspace_of(target) {
                self.move_con_to_workspace(con, ws, true, false, owner);
            }
            return true;
        }
        if self.get(target).kind == ConKind::Workspace && self.get(target).is_leaf() {
            self.move_con_to_workspace(con, target, true, false, owner);
            return true;
        }
        if self.get(target).is_split() {
            target = *self.get(target).focus.first().unwrap();
        }
        if con == target || self.has_ancestor(target, con) {
            return false;
        }
        self.move_con_to_con(con, target, false, true, false, owner)
    }

    /// i3's `_con_move_to_con`: re-attaches `con` (its floating container if it floats, all its children if it
    /// is a workspace) next to `target`: after the focused container of `target`'s parent when
    /// `behind_focused`, else right after `target`. Unless `ignore_focus`, the owner keeps its focused
    /// workspace, focus inside the source workspace moves on, and the moved container becomes the focused one
    /// on the target workspace.
    pub(crate) fn move_con_to_con(
        &mut self,
        con: ConId,
        target: ConId,
        behind_focused: bool,
        fix_coordinates: bool,
        ignore_focus: bool,
        owner: &Owner,
    ) -> bool {
        let mut orig_target = target;
        let Some(target_ws) = self.workspace_of(target) else { return false };
        if !ignore_focus && !self.fullscreen_permits_focusing(target_ws, owner) {
            return false;
        }
        let mut con = if self.get(con).floating.is_on() { self.get(con).parent.unwrap() } else { con };
        let Some(source_ws) = self.workspace_of(con) else { return false };

        if self.get(con).kind == ConKind::Workspace {
            if source_ws != target_ws {
                // Loop like i3's `while (!TAILQ_EMPTY(&source_ws->floating_head))`: moving a focused sticky
                // window triggers `show_workspace(source_ws)` which pulls it back once, and the second pass
                // (with the workspace itself focused) moves it cleanly without re-triggering sticky push.
                let mut limit = self.get(source_ws).floating_nodes.len() * 2 + 1;
                while let Some(&fc) = self.get(source_ws).floating_nodes.first() {
                    if limit == 0 || !self.move_con_to_workspace(fc, target_ws, true, false, owner) {
                        break;
                    }
                    limit -= 1;
                }
            }
            match self.workspace_encapsulate(con) {
                Some(wrapped) => con = wrapped,
                None => return false,
            }
        }

        let urgent = self.get(con).urgent;
        // Focusing the moved window can clear its urgency before we refresh the old workspace.
        let had_urgent_child = self.has_urgent_child(con);
        let current_ws = self.focused(owner).and_then(|f| self.workspace_of(f));
        let source_output = self.output_of(con);
        let dest_output = self.output_of(target_ws);

        let mut focus_next = None;
        if !ignore_focus && Some(source_ws) == current_ws && target_ws != source_ws {
            let next = self.descend_focused_for(source_ws, owner);
            focus_next = if next == con || self.has_ancestor(next, con) { self.next_focused(con) } else { Some(next) };
        }

        let mut target = target;
        if self.get(target).kind != ConKind::Workspace {
            target = self.get(target).parent.unwrap();
        }
        if self.get(target).kind == ConKind::FloatingCon {
            orig_target = target;
            target = self.get(target).parent.unwrap();
        }
        if self.get(con).kind == ConKind::FloatingCon {
            target = target_ws;
        }

        if source_output != dest_output
            && fix_coordinates
            && self.get(con).kind == ConKind::FloatingCon
            && let (Some(from), Some(to)) = (source_output, dest_output)
        {
            let (from, to) = (self.output_rect(from), self.output_rect(to));
            self.floating_fix_coordinates(con, from, to);
        }

        // A fullscreen container moving onto a workspace with another one ends that one's fullscreen.
        let mut fullscreen = self.fullscreen_con(target_ws, FullscreenMode::Output);
        let con_has_fullscreen = self.get(con).fullscreen != FullscreenMode::None
            || self.fullscreen_con(con, FullscreenMode::Global).is_some()
            || self.fullscreen_con(con, FullscreenMode::Output).is_some();
        if let Some(fs) = fullscreen.filter(|_| con_has_fullscreen) {
            self.disable_fullscreen(fs);
            fullscreen = None;
        }

        let parent = self.get(con).parent.unwrap();
        self.detach(con);
        let previous = (!behind_focused).then_some(orig_target);
        self.attach_after(con, target, previous, !behind_focused);
        self.fix_percent(parent);
        self.get_mut(con).percent = 0.0;
        let new_parent = self.get(con).parent.unwrap();
        self.fix_percent(new_parent);

        if !ignore_focus && !self.get(target_ws).is_internal() && fullscreen.is_none() {
            let old_focus_ws = dest_output.and_then(|o| self.visible_workspace(o));
            let old_focus = self.focused(owner);
            let leaf = self.descend_focused_for(con, owner);
            self.activate(leaf, owner);
            self.show_workspace_next(target_ws);
            match old_focus {
                Some(old) if old_focus_ws == current_ws && self.get(old).kind != ConKind::Workspace => {
                    self.activate(old, owner);
                }
                _ => {
                    let focused_ws = self.focused(owner).and_then(|f| self.workspace_of(f));
                    if let Some(ws) = old_focus_ws.filter(|&w| Some(w) != focused_ws) {
                        let back = self.descend_focused_for(ws, owner);
                        self.focus(back, owner);
                    }
                }
            }
        }
        if !ignore_focus && let Some(ws) = current_ws.filter(|&w| self.exists(w)) {
            self.show_workspace(ws, owner);
        }
        if let Some(next) = focus_next.filter(|&n| self.exists(n)) {
            let leaf = self.descend_focused_for(next, owner);
            self.activate(leaf, owner);
        }
        if urgent {
            if self.exists(source_ws) {
                self.update_workspace_urgency(source_ws);
            }
            self.set_urgent(con, true);
        } else if had_urgent_child {
            // A floating container wrapping an urgent window (e.g. `move scratchpad`) is not itself marked urgent;
            // still refresh workspace urgency so the old workspace does not keep a stale urgent flag.
            if self.exists(source_ws) {
                self.update_workspace_urgency(source_ws);
            }
            if !self.get(target_ws).is_internal() {
                self.update_workspace_urgency(target_ws);
            }
        }
        self.on_remove_child(parent);
        self.push_event(Event::window("move", con));
        true
    }
}
