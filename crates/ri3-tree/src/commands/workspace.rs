//! Workspace commands (i3's `cmd_workspace*`, `cmd_rename_workspace`) and the workspace logic behind them
//! (`workspace_next`/`prev`, back-and-forth, `workspace_move_to_output`, encapsulating a workspace's
//! children). Each owner has its own workspace names and numbers.

use ri3_config::command::RelativeWorkspace;

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::event::Event;
use crate::tree::Tree;

impl Tree {
    /// `workspace next|prev|next_on_output|prev_on_output`.
    pub(super) fn cmd_workspace(&mut self, ctx: &Ctx, which: RelativeWorkspace, out: &mut CommandOutcome) {
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        self.disable_global_fullscreen(ctx.owner);
        let Some(current) = self.workspace_of(focused) else { return out.error("Not on a workspace") };
        match self.relative_workspace(current, which, ctx.owner) {
            Some(ws) => {
                self.show_workspace(ws, ctx.owner);
                out.ok();
            }
            None => out.error("No workspace found"),
        }
    }

    /// `workspace [--no-auto-back-and-forth] number <name>`: the owner's first workspace with that number, or
    /// a new one called `name`.
    pub(super) fn cmd_workspace_number(
        &mut self,
        ctx: &Ctx,
        number: Option<u32>,
        name: &str,
        no_auto_back_and_forth: bool,
        out: &mut CommandOutcome,
    ) {
        if self.focused_or_error(ctx, out).is_none() {
            return;
        }
        self.disable_global_fullscreen(ctx.owner);
        let Some(number) = number else {
            return out.error(format!("Could not parse initial part of \"{name}\" as a number."));
        };
        let Some(ws) = self.workspace_numbered(ctx.owner, number as i32) else {
            let ws = self.get_or_create_workspace(name, ctx.owner);
            self.show_workspace(ws, ctx.owner);
            return out.ok();
        };
        let ws_name = self.get(ws).name().to_string();
        if no_auto_back_and_forth || !self.maybe_back_and_forth(&ws_name, ctx.owner) {
            self.show_workspace(ws, ctx.owner);
        }
        out.ok();
    }

    /// `workspace [--no-auto-back-and-forth] <name>`.
    pub(super) fn cmd_workspace_name(
        &mut self,
        ctx: &Ctx,
        name: &str,
        no_auto_back_and_forth: bool,
        out: &mut CommandOutcome,
    ) {
        if is_internal_name(name) {
            return out.error(format!("You cannot switch to the i3-internal workspaces (\"{name}\")."));
        }
        if self.focused_or_error(ctx, out).is_none() {
            return;
        }
        self.disable_global_fullscreen(ctx.owner);
        if no_auto_back_and_forth || !self.maybe_back_and_forth(name, ctx.owner) {
            let ws = self.get_or_create_workspace(name, ctx.owner);
            self.show_workspace(ws, ctx.owner);
        }
        out.ok();
    }

    /// `workspace back_and_forth`.
    pub(super) fn cmd_workspace_back_and_forth(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        if self.focused_or_error(ctx, out).is_none() {
            return;
        }
        self.disable_global_fullscreen(ctx.owner);
        self.workspace_back_and_forth(ctx.owner);
        out.ok();
    }

    /// `rename workspace [<old>] to <new>`: renames, re-sorts and moves the workspace to its assigned output,
    /// keeping focus and visibility.
    pub(super) fn cmd_rename_workspace(
        &mut self,
        ctx: &Ctx,
        old_name: Option<&str>,
        new_name: &str,
        out: &mut CommandOutcome,
    ) {
        if is_internal_name(new_name) {
            return out
                .error(format!("Cannot rename workspace to \"{new_name}\": names starting with __ are i3-internal."));
        }
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        let workspace = match old_name {
            Some(name) => self.workspace_named(ctx.owner, name),
            None => self.workspace_of(focused),
        };
        let Some(ws) = workspace else {
            return out.error(format!("Old workspace \"{}\" not found", old_name.unwrap_or_default()));
        };
        if self.workspace_named(ctx.owner, new_name).is_some_and(|other| other != ws) {
            return out.error(format!("New workspace \"{new_name}\" already exists"));
        }
        let old = self.get(ws).name().to_string();
        {
            let w = self.get_mut(ws);
            w.name = Some(new_name.to_string());
            w.num = workspace_number(new_name);
        }

        // Re-attach so the workspaces stay sorted by number.
        let was_visible = self.is_visible_workspace(ws);
        let content = self.get(ws).parent.unwrap();
        self.detach(ws);
        self.attach(ws, content, false);
        if was_visible {
            self.show_workspace_on_output(ws);
        }
        self.push_event(Event::workspace("rename", Some(ws), None));

        if let Some(output) = self.output_assigned_to(new_name, workspace_number(new_name), ctx.owner) {
            self.workspace_move_to_output(ws, output, ctx.owner);
        }
        if self.exists(focused) {
            if let Some(focused_ws) = self.workspace_of(focused) {
                self.show_workspace(focused_ws, ctx.owner);
            }
            self.focus(focused, ctx.owner);
        }
        if self.previous_workspace.get(ctx.owner) == Some(&old) {
            self.previous_workspace.insert(ctx.owner.clone(), new_name.to_string());
        }
        out.ok();
    }

    /// Leaves the owner's fullscreen-across-outputs mode before switching workspaces.
    pub(crate) fn disable_global_fullscreen(&mut self, owner: &Owner) {
        if let Some(fs) =
            self.fullscreen_con(self.root, FullscreenMode::Global).filter(|&f| &self.get(f).owner == owner)
        {
            self.disable_fullscreen(fs);
        }
    }

    /// If `name` is the focused workspace, switches back and forth when `workspace_auto_back_and_forth` is
    /// on and returns true: the caller must not switch then (i3's `maybe_back_and_forth`).
    fn maybe_back_and_forth(&mut self, name: &str, owner: &Owner) -> bool {
        let current = self.focused(owner).and_then(|f| self.workspace_of(f));
        if current.is_none_or(|ws| self.get(ws).name() != name) {
            return false;
        }
        if self.settings.workspace_auto_back_and_forth {
            self.workspace_back_and_forth(owner);
        }
        true
    }

    /// `ws`, or the previous workspace if `ws` is the focused one and `workspace_auto_back_and_forth` is on
    /// (i3's `maybe_auto_back_and_forth_workspace`).
    pub(crate) fn maybe_auto_back_and_forth(&mut self, ws: ConId, owner: &Owner) -> ConId {
        if !self.settings.workspace_auto_back_and_forth {
            return ws;
        }
        let current = self.focused(owner).and_then(|f| self.workspace_of(f));
        if current == Some(ws) {
            return self.back_and_forth_workspace(owner).unwrap_or(ws);
        }
        ws
    }

    fn workspace_back_and_forth(&mut self, owner: &Owner) {
        if let Some(ws) = self.back_and_forth_workspace(owner) {
            self.show_workspace(ws, owner);
        }
    }

    /// The previously focused workspace, re-created if it was closed (i3's `workspace_back_and_forth_get`).
    pub(crate) fn back_and_forth_workspace(&mut self, owner: &Owner) -> Option<ConId> {
        let name = self.previous_workspace.get(owner)?.clone();
        Some(self.get_or_create_workspace(&name, owner))
    }

    /// The workspace `which` names relative to `current` (i3's `workspace_next`, `workspace_prev`,
    /// `workspace_next_on_output`, `workspace_prev_on_output`): numbered workspaces in number order, then
    /// named ones in output order, wrapping around.
    pub(crate) fn relative_workspace(&self, current: ConId, which: RelativeWorkspace, owner: &Owner) -> Option<ConId> {
        let per_output: Vec<Vec<ConId>> = match which {
            RelativeWorkspace::NextOnOutput | RelativeWorkspace::PrevOnOutput => {
                vec![self.get(self.get(current).parent?).nodes.clone()]
            }
            _ => self.outputs_of(owner).into_iter().map(|o| self.get(self.output_content(o)).nodes.clone()).collect(),
        };
        match which {
            RelativeWorkspace::Next => self.workspace_next(current, &per_output),
            RelativeWorkspace::Prev => self.workspace_prev(current, &per_output),
            RelativeWorkspace::NextOnOutput => self.workspace_next_on_output(current, &per_output[0]),
            RelativeWorkspace::PrevOnOutput => self.workspace_prev_on_output(current, &per_output[0]),
            RelativeWorkspace::Current => Some(current),
        }
    }

    fn sibling_workspace(&self, ws: ConId, backwards: bool) -> Option<ConId> {
        let nodes = &self.get(self.get(ws).parent?).nodes;
        let i = nodes.iter().position(|&c| c == ws)?;
        if backwards { i.checked_sub(1).map(|j| nodes[j]) } else { nodes.get(i + 1).copied() }
    }

    fn workspace_next(&self, current: ConId, per_output: &[Vec<ConId>]) -> Option<ConId> {
        let num = |c: ConId| self.get(c).num;
        let cur = num(current);
        let (mut next, mut first, mut first_opposite) = (None, None::<ConId>, None::<ConId>);
        let mut found = false;
        if cur == -1 {
            if let Some(n) = self.sibling_workspace(current, false) {
                return Some(n);
            }
            for &child in per_output.iter().flatten() {
                if first.is_none() {
                    first = Some(child);
                }
                if first_opposite.is_none_or(|f| num(child) != -1 && num(child) < num(f)) {
                    first_opposite = Some(child);
                }
                if child == current {
                    found = true;
                } else if num(child) == -1 && found {
                    return Some(child);
                }
            }
        } else {
            for workspaces in per_output {
                for &child in workspaces {
                    if first.is_none_or(|f| num(child) != -1 && num(child) < num(f)) {
                        first = Some(child);
                    }
                    if first_opposite.is_none() && num(child) == -1 {
                        first_opposite = Some(child);
                    }
                    if num(child) == -1 {
                        break;
                    }
                    if cur < num(child) && next.is_none_or(|n| num(child) < num(n)) {
                        next = Some(child);
                    }
                    if child == current {
                        found = true;
                    } else if found && cur == num(child) {
                        return Some(child);
                    }
                }
            }
        }
        next.or(first_opposite).or(first)
    }

    fn workspace_prev(&self, current: ConId, per_output: &[Vec<ConId>]) -> Option<ConId> {
        let num = |c: ConId| self.get(c).num;
        let cur = num(current);
        let (mut prev, mut last, mut first_opposite) = (None, None::<ConId>, None::<ConId>);
        let mut found = false;
        if cur == -1 {
            prev = self.sibling_workspace(current, true).filter(|&p| num(p) == -1);
            if prev.is_none() {
                for &child in per_output.iter().rev().flat_map(|ws| ws.iter().rev()) {
                    if last.is_none() {
                        last = Some(child);
                    }
                    if first_opposite.is_none_or(|f| num(child) != -1 && num(child) > num(f)) {
                        first_opposite = Some(child);
                    }
                    if child == current {
                        found = true;
                    } else if num(child) == -1 && found {
                        return Some(child);
                    }
                }
            }
        } else {
            for &child in per_output.iter().rev().flat_map(|ws| ws.iter().rev()) {
                if last.is_none_or(|l| num(child) != -1 && num(l) < num(child)) {
                    last = Some(child);
                }
                if first_opposite.is_none() && num(child) == -1 {
                    first_opposite = Some(child);
                }
                if num(child) == -1 {
                    continue;
                }
                if cur > num(child) && prev.is_none_or(|p| num(child) > num(p)) {
                    prev = Some(child);
                }
                if child == current {
                    found = true;
                } else if found && cur == num(child) {
                    return Some(child);
                }
            }
        }
        prev.or(first_opposite).or(last)
    }

    fn workspace_next_on_output(&self, current: ConId, workspaces: &[ConId]) -> Option<ConId> {
        let num = |c: ConId| self.get(c).num;
        let cur = num(current);
        let mut next = None;
        if cur == -1 {
            next = self.sibling_workspace(current, false);
        } else {
            let mut found = false;
            for &child in workspaces {
                if num(child) == -1 {
                    break;
                }
                if cur < num(child) && next.is_none_or(|n| num(child) < num(n)) {
                    next = Some(child);
                }
                if child == current {
                    found = true;
                } else if found && cur == num(child) {
                    return Some(child);
                }
            }
        }
        if next.is_none() {
            let mut found = false;
            for &child in workspaces {
                if child == current {
                    found = true;
                } else if num(child) == -1 && (cur != -1 || found) {
                    return Some(child);
                }
            }
        }
        if next.is_none() {
            for &child in workspaces {
                if next.is_none_or(|n| num(child) != -1 && num(child) < num(n)) {
                    next = Some(child);
                }
            }
        }
        next
    }

    fn workspace_prev_on_output(&self, current: ConId, workspaces: &[ConId]) -> Option<ConId> {
        let num = |c: ConId| self.get(c).num;
        let cur = num(current);
        let mut prev = None;
        if cur == -1 {
            prev = self.sibling_workspace(current, true).filter(|&p| num(p) == -1);
        } else {
            let mut found = false;
            for &child in workspaces.iter().rev() {
                if num(child) == -1 {
                    continue;
                }
                if cur > num(child) && prev.is_none_or(|p| num(child) > num(p)) {
                    prev = Some(child);
                }
                if child == current {
                    found = true;
                } else if found && cur == num(child) {
                    return Some(child);
                }
            }
        }
        if prev.is_none() {
            let mut found = false;
            for &child in workspaces.iter().rev() {
                if child == current {
                    found = true;
                } else if num(child) == -1 && (cur != -1 || found) {
                    return Some(child);
                }
            }
        }
        if prev.is_none() {
            for &child in workspaces.iter().rev() {
                if prev.is_none_or(|p| num(child) > num(p)) {
                    prev = Some(child);
                }
            }
        }
        prev
    }

    /// Moves a workspace to another of the owner's outputs (i3's `workspace_move_to_output`): the old output
    /// gets a replacement workspace if this was its last one, a visible workspace stays visible (and focused)
    /// on the new output, and the workspace the new output showed before is closed if it is empty.
    pub(crate) fn workspace_move_to_output(&mut self, ws: ConId, output: ConId, owner: &Owner) {
        let Some(current_output) = self.output_of(ws) else { return };
        let content = self.output_content(output);
        if self.get(ws).parent == Some(content) {
            return;
        }
        let previously_visible = self.visible_workspace(output);
        let was_visible = self.is_visible_workspace(ws);
        let old_content = self.get(ws).parent.unwrap();
        if self.get(old_content).nodes.len() == 1 {
            self.create_replacement_workspace(current_output, owner);
        }

        self.detach(ws);
        // Clear visibility before re-attaching so `content` never temporarily has two visible workspaces
        // (otherwise `show_workspace(ws)`'s `visible_workspace` check depends on workspace sort order).
        self.get_mut(ws).fullscreen = FullscreenMode::None;
        self.get_mut(ws).displaced = None;
        if was_visible && let Some(&next) = self.get(old_content).focus.first() {
            self.show_workspace(next, owner);
        }
        self.attach(ws, content, false);
        let (from, to) = (self.get(old_content).rect, self.get(content).rect);
        for fc in self.get(ws).floating_nodes.clone() {
            self.floating_fix_coordinates(fc, from, to);
        }
        self.push_event(Event::workspace("move", Some(ws), None));
        if was_visible {
            self.show_workspace(ws, owner);
        }
        if let Some(prev) = previously_visible.filter(|&p| self.exists(p) && self.get(content).nodes.contains(&p)) {
            self.on_remove_child(prev);
        }
    }

    /// A workspace for an output that is about to lose its last one: the first workspace assigned to it that
    /// does not exist yet (by number, if it has one), else the lowest free number (i3/src/workspace.c:1083-1112).
    pub(crate) fn create_replacement_workspace(&mut self, output: ConId, owner: &Owner) -> ConId {
        let assigned = self.settings.workspace_outputs.iter().map(|(name, _)| name.clone()).find(|name| {
            let triggers = self.output_assigned_to(name, -1, owner) == Some(output);
            let num = workspace_number(name);
            let exists = if num == -1 {
                self.workspace_named(owner, name).is_some()
            } else {
                self.workspace_numbered(owner, num).is_some()
            };
            triggers && !exists
        });
        let name = assigned.unwrap_or_else(|| self.free_workspace_number_for(output));
        self.create_workspace(&name, output)
    }

    /// Moves the workspace's tiling children into a new container with the workspace's layout, keeping their
    /// focus order (i3's `workspace_encapsulate`).
    pub(crate) fn workspace_encapsulate(&mut self, ws: ConId) -> Option<ConId> {
        if self.get(ws).nodes.is_empty() {
            return None;
        }
        let layout = self.get(ws).layout;
        let new = self.wrap_children(ws, layout);
        self.attach(new, ws, true);
        Some(new)
    }

    /// Moves all tiling children of `con` into a new detached container with `layout`, keeping their order
    /// and focus order (the first steps of i3's `workspace_encapsulate`, `ws_force_orientation` and
    /// `con_set_layout`).
    pub(crate) fn wrap_children(&mut self, con: ConId, layout: Layout) -> ConId {
        let new = self.new_con(ConKind::Con);
        let owner = self.get(con).owner.clone();
        {
            let c = self.get_mut(new);
            c.layout = layout;
            c.owner = owner;
        }
        let focus_order: Vec<ConId> =
            self.get(con).focus.iter().copied().filter(|&c| self.get(c).kind != ConKind::FloatingCon).collect();
        for child in self.get(con).nodes.clone() {
            self.detach(child);
            self.attach(child, new, true);
        }
        self.get_mut(new).focus = focus_order;
        new
    }

    /// Moves the workspace's children into a split container with the workspace's old layout and gives the
    /// workspace `orientation` (i3's `ws_force_orientation`).
    pub(crate) fn ws_force_orientation(&mut self, ws: ConId, orientation: Orientation) {
        let layout = self.get(ws).layout;
        let split = self.wrap_children(ws, layout);
        self.get_mut(ws).layout = Layout::split(orientation);
        self.attach(split, ws, false);
        self.fix_percent(ws);
    }
}

/// Names starting with `__` (case-insensitively) are reserved for i3's internal workspaces.
fn is_internal_name(name: &str) -> bool {
    name.get(..2).is_some_and(|p| p == "__")
}
