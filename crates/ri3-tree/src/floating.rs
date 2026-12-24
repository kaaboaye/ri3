//! Floating containers (i3's `floating.c`): entering and leaving floating mode, size constraints,
//! positioning, and sticky windows following the visible workspace.

use crate::con::*;
use crate::event::Event;
use crate::rect::Rect;
use crate::tree::Tree;

/// i3's minimum floating size when `floating_minimum_size` is 0.
const SANE_MIN_SIZE: (i32, i32) = (75, 50);

impl Tree {
    /// Makes `con` float (i3's `floating_enable`): wraps it in a new floating container on its workspace,
    /// sized like the window's requested geometry (plus decoration) and centered if it has no position.
    /// `automatic` (dialogs and the like) applies `default_floating_border`. Returns whether it changed.
    pub fn floating_enable(&mut self, con: ConId, automatic: bool, owner: &Owner) -> bool {
        let set_focus = self.focused(owner) == Some(con);
        if self.get(con).floating.is_on() || self.get(con).kind != ConKind::Con {
            return false;
        }
        let Some(ws) = self.workspace_of(con) else { return false };

        // Find where in the workspace's focus stack the floating container goes: next to the workspace
        // child containing `con`, before it if `con` was focused inside it.
        let mut placeholder = None;
        let mut focus_before_parent = true;
        if !set_focus {
            let mut ancestor = con;
            while let Some(parent) = self.get(ancestor).parent.filter(|&p| p != ws) {
                focus_before_parent &= self.get(parent).focus.first() == Some(&ancestor);
                ancestor = parent;
            }
            let ws_focus = &self.get(ws).focus;
            if let Some(i) = ws_focus.iter().position(|&c| c == ancestor) {
                placeholder = if focus_before_parent {
                    i.checked_sub(1).map(|j| ws_focus[j])
                } else {
                    ws_focus.get(i + 1).copied()
                };
            }
        }

        let old_parent = self.get(con).parent.expect("floating_enable on a detached container");
        self.detach(con);
        self.fix_percent(old_parent);

        let nc = self.new_con(ConKind::FloatingCon);
        let con_owner = self.get(con).owner.clone();
        {
            let c = self.get_mut(nc);
            c.layout = Layout::SplitH;
            c.parent = Some(ws);
            c.owner = con_owner;
        }
        self.get_mut(ws).floating_nodes.insert(0, nc);
        let focus = &mut self.get_mut(ws).focus;
        let at = match (focus_before_parent, placeholder) {
            (true, Some(p)) => focus.iter().position(|&c| c == p).map_or(0, |i| i + 1),
            (true, None) => 0,
            (false, Some(p)) => focus.iter().position(|&c| c == p).unwrap_or(focus.len()),
            (false, None) => focus.len(),
        };
        focus.insert(at, nc);

        // The old parent goes away if this was its last child.
        if matches!(self.get(old_parent).kind, ConKind::Con | ConKind::FloatingCon)
            && self.get(old_parent).nodes.is_empty()
        {
            self.close(old_parent);
        }

        let mut rect = self.get(con).geometry;
        if rect == Rect::default() {
            for &child in &self.get(con).nodes {
                let g = self.get(child).geometry;
                rect.width += g.width;
                rect.height = rect.height.max(g.height);
            }
        }
        if (rect.width == 0 || rect.height == 0) && self.is_window(con) {
            // Wayland windows do not say how large they want to be. New ones choose by drawing (see
            // `window_drew`); until then, and for windows that were tiled so far, use a part of the workspace.
            let area = self.workspace_area_on_output(ws);
            (rect.width, rect.height) = (area.width / 2, area.height * 3 / 4);
            let drawn = self.get(con).drawn;
            self.get_mut(con).natural_size = !drawn;
            self.get_mut(con).natural_place = !drawn;
        }
        self.get_mut(nc).rect = rect;
        self.get_mut(nc).nodes.push(con);
        self.get_mut(nc).focus.push(con);
        {
            let c = self.get_mut(con);
            c.parent = Some(nc);
            c.percent = 1.0;
            c.floating = FloatingState::UserOn;
        }
        if automatic {
            self.get_mut(con).border_style = self.settings.default_floating_border;
        }

        // Grow the floating container by the decoration so the window keeps its size.
        let bsr = self.border_rect(con);
        {
            let r = &mut self.get_mut(nc).rect;
            r.height -= bsr.height;
            r.width -= bsr.width;
        }
        self.floating_check_size(nc);

        let ws_rect = self.workspace_area(ws);
        let r = self.get(nc).rect;
        if r.x == 0 && r.y == 0 {
            self.floating_center(nc, self.floating_home(con, ws, ws_rect));
        }
        // Keep it on its workspace's output, at the same relative position if it was on another one.
        let correct_output = self.output_of(ws);
        let mut current_output = self.output_from_rect(self.get(nc).rect, owner);
        if current_output != correct_output {
            if let (Some(current), Some(correct)) = (current_output, correct_output) {
                let (from, to) = (self.output_rect(current), self.output_rect(correct));
                self.floating_fix_coordinates(nc, from, to);
                current_output = self.output_from_rect(self.get(nc).rect, owner);
            }
            if current_output != correct_output {
                self.floating_center(nc, ws_rect);
            }
        }

        // Compute initial child rect and window_rect right away (i3's `floating_enable` calls `render_con(nc)`),
        // even when a fullscreen window blocks rendering this floating container during `render()`.
        self.render_con(nc);

        if set_focus {
            self.activate(con, owner);
        }
        self.push_event(Event::window("floating", con));
        true
    }

    /// Makes a window float because of what it is (a dialog or fixed size), like new windows that are known to be one.
    /// Does not override an explicit user choice (`UserOff`, e.g. from `for_window … floating disable`).
    pub fn float_automatically(&mut self, con: ConId, owner: &Owner) -> bool {
        if self.get(con).floating != FloatingState::AutoOff {
            return false;
        }
        let changed = self.floating_enable(con, true, owner);
        if changed {
            self.get_mut(con).floating = FloatingState::AutoOn;
            self.get_mut(con).border_width = self.settings.default_floating_border_width;
            self.run_for_window(con);
        }
        changed
    }

    /// What a floating window without a position is centered over: the window it belongs to (a dialog's parent),
    /// or its workspace.
    fn floating_home(&self, con: ConId, ws: ConId, area: Rect) -> Rect {
        let parent = self.get(con).window.as_ref().and_then(|w| w.transient_for).and_then(|w| self.find_window(w));
        let parent = parent.filter(|&p| self.workspace_of(p) == Some(ws) && self.is_window_visible(p));
        // Not a window that is off the workspace's output (moved where no output is): the dialog would go with it.
        let owner = &self.get(ws).owner;
        let on_output = |p: &ConId| {
            let (x, y) = self.get(*p).rect.center();
            self.output_containing(x, y, owner).is_some_and(|o| Some(o) == self.output_of(ws))
        };
        parent.filter(on_output).map_or(area, |p| self.get(p).rect)
    }

    /// A window drew itself `width`×`height` large (without its border). A floating container follows its
    /// window: a new one gets the size the window chose, and one that cannot be as small or large as asked, or
    /// that grows by itself like a dialog showing more options, keeps fitting it. Returns whether the layout
    /// changed.
    pub fn window_drew(&mut self, con: ConId, width: i32, height: i32) -> bool {
        // A window that draws all the time (a video) changes nothing here after its first picture: a mutable look
        // counts as a change of the tree (`announce_focus` looks again).
        let c = self.get(con);
        let (natural, place) = (c.natural_size, c.natural_place);
        if !c.drawn || natural || place {
            let c = self.get_mut(con);
            c.drawn = true;
            (c.natural_size, c.natural_place) = (false, false);
        }
        let Some(fc) = self.get(con).parent.filter(|&p| self.get(p).kind == ConKind::FloatingCon) else { return false };
        let Some(ws) = self.workspace_of(con) else { return false };
        if self.get(con).fullscreen != FullscreenMode::None || width <= 0 || height <= 0 {
            return false;
        }
        let before = self.get(fc).rect;
        // What the container has around the window: its border and title, or the tabs or stack headers of a tabbed or
        // stacked floating container, as the last layout has them. Only the border counted made a stacked one a header
        // smaller with each answer of the window, down to its minimum size.
        let laid_out = self.get(con).window_rect;
        let (extra_w, extra_h) = if laid_out.width > 0 && laid_out.height > 0 && !natural {
            (before.width - laid_out.width, before.height - laid_out.height)
        } else {
            let border = self.border_rect(con);
            (-border.width, -border.height)
        };
        let mut size = (width + extra_w, height + extra_h);
        if natural {
            let area = self.workspace_area_on_output(ws);
            size = (size.0.min(area.width), size.1.min(area.height));
        }
        if (before.width, before.height) != size {
            let r = &mut self.get_mut(fc).rect;
            (r.width, r.height) = size;
        }
        self.floating_check_size(fc);
        if natural || place {
            let area = self.workspace_area_on_output(ws);
            if place {
                self.floating_center(fc, self.floating_home(con, ws, area));
            }
            self.floating_keep_inside(fc, area);
        }
        let resized = self.get(fc).rect != before;
        if resized {
            // The next answer is compared with the window's place in this container. No layout reaches the scratchpad, so
            // a window there lost what it rounds its size by at every restart.
            self.render_con(fc);
        }
        natural || place || resized
    }

    /// A command (or the mouse) gave the floating container `fc` its size (`size`), or its place: windows in it that
    /// have not drawn yet no longer choose that with their first contents (see [`Tree::window_drew`]). A Wayland window
    /// made floating by `for_window` (or a command right after it opened) was given the size it drew first and put in
    /// the middle, whatever `resize set` and `move position` had said.
    pub(crate) fn floating_decided(&mut self, fc: ConId, size: bool) {
        let mut cons = vec![fc];
        while let Some(id) = cons.pop() {
            let c = self.get_mut(id);
            if size {
                c.natural_size = false;
            } else {
                c.natural_place = false;
            }
            cons.extend(c.nodes.iter().copied());
        }
    }

    /// A new floating window that sticks out of its workspace on its output is made to fit it (as far as its minimum
    /// size lets it) and moved onto it, its title first. GTK puts an X11 dialog that is larger than the monitor in its
    /// middle, so above it (a file chooser that kept its size from a larger monitor: Mousepad's Save As 46 px above the
    /// 800 px of an agent session, its name field out of reach), and a dialog centered over a smaller window sticks out
    /// as well. i3 keeps a window where it asked to be, or where it centered it, as long as its middle is on the output
    /// (`floating_enable` in i3/src/floating.c), so the top of such a dialog is off the screen there too.
    pub(crate) fn floating_fit_output(&mut self, fc: ConId, ws: ConId) {
        let area = self.workspace_area_on_output(ws);
        let r = self.get(fc).rect;
        let inside = r.x >= area.x
            && r.y >= area.y
            && r.x + r.width <= area.x + area.width
            && r.y + r.height <= area.y + area.height;
        if area.width <= 0 || area.height <= 0 || inside {
            return;
        }
        {
            let r = &mut self.get_mut(fc).rect;
            r.width = r.width.min(area.width);
            r.height = r.height.min(area.height);
        }
        self.floating_check_size(fc);
        self.floating_keep_inside(fc, area);
        self.render_con(fc);
    }

    /// Moves a floating container so that it does not stick out of `area`, if it fits.
    fn floating_keep_inside(&mut self, fc: ConId, area: Rect) {
        let r = &mut self.get_mut(fc).rect;
        r.x = r.x.min(area.x + area.width - r.width).max(area.x);
        r.y = r.y.min(area.y + area.height - r.height).max(area.y);
    }

    /// Puts a floating window back into the tiling layout next to the workspace's focused tiling container
    /// (i3's `floating_disable`). Returns whether it changed.
    pub fn floating_disable(&mut self, con: ConId, owner: &Owner) -> bool {
        if !self.get(con).floating.is_on() {
            return false;
        }
        let Some(ws) = self.workspace_of(con) else { return false };
        if self.get(ws).is_internal() {
            return false;
        }
        let tiling_focused = self.descend_tiling_focused_for(ws, owner);
        if self.get(tiling_focused).kind == ConKind::Workspace {
            let fc = self.get(con).parent.expect("floating window without floating container");
            self.detach(con);
            self.close_recursive(fc);
            self.attach(con, tiling_focused, false);
            self.get_mut(con).percent = 0.0;
            let parent = self.get(con).parent.unwrap();
            self.fix_percent(parent);
        } else {
            self.insert_con_into(con, tiling_focused, true);
        }
        self.get_mut(con).floating = FloatingState::UserOff;
        self.push_event(Event::window("floating", con));
        true
    }

    /// Puts a floating window into the tiling layout where i3 would place a new window at `(x, y)`:
    /// next to the visible tiling window under `(x, y)`, or onto the visible workspace there if empty.
    /// Used when dropping an `xdg-toplevel-drag` window outside an accepting target. Returns whether it changed.
    pub fn tile_at(&mut self, con: ConId, x: i32, y: i32, owner: &Owner) -> bool {
        if !self.exists(con) || !self.get(con).floating.is_on() {
            return false;
        }
        let Some(target) = self.find_drop_target(x, y) else {
            return self.floating_disable(con, owner);
        };
        let Some(target_ws) = self.workspace_of(target) else { return false };
        if self.get(target_ws).is_internal() {
            return false;
        }
        if self.get(target).kind == ConKind::Workspace {
            let fc = self.get(con).parent.expect("floating window without floating container");
            self.detach(con);
            self.close_recursive(fc);
            self.attach(con, target, false);
            self.get_mut(con).percent = 0.0;
            let parent = self.get(con).parent.unwrap();
            self.fix_percent(parent);
        } else {
            self.insert_con_into(con, target, true);
        }
        self.get_mut(con).floating = FloatingState::UserOff;
        self.push_event(Event::window("floating", con));
        if let Some(ws) = self.workspace_of(con) {
            self.show_workspace(ws, owner);
            self.activate(con, owner);
        }
        self.announce_focus();
        true
    }

    /// Returns `(workspace_name, Some((sibling, insert_after)))` for a tiled container so a cancelled
    /// `xdg-toplevel-drag` can return it to its original workspace and position.
    pub fn tiling_location(&self, con: ConId) -> (Option<String>, Option<(ConId, bool)>) {
        let ws = self.workspace_of(con).filter(|&w| !self.get(w).is_internal());
        let ws_name = ws.map(|w| self.get(w).name().to_string());
        let neighbor = self.get(con).parent.and_then(|parent| {
            let nodes = &self.get(parent).nodes;
            let idx = nodes.iter().position(|&id| id == con)?;
            if idx > 0 {
                Some((nodes[idx - 1], true))
            } else if idx + 1 < nodes.len() {
                Some((nodes[idx + 1], false))
            } else {
                None
            }
        });
        (ws_name, neighbor)
    }

    /// Returns a floating window back to its pre-drag tiling location (next to `neighbor`, or onto `workspace_name`,
    /// falling back to the current workspace). Returns whether it changed.
    pub fn tile_back(
        &mut self,
        con: ConId,
        workspace_name: Option<&str>,
        neighbor: Option<(ConId, bool)>,
        owner: &Owner,
    ) -> bool {
        if !self.exists(con) || !self.get(con).floating.is_on() {
            return false;
        }
        if let Some((sib, after)) = neighbor
            && self.exists(sib)
            && sib != con
            && !self.is_floating(sib)
            && self.workspace_of(sib).is_some_and(|w| !self.get(w).is_internal())
        {
            self.insert_con_into(con, sib, after);
        } else if let Some(ws_name) = workspace_name {
            let target_ws = self.get_or_create_workspace(ws_name, owner);
            let tiling_focused = self.descend_tiling_focused_for(target_ws, owner);
            if self.get(tiling_focused).kind == ConKind::Workspace {
                let fc = self.get(con).parent.expect("floating window without floating container");
                self.detach(con);
                self.close_recursive(fc);
                self.attach(con, tiling_focused, false);
                self.get_mut(con).percent = 0.0;
                let parent = self.get(con).parent.unwrap();
                self.fix_percent(parent);
            } else {
                self.insert_con_into(con, tiling_focused, true);
            }
        } else {
            return self.floating_disable(con, owner);
        }
        self.get_mut(con).floating = FloatingState::UserOff;
        self.push_event(Event::window("floating", con));
        if let Some(ws) = self.workspace_of(con) {
            self.show_workspace(ws, owner);
            self.activate(con, owner);
        }
        self.announce_focus();
        true
    }

    /// Moves a floating window so its content area starts at `(window_x, window_y)`, keeping it on the
    /// visible workspace of the output containing `(cursor_x, cursor_y)` and raised above other floating windows.
    pub fn floating_move_window_to(
        &mut self,
        con: ConId,
        window_x: i32,
        window_y: i32,
        cursor_x: i32,
        cursor_y: i32,
        owner: &Owner,
    ) -> bool {
        let Some(fc) = self.floating_con_of(con) else { return false };
        let border = self.border_rect(con);
        let new_x = window_x - border.x;
        let new_y = window_y - border.y;
        let before_rect = self.get(fc).rect;
        let before_ws = self.workspace_of(fc);
        {
            let r = &mut self.get_mut(fc).rect;
            r.x = new_x;
            r.y = new_y;
        }
        self.floating_decided(fc, false);
        if let Some(output) = self.output_containing(cursor_x, cursor_y, owner)
            && let Some(target_ws) = self.visible_workspace(output)
            && self.workspace_of(fc) != Some(target_ws)
        {
            self.move_con_to_workspace(fc, target_ws, false, true, owner);
        }
        self.raise_floating(fc);
        self.get(fc).rect != before_rect || self.workspace_of(fc) != before_ws
    }

    /// Sets the content size of a floating window's container (plus its borders), clamped by size limits.
    pub fn floating_resize_window(&mut self, con: ConId, width: i32, height: i32) {
        let Some(fc) = self.floating_con_of(con) else { return };
        if width <= 0 || height <= 0 {
            return;
        }
        let border = self.border_rect(con);
        self.floating_resize(fc, width - border.width, height - border.height);
    }

    /// `floating toggle` (i3's `toggle_floating_mode`).
    pub(crate) fn toggle_floating(&mut self, con: ConId, automatic: bool, owner: &Owner) {
        if self.get(con).kind == ConKind::FloatingCon {
            return;
        }
        if self.get(con).floating.is_on() {
            self.floating_disable(con, owner);
        } else {
            self.floating_enable(con, automatic, owner);
        }
    }

    /// Applies the window's and the config's size limits to a floating container (i3's
    /// `floating_check_size`; Wayland has no size increments or aspect ratios).
    pub fn floating_check_size(&mut self, fc: ConId) {
        // i3's con_descend_focused stops at the focused container (a fullscreen split container made floating has no
        // border then, seed 3420).
        let owner = self.get(fc).owner.clone();
        let focused = self.descend_focused_for(fc, &owner);
        let border = self.border_rect(focused);
        let (bw, bh) = (-border.width, -border.height);
        let limits = self.get(focused).window.as_ref().map(|w| (w.min_size, w.max_size));
        let total = self
            .outputs_of(&owner)
            .iter()
            .map(|&o| self.get(o).rect)
            .fold((0, 0), |(w, h), r| (w + r.width, h + r.height));
        let (min_w, min_h) = self.settings.floating_minimum_size;
        let (max_w, max_h) = self.settings.floating_maximum_size;

        // Changed only where it is not within the limits already: a mutable look counts as a change of the tree.
        let before = self.get(fc).rect;
        let mut rect = before;
        let r = &mut rect;
        if let Some((min, max)) = limits {
            if let Some((w, h)) = min {
                if w > 0 {
                    r.width = r.width.saturating_sub(bw).max(w).saturating_add(bw);
                }
                if h > 0 {
                    r.height = r.height.saturating_sub(bh).max(h).saturating_add(bh);
                }
            }
            if let Some((w, h)) = max {
                if w > 0 {
                    r.width = r.width.saturating_sub(bw).min(w).saturating_add(bw);
                }
                if h > 0 {
                    r.height = r.height.saturating_sub(bh).min(h).saturating_add(bh);
                }
            }
        }
        if min_h != -1 {
            r.height = r
                .height
                .saturating_sub(bh)
                .max(if min_h == 0 { SANE_MIN_SIZE.1 } else { min_h })
                .saturating_add(bh);
        }
        if min_w != -1 {
            r.width = r
                .width
                .saturating_sub(bw)
                .max(if min_w == 0 { SANE_MIN_SIZE.0 } else { min_w })
                .saturating_add(bw);
        }
        if max_h != -1 && (max_h != 0 || total.1 > 0) {
            r.height = r
                .height
                .saturating_sub(bh)
                .min(if max_h == 0 { total.1 } else { max_h })
                .saturating_add(bh);
        }
        if max_w != -1 && (max_w != 0 || total.0 > 0) {
            r.width = r
                .width
                .saturating_sub(bw)
                .min(if max_w == 0 { total.0 } else { max_w })
                .saturating_add(bw);
        }
        if rect != before {
            self.get_mut(fc).rect = rect;
        }
    }

    /// The workspace's rectangle, or its output's before the first layout pass. Like i3's `ws->rect`, it is what the
    /// workspace had when it was last laid out: on another output if it moved there while a fullscreen window kept it
    /// from being laid out (i3 centers there and moves the window over, see `floating_enable`).
    pub fn workspace_area(&self, ws: ConId) -> Rect {
        let r = self.get(ws).rect;
        if r.width > 0 && r.height > 0 {
            return r;
        }
        self.output_of(ws).map(|o| self.output_rect(o)).unwrap_or_default()
    }

    /// [`Tree::workspace_area`], but on the workspace's output: where a Wayland window that chose its size goes, which
    /// is not moved over from another output afterwards.
    fn workspace_area_on_output(&self, ws: ConId) -> Rect {
        let r = self.workspace_area(ws);
        let out = self.output_of(ws);
        if out.is_none() || self.output_from_rect(r, &self.get(ws).owner) == out {
            return r;
        }
        out.map(|o| self.output_rect(o)).unwrap_or_default()
    }

    /// Centers a floating container over `within` (i3's `floating_center`).
    pub fn floating_center(&mut self, fc: ConId, within: Rect) {
        let r = &mut self.get_mut(fc).rect;
        r.x = within.x + within.width / 2 - r.width / 2;
        r.y = within.y + within.height / 2 - r.height / 2;
    }

    /// Moves a floating container to `rect` if that is on one of the owner's outputs, then moves it to the
    /// workspace of the output it ended up on (i3's `floating_reposition`).
    pub(crate) fn floating_reposition(&mut self, fc: ConId, rect: Rect, owner: &Owner) -> bool {
        if self.output_containing_rect(rect, owner).is_none() {
            return false;
        }
        self.get_mut(fc).rect = rect;
        self.floating_decided(fc, false);
        self.floating_maybe_reassign_ws(fc, owner);
        self.mark_scratchpad_changed(fc);
        true
    }

    /// [`Tree::floating_reposition`] for a command: i3's lays out the whole tree when the move worked
    /// (i3/src/floating.c:771), which later commands of the same line see in the rectangles they start from.
    pub(crate) fn floating_reposition_now(&mut self, fc: ConId, rect: Rect, owner: &Owner) -> bool {
        let moved = self.floating_reposition(fc, rect, owner);
        if moved {
            self.relayout();
        }
        moved
    }

    /// Resizes a floating container within the size limits (i3's `floating_resize`).
    pub(crate) fn floating_resize(&mut self, fc: ConId, width: i32, height: i32) {
        if self.get(self.descend_focused(fc)).window.is_none() {
            return;
        }
        {
            let r = &mut self.get_mut(fc).rect;
            r.width = width;
            r.height = height;
        }
        self.floating_check_size(fc);
        self.floating_decided(fc, true);
        self.mark_scratchpad_changed(fc);
    }

    /// A scratchpad window that was moved or resized is no longer re-centered when shown.
    pub(crate) fn mark_scratchpad_changed(&mut self, fc: ConId) {
        if self.get(fc).scratchpad == ScratchpadState::Fresh {
            self.get_mut(fc).scratchpad = ScratchpadState::Changed;
        }
    }

    /// Keeps a floating container at the same relative position when it moves from the output area `from`
    /// to `to` (i3's `floating_fix_coordinates`).
    pub(crate) fn floating_fix_coordinates(&mut self, fc: ConId, from: Rect, to: Rect) {
        if from.width <= 0 || from.height <= 0 {
            return;
        }
        let r = &mut self.get_mut(fc).rect;
        let rel_x = r.x - from.x + r.width / 2;
        let rel_y = r.y - from.y + r.height / 2;
        r.x = (to.x as f64 + (rel_x as f64 * to.width as f64) / from.width as f64 - (r.width / 2) as f64) as i32;
        r.y = (to.y as f64 + (rel_y as f64 * to.height as f64) / from.height as f64 - (r.height / 2) as f64) as i32;
    }

    /// Moves a floating container to the visible workspace of the output its center is on, if that is
    /// another output (i3's `floating_maybe_reassign_ws`).
    pub(crate) fn floating_maybe_reassign_ws(&mut self, fc: ConId, owner: &Owner) -> bool {
        let Some(ws) = self.workspace_of(fc) else { return false };
        if self.get(ws).is_internal() {
            return false;
        }
        let Some(output) = self.output_from_rect(self.get(fc).rect, owner) else { return false };
        if self.output_of(fc) == Some(output) {
            return false;
        }
        let Some(target) = self.visible_workspace(output) else { return false };
        let leaf = self.descend_focused(fc);
        let needs_focus = self.focused(owner).is_some_and(|f| f == leaf || self.has_ancestor(leaf, f));
        self.move_con_to_workspace(fc, target, false, false, owner);
        if needs_focus {
            self.show_workspace(target, owner);
            self.activate(leaf, owner);
        }
        true
    }

    /// Puts a floating container on top of its workspace's other floating containers.
    pub(crate) fn raise_floating(&mut self, fc: ConId) {
        let Some(ws) = self.get(fc).parent else { return };
        let list = &mut self.get_mut(ws).floating_nodes;
        if let Some(i) = list.iter().position(|&c| c == fc) {
            list.remove(i);
            list.push(fc);
        }
    }

    /// Whether the container or one of its tiling descendants is sticky (i3's `con_is_sticky`).
    fn is_sticky(&self, con: ConId) -> bool {
        let c = self.get(con);
        c.sticky || c.nodes.iter().any(|&n| self.is_sticky(n))
    }

    /// Moves floating containers holding sticky windows to the visible workspace of their output (i3's
    /// `output_push_sticky_windows`). A sticky window that was focused (`old_focus`) keeps the focus.
    pub(crate) fn push_sticky_windows(&mut self, old_focus: Option<ConId>, owner: &Owner) {
        let has_sticky = self.get(self.root).nodes.iter().any(|&o| {
            !self.is_internal_output(o)
                && &self.get(o).owner == owner
                && self
                    .get(self.output_content(o))
                    .nodes
                    .iter()
                    .any(|&ws| self.get(ws).floating_nodes.iter().any(|&f| self.is_sticky(f)))
        });
        if !has_sticky {
            return;
        }
        let outputs: Vec<ConId> = self
            .get(self.root)
            .focus
            .iter()
            .copied()
            .filter(|&o| !self.is_internal_output(o) && &self.get(o).owner == owner)
            .collect();
        for output in outputs {
            let Some(visible) = self.visible_workspace(output) else { continue };
            let workspaces = self.get(self.output_content(output)).focus.clone();
            for ws in workspaces {
                if !self.exists(ws) || !self.get(ws).floating_nodes.iter().any(|&f| self.is_sticky(f)) {
                    continue;
                }
                for child in self.get(ws).focus.clone() {
                    if !self.exists(child) || self.get(child).kind != ConKind::FloatingCon || !self.is_sticky(child) {
                        continue;
                    }
                    let ignore_focus = old_focus.is_none_or(|f| self.get(f).parent != Some(child));
                    self.move_con_to_workspace(child, visible, true, ignore_focus, owner);
                    if !ignore_focus {
                        let current_ws = self.focused(owner).and_then(|f| self.workspace_of(f));
                        let leaf = self.descend_focused_for(child, owner);
                        self.activate(leaf, owner);
                        if let Some(cw) = current_ws {
                            let back = self.descend_focused_for(cw, owner);
                            self.activate(back, owner);
                        }
                    }
                }
            }
        }
    }
}
