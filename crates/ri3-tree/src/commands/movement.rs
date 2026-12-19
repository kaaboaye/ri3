//! `move left|right|up|down` (i3's `cmd_move_direction` and `move.c`): floating windows move by pixels,
//! tiling containers swap with their neighbour, enter or leave split containers, or go to the next output.
//! Redundant split containers are flattened afterwards (`tree_flatten`).

use ri3_config::command::Unit;

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::event::Event;
use crate::render::Direction;
use crate::tree::Tree;

impl Tree {
    /// `move <direction> [<amount> [px|ppt]]`: floating windows move by the amount (ppt of the output size),
    /// tiling containers move in the tree.
    pub(super) fn cmd_move_direction(
        &mut self,
        ctx: &Ctx,
        direction: Direction,
        amount: i64,
        unit: Unit,
        out: &mut CommandOutcome,
    ) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            if self.get(con).floating.is_on() {
                let fc = self.get(con).parent.unwrap();
                let mut rect = self.get(fc).rect;
                let output = self.output_of(con).map(|o| self.output_rect(o)).unwrap_or_default();
                // Like i3, the sum is computed in floating point and truncated.
                let delta = |size: i32| match unit {
                    Unit::Ppt => size as f64 * (amount as f64 / 100.0),
                    Unit::Px => amount as f64,
                };
                let moved = |pos: i32, delta: f64| (pos as f64 + delta) as i32;
                match direction {
                    Direction::Left => rect.x = moved(rect.x, -delta(output.width)),
                    Direction::Right => rect.x = moved(rect.x, delta(output.width)),
                    Direction::Up => rect.y = moved(rect.y, -delta(output.height)),
                    Direction::Down => rect.y = moved(rect.y, delta(output.height)),
                }
                self.floating_reposition_now(fc, rect, ctx.owner);
            } else {
                self.tree_move(con, direction, ctx.owner);
            }
        }
        out.ok();
    }

    /// i3's `tree_move`: moves a tiling container one step in `direction` (floating windows move by pixels
    /// instead).
    pub(crate) fn tree_move(&mut self, con: ConId, direction: Direction, owner: &Owner) {
        let c = self.get(con);
        if matches!(c.kind, ConKind::Workspace | ConKind::FloatingCon) || c.fullscreen == FullscreenMode::Global {
            return;
        }
        let parent = c.parent.unwrap();
        if c.fullscreen == FullscreenMode::Output
            || (self.get(parent).kind == ConKind::Workspace && self.get(parent).nodes.len() == 1)
        {
            // The only container on its workspace: try the next output.
            self.move_to_output_directed(con, direction, owner);
            return;
        }

        let o = direction.orientation();
        let mut same_orientation = self.parent_with_orientation(con, o);
        loop {
            if same_orientation.is_none() {
                let ws = self.workspace_of(con).unwrap();
                if self.floating_con_of(con).is_some() {
                    self.attach_to_workspace(con, ws, direction);
                    return self.finish_move(con, owner);
                }
                self.ws_force_orientation(ws, o);
                same_orientation = self.parent_with_orientation(con, o);
            }

            let parent = self.get(con).parent.unwrap();
            if same_orientation == Some(parent) {
                // The easy case: the move is within this container.
                let nodes = &self.get(parent).nodes;
                let i = nodes.iter().position(|&n| n == con).unwrap();
                let swap = if direction.is_backwards() {
                    i.checked_sub(1).map(|j| nodes[j])
                } else {
                    nodes.get(i + 1).copied()
                };
                if let Some(swap) = swap {
                    if !self.get(swap).is_leaf() {
                        // Into the bordering branch.
                        let target = self.descend_direction(swap, direction);
                        let after = self.insert_after_target(target, direction);
                        self.insert_con_into(con, target, after);
                        return self.finish_move(con, owner);
                    }
                    let j = self.get(parent).nodes.iter().position(|&n| n == swap).unwrap();
                    self.get_mut(parent).nodes.swap(i, j);
                    self.push_event(Event::window("move", con));
                    return;
                }
                if Some(parent) == self.workspace_of(con) {
                    self.move_to_output_directed(con, direction, owner);
                    return;
                }
                same_orientation = self.parent_with_orientation(parent, o);
            }
            if same_orientation.is_some() {
                break;
            }
        }
        let same_orientation = same_orientation.unwrap();

        // Move to another container: `above` is the ancestor of `con` inside `same_orientation`.
        let mut above = con;
        while self.get(above).parent != Some(same_orientation) {
            above = self.get(above).parent.unwrap();
        }
        if !self.fullscreen_permits_focusing(same_orientation, owner) {
            return;
        }
        let nodes = &self.get(same_orientation).nodes;
        let i = nodes.iter().position(|&n| n == above).unwrap();
        let next =
            if direction.is_backwards() { i.checked_sub(1).map(|j| nodes[j]) } else { nodes.get(i + 1).copied() };
        let parent = self.get(con).parent.unwrap();
        match next {
            Some(next) if !self.get(next).is_leaf() => {
                // Into the bordering branch of the adjacent container.
                let target = self.descend_direction(next, direction);
                let after = self.insert_after_target(target, direction);
                self.insert_con_into(con, target, after);
            }
            None if self.get(parent).parent.is_some_and(|gp| self.get(gp).kind == ConKind::Workspace)
                && self.get(parent).nodes.len() == 1 =>
            {
                // The lone child of a container at the workspace's edge: treat it like the workspace's only
                // child.
                self.move_to_output_directed(con, direction, owner);
                return;
            }
            _ => {
                // Next to `above`, in the container above.
                self.insert_con_into(con, above, !direction.is_backwards());
            }
        }
        self.finish_move(con, owner)
    }

    /// Where `con` goes relative to `target` when moving into a branch: after it unless the branch splits
    /// in the direction of the move and the move goes right or down.
    fn insert_after_target(&self, target: ConId, direction: Direction) -> bool {
        let parent = self.get(target).parent.unwrap();
        self.get(parent).layout.navigation_orientation() != direction.orientation() || direction.is_backwards()
    }

    fn finish_move(&mut self, con: ConId, owner: &Owner) {
        self.push_event(Event::window("move", con));
        self.flatten(self.root, owner);
    }

    /// The closest ancestor whose children are arranged in `orientation`, not leaving floating containers
    /// or the workspace level (i3's `con_parent_with_orientation`).
    fn parent_with_orientation(&self, con: ConId, orientation: Orientation) -> Option<ConId> {
        let mut parent = self.get(con).parent?;
        if self.get(parent).kind == ConKind::FloatingCon {
            return None;
        }
        while self.get(parent).layout.navigation_orientation() != orientation {
            parent = self.get(parent).parent?;
            let p = self.get(parent);
            let stop = matches!(p.kind, ConKind::FloatingCon | ConKind::Output)
                || p.parent.is_some_and(|gp| self.get(gp).kind == ConKind::Output);
            if stop {
                return None;
            }
        }
        Some(parent)
    }

    /// The container at the edge of `con`'s subtree facing a move in `direction` (i3's
    /// `con_descend_direction`): the last child when moving left/up, the first when moving right/down, the
    /// focused child across the split's orientation.
    pub(crate) fn descend_direction(&self, con: ConId, direction: Direction) -> ConId {
        let c = self.get(con);
        let orientation = c.layout.navigation_orientation();
        if orientation == Orientation::None {
            return con;
        }
        let most = if orientation == direction.orientation() {
            if direction.is_backwards() { c.nodes.last() } else { c.nodes.first() }.copied()
        } else {
            c.focus.iter().copied().find(|&f| self.get(f).kind != ConKind::FloatingCon)
        };
        match most {
            Some(most) => self.descend_direction(most, direction),
            None => con,
        }
    }

    /// i3's `insert_con_into`: detaches `con` and puts it right before or after `target`, keeping the focus
    /// order sensible (the moved container keeps its place in front of where it came from if it was
    /// focused there).
    pub(crate) fn insert_con_into(&mut self, con: ConId, target: ConId, after: bool) {
        let parent = self.get(target).parent.unwrap();
        let old_parent = self.get(con).parent.unwrap();
        let lca = self.lowest_common_ancestor(con, parent);
        if lca == con {
            return;
        }
        let con_ancestor = self.child_containing(lca, con);
        let target_ancestor = self.child_containing(lca, target);
        let moves_focus_from_ancestor = self.is_focused_descendant(con, con_ancestor);
        let focus_before = if con_ancestor == target_ancestor {
            moves_focus_from_ancestor
        } else {
            let focus = &self.get(lca).focus;
            focus.iter().find(|&&c| c == con_ancestor || c == target_ancestor) == Some(&con_ancestor)
        };
        if moves_focus_from_ancestor && focus_before {
            // The target's branch takes the place of the one `con` leaves in the focus order.
            let focus = &mut self.get_mut(lca).focus;
            let i = focus.iter().position(|&c| c == con_ancestor).unwrap();
            let place = i.checked_sub(1).map(|j| focus[j]);
            focus.retain(|&c| c != target_ancestor);
            let at = place.and_then(|p| focus.iter().position(|&c| c == p)).map_or(0, |j| j + 1);
            focus.insert(at, target_ancestor);
        }

        self.detach(con);
        self.fix_percent(old_parent);

        let mut con = con;
        if self.get(parent).kind == ConKind::Workspace {
            // Respect `workspace_layout` when moving to the workspace level.
            let split = self.workspace_attach_to(parent);
            if split != parent {
                self.attach(con, split, false);
                self.get_mut(con).percent = 0.0;
                self.fix_percent(split);
                con = split;
                self.detach(con);
            }
        }

        self.get_mut(con).parent = Some(parent);
        let focus = &mut self.get_mut(parent).focus;
        if parent == lca {
            let i = focus.iter().position(|&c| c == target).unwrap_or(focus.len());
            focus.insert(if focus_before { i } else { (i + 1).min(focus.len()) }, con);
        } else if focus_before {
            focus.insert(0, con);
        } else {
            focus.push(con);
        }
        let nodes = &mut self.get_mut(parent).nodes;
        let i = nodes.iter().position(|&c| c == target).unwrap();
        nodes.insert(if after { i + 1 } else { i }, con);

        self.get_mut(con).percent = 0.0;
        self.fix_percent(parent);
        self.on_remove_child(old_parent);
    }

    fn lowest_common_ancestor(&self, a: ConId, b: ConId) -> ConId {
        let b_line: Vec<ConId> = self.ancestors(b).collect();
        self.ancestors(a).find(|c| b_line.contains(c)).expect("containers in different trees")
    }

    /// The child of `ancestor` that contains `con`.
    fn child_containing(&self, ancestor: ConId, con: ConId) -> ConId {
        self.ancestors(con).find(|&c| self.get(c).parent == Some(ancestor)).expect("not a descendant")
    }

    /// Whether `con` is the focused descendant of `ancestor` all the way down.
    fn is_focused_descendant(&self, con: ConId, ancestor: ConId) -> bool {
        self.ancestors(con)
            .take_while(|&c| c != ancestor)
            .all(|c| self.get(c).parent.is_some_and(|p| self.get(p).focus.first() == Some(&c)))
    }

    /// Puts `con` at the edge of `ws` it enters from (i3's `attach_to_workspace`): first when moving right or
    /// down, last otherwise.
    fn attach_to_workspace(&mut self, con: ConId, ws: ConId, direction: Direction) {
        let old_parent = self.get(con).parent.unwrap();
        self.detach(con);
        self.get_mut(con).parent = Some(ws);
        let w = self.get_mut(ws);
        if direction.is_backwards() {
            w.nodes.push(con);
        } else {
            w.nodes.insert(0, con);
        }
        w.focus.push(con);
        self.get_mut(con).percent = 0.0;
        self.fix_percent(ws);
        self.fix_percent(old_parent);
        self.on_remove_child(old_parent);
    }

    /// Moves `con` to the visible workspace of the next output in `direction`, keeping focus on it (i3's
    /// `move_to_output_directed`).
    fn move_to_output_directed(&mut self, con: ConId, direction: Direction, owner: &Owner) {
        let Some(current) = self.output_of(con) else { return };
        let Some(output) = self.output_next(direction, current, false, owner) else { return };
        let Some(ws) = self.visible_workspace(output) else { return };
        let old_ws = self.workspace_of(con);
        let moves_focus = self.focused(owner) == Some(con);
        self.attach_to_workspace(con, ws, direction);
        if moves_focus {
            // Focus the moved container from the old workspace so the switch sends the right events.
            self.focus(con, owner);
            if let Some(old) = old_ws.filter(|&w| self.exists(w)) {
                self.focused.insert(owner.clone(), old);
            }
            self.show_workspace(ws, owner);
            self.focus(con, owner);
        }
        if let Some(old) = old_ws.filter(|&w| self.exists(w)) {
            self.update_workspace_urgency(old);
        }
        self.update_parents_urgency(con);
        self.update_workspace_urgency(ws);
        self.finish_move(con, owner);
    }

    /// Removes redundant split containers below `con` (i3's `tree_flatten`): a split container with a single
    /// split child of the other orientation, whose own parent has the child's orientation, is replaced by
    /// the child's children. Only `owner`'s containers are touched.
    pub(crate) fn flatten(&mut self, con: ConId, owner: &Owner) {
        if self.is_redundant_split(con, owner) {
            let parent = self.get(con).parent.unwrap();
            let child = self.get(con).nodes[0];
            let focus_next = self.get(child).focus.first().copied();
            let percent = self.get(con).percent;
            for grandchild in self.get(child).nodes.clone() {
                self.detach(grandchild);
                let p = self.get_mut(parent);
                let i = p.nodes.iter().position(|&n| n == con).unwrap();
                p.nodes.insert(i, grandchild);
                p.focus.push(grandchild);
                let g = self.get_mut(grandchild);
                g.parent = Some(parent);
                g.percent = percent;
            }
            if let Some(next) = focus_next.filter(|_| self.get(parent).focus.first() == Some(&con)) {
                let focus = &mut self.get_mut(parent).focus;
                focus.retain(|&c| c != next);
                focus.insert(0, next);
            }
            let focused_here: Vec<Owner> =
                self.focused.iter().filter(|&(_, &f)| f == con || f == child).map(|(o, _)| o.clone()).collect();
            self.close_recursive(con);
            self.fix_percent(parent);
            for o in focused_here {
                let next = self.descend_focused(parent);
                self.activate(next, &o);
            }
            // At most one redundant pair can exist after a single move, so stop here like i3.
            return;
        }
        let c = self.get(con);
        let children: Vec<ConId> = c.nodes.iter().chain(&c.floating_nodes).copied().collect();
        for child in children {
            if self.exists(child) {
                self.flatten(child, owner);
            }
        }
    }

    fn is_redundant_split(&self, con: ConId, owner: &Owner) -> bool {
        let c = self.get(con);
        let Some(parent) = c.parent else { return false };
        if c.kind != ConKind::Con
            || &c.owner != owner
            || c.window.is_some()
            || self.get(parent).layout == Layout::Output
        {
            return false;
        }
        let [child] = c.nodes[..] else { return false };
        let ch = self.get(child);
        c.is_split()
            && ch.is_split()
            && c.layout.is_split()
            && ch.layout.is_split()
            && c.layout != ch.layout
            && ch.layout.navigation_orientation() == self.get(parent).layout.navigation_orientation()
    }
}
