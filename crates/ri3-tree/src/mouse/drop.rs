//! Dragging tiling containers (i3's `tiling_drag.c`): where a container would land, the indicator showing
//! it, and the move, swap or split on release.

use ri3_ipc::EventType;

use super::*;
use crate::event::Event;
use crate::render::Direction;

/// How a dragged container lands on the drop target (i3's `drop_type_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropKind {
    /// Into the target: moved next to it like `move to mark`, or swapped with it.
    Center,
    /// Next to the target in `direction`, splitting the target if its parent has the other orientation.
    Sibling,
    /// Next to the target's parent in `direction` (out of its container).
    Parent,
}

/// Where a dragged tiling container would land (the result of i3's `drag_callback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropTarget {
    pub target: ConId,
    /// The edge of the target the pointer is nearest to (`Left` for workspaces).
    pub direction: Direction,
    pub kind: DropKind,
    /// The area to highlight. `None` when dropping a container onto itself, which does nothing.
    pub indicator: Option<Rect>,
}

impl Tree {
    /// i3's `is_tiling_drop_target`: a visible tiling window on a visible user workspace, not hidden behind a
    /// tab or a fullscreen container.
    fn is_tiling_drop_target(&self, con: ConId) -> bool {
        let c = self.get(con);
        if c.window.is_none() || self.is_floating(con) || self.is_hidden(con) {
            return false;
        }
        let Some(ws) = self.workspace_of(con) else { return false };
        let on_user_output = self.output_of(ws).is_some_and(|o| self.get(o).owner == Owner::User);
        if !on_user_output || self.get(ws).is_internal() || !self.is_visible_workspace(ws) {
            return false;
        }
        self.fullscreen_covering(ws).is_none_or(|fs| fs == con)
    }

    /// Whether a tabbed or stacked ancestor shows another child (i3's `con_is_hidden`).
    fn is_hidden(&self, con: ConId) -> bool {
        let mut current = con;
        while let Some(parent) = self.get(current).parent.filter(|_| self.get(current).kind != ConKind::Workspace) {
            let p = self.get(parent);
            if matches!(p.layout, Layout::Tabbed | Layout::Stacked) {
                let selected = p.focus.iter().find(|&&c| self.get(c).kind != ConKind::FloatingCon);
                if selected != Some(&current) {
                    return true;
                }
            }
            current = parent;
        }
        false
    }

    /// Whether a tiling drag could go anywhere (i3's `has_drop_targets`): more than one visible tiling window
    /// or empty visible workspace on the user's outputs.
    pub fn has_drop_targets(&self) -> bool {
        let windows = self.cons_of(&Owner::User).into_iter().filter(|&c| self.is_tiling_drop_target(c)).count();
        let empty_workspaces = self
            .outputs_of(&Owner::User)
            .into_iter()
            .filter_map(|o| self.visible_workspace(o))
            .filter(|&ws| self.get(ws).nodes.is_empty())
            .count();
        windows + empty_workspaces > 1
    }

    /// i3's `find_drop_target`: the drop target window at (x, y) (or the fullscreen container covering its
    /// workspace); elsewhere on an output (gaps, panels) the focused tiling container of its visible
    /// workspace, or the workspace if it has none.
    pub(crate) fn find_drop_target(&self, x: i32, y: i32) -> Option<ConId> {
        let owner = &Owner::User;
        for con in self.cons_of(owner) {
            if self.get(con).rect.contains(x, y) && self.is_tiling_drop_target(con) {
                let ws = self.workspace_of(con)?;
                return Some(self.fullscreen_covering(ws).unwrap_or(con));
            }
        }
        let output = self.output_containing(x, y, owner)?;
        Some(self.descend_tiling_focused_for(self.output_content(output), owner))
    }

    /// Where `dragged` lands when released at (x, y) (i3's `drag_callback`). Near an edge of the target (30%
    /// of its smaller side) it goes next to it, nearer still (up to a titlebar height plus 5px) next to its
    /// parent if the target is at that edge of the parent; otherwise into it.
    pub fn drop_target(&self, dragged: ConId, x: i32, y: i32) -> Option<DropTarget> {
        let mut target = self.find_drop_target(x, y)?;
        let rect = self.get(target).rect;
        if self.get(target).kind == ConKind::Workspace {
            let (direction, kind, indicator) = (Direction::Left, DropKind::Center, Some(rect));
            return Some(DropTarget { target, direction, kind, indicator });
        }

        let min_side = rect.width.min(rect.height).max(0);
        let sibling_size = 2.max((0.3 * min_side as f64) as i32);
        let parent_size = (self.settings.deco_height + 5).min(sibling_size - 1);
        // Distances to the edges, unsigned like in i3: outside the target (over a panel) they are huge.
        let distance = |d: i32| d as u32;
        let edges = [
            (distance(x - rect.x), Direction::Left),
            (distance(y - rect.y), Direction::Up),
            (distance(rect.x + rect.width - x), Direction::Right),
            (distance(rect.y + rect.height - y), Direction::Down),
        ];
        let (nearest, direction) = edges.into_iter().fold(edges[0], |best, e| if e.0 < best.0 { e } else { best });
        let kind = if nearest < parent_size as u32 && self.on_side_of_parent(target, direction) {
            DropKind::Parent
        } else if nearest < sibling_size as u32 {
            DropKind::Sibling
        } else {
            DropKind::Center
        };

        // Dropping a container onto itself only makes sense to move it out of its parent.
        if kind != DropKind::Parent && target == dragged {
            return Some(DropTarget { target, direction, kind, indicator: None });
        }
        let indicator = match kind {
            DropKind::Parent => {
                loop {
                    let parent = self.get(target).parent?;
                    if self.get(parent).kind == ConKind::Workspace || !self.on_side_of_parent(parent, direction) {
                        break;
                    }
                    target = parent;
                }
                let parent = self.get(target).parent?;
                edge_strip(self.get(parent).rect, direction, parent_size)
            }
            DropKind::Center => Rect::new(
                rect.x + sibling_size,
                rect.y + sibling_size,
                rect.width - 2 * sibling_size,
                rect.height - 2 * sibling_size,
            ),
            DropKind::Sibling => edge_strip(rect, direction, sibling_size),
        };
        Some(DropTarget { target, direction, kind, indicator: Some(indicator) })
    }

    /// i3's `con_on_side_of_parent`: whether `con` is at the `direction` edge of its parent (always true when
    /// the parent is not split in that direction).
    fn on_side_of_parent(&self, con: ConId, direction: Direction) -> bool {
        let Some(parent) = self.get(con).parent else { return false };
        let p = self.get(parent);
        p.layout.navigation_orientation() != direction.orientation()
            || matches!(p.layout, Layout::Tabbed | Layout::Stacked)
            || self.descend_direction(parent, direction.opposite()) == con
    }

    /// Drops `dragged` (the end of i3's `tiling_drag`): moves it into, next to or out of the target, or with
    /// `swap` (the `tiling_drag swap_modifier` was held at the button press) swaps it with a `Center` target.
    /// A fullscreen container stays fullscreen (ending the target workspace's fullscreen if it was focused,
    /// losing its own otherwise), and a focused one keeps the focus.
    pub fn apply_drop(&mut self, dragged: ConId, drop: &DropTarget, swap: bool) {
        let owner = &Owner::User;
        let mut target = drop.target;
        if !self.exists(dragged) || !self.exists(target) || (target == dragged && drop.kind != DropKind::Parent) {
            return;
        }
        let mut set_focus = self.focused(owner) == Some(dragged);
        let mut set_fs = self.get(dragged).fullscreen != FullscreenMode::None;
        let direction = drop.direction;
        let orientation = direction.orientation();
        let after = !direction.is_backwards();

        self.disable_fullscreen(dragged);
        match drop.kind {
            DropKind::Center => {
                if swap {
                    if !self.swap(dragged, target, owner) {
                        return;
                    }
                } else {
                    self.move_con_to_target(dragged, target, owner);
                }
            }
            DropKind::Sibling => {
                let parent = self.get(target).parent.unwrap();
                if self.get(parent).layout.navigation_orientation() != orientation {
                    // Two siblings only need their parent turned; tree_split would wrap the target instead.
                    if self.get(dragged).parent == Some(parent) && self.num_children(parent) == 2 {
                        self.get_mut(parent).layout = Layout::split(orientation);
                    } else {
                        self.tree_split(target, orientation);
                    }
                }
                self.insert_con_into(dragged, target, after);
                self.push_event(Event::window("move", dragged));
            }
            DropKind::Parent => {
                let parent = self.get(target).parent.unwrap();
                if matches!(self.get(parent).layout, Layout::Tabbed | Layout::Stacked) {
                    // The target may be any tab; the directional move below leaves from the first/last one.
                    let nodes = &self.get(parent).nodes;
                    target = if after { *nodes.last().unwrap() } else { nodes[0] };
                }
                if dragged != target {
                    self.insert_con_into(dragged, target, after);
                }
                let events = self.events.len();
                let old_focus = self.focused(owner);
                self.tree_move(dragged, direction, owner);
                if let Some(old) = old_focus.filter(|&o| self.focused(owner) != Some(o) && self.exists(o)) {
                    self.activate(old, owner);
                }
                // The container moved even when the directional move found nowhere to go.
                let moved = |e: &crate::IpcEvent| e.event_type == EventType::Window && e.payload["change"] == "move";
                if !self.events[events..].iter().any(moved) {
                    self.push_event(Event::window("move", dragged));
                }
            }
        }

        if set_focus || set_fs {
            let fs = self.workspace_of(dragged).and_then(|ws| self.fullscreen_covering(ws));
            match fs {
                Some(fs) if fs != dragged && set_focus && set_fs => self.disable_fullscreen(fs),
                Some(fs) if fs != dragged => (set_fs, set_focus) = (false, false),
                Some(_) => {}
                None if !set_focus => {
                    let focused_ws = self.focused(owner).and_then(|f| self.workspace_of(f));
                    set_focus = set_fs && focused_ws == self.workspace_of(dragged);
                }
                None => {}
            }
        }
        if set_fs {
            self.enable_fullscreen(dragged, FullscreenMode::Output, owner);
        }
        if set_focus && let Some(ws) = self.workspace_of(dragged) {
            self.show_workspace(ws, owner);
            self.focus(dragged, owner);
        }
        self.announce_focus();
    }
}

/// A strip of `size` pixels along the `direction` edge of `rect` (i3's `adjust_rect`).
fn edge_strip(rect: Rect, direction: Direction, size: i32) -> Rect {
    match direction {
        Direction::Left => Rect { width: size, ..rect },
        Direction::Up => Rect { height: size, ..rect },
        Direction::Right => Rect { x: rect.x + rect.width - size, width: size, ..rect },
        Direction::Down => Rect { y: rect.y + rect.height - size, height: size, ..rect },
    }
}
