//! Button presses and releases: i3's `route_click` with the resize helpers of `click.c`
//! (`tiling_resize`, `tiling_resize_for_border`, `floating_mod_on_tiled_client`) and the start of
//! `resize_graphical_handler` and `floating_resize_window`.

use super::*;
use crate::render::Direction;
use crate::settings::TilingDrag;

impl Tree {
    /// i3's `route_click` for a press or release on `click` (from [`Tree::click_at`]) by the user, with the
    /// pointer at (x, y). `binding` is the mouse binding matching the button, modifiers and press/release,
    /// if any. Changes focus like i3 before answering: shows the clicked workspace, focuses the container
    /// (raising floating windows), switches tabs when scrolling on tab titles, and on tab titles focuses the
    /// tab's contents, or the tab itself when its contents were focused already.
    pub fn route_click(
        &mut self,
        click: Click,
        input: &ClickInput,
        binding: Option<BindingScope>,
        x: i32,
        y: i32,
    ) -> ClickOutcome {
        let outcome = self.route_click_inner(click, input, binding, x, y);
        self.announce_focus();
        outcome
    }

    fn route_click_inner(
        &mut self,
        click: Click,
        input: &ClickInput,
        binding: Option<BindingScope>,
        x: i32,
        y: i32,
    ) -> ClickOutcome {
        let Click { con, dest } = click;
        let owner = &Owner::User;
        let Some(parent) = self.try_get(con).filter(|c| &c.owner == owner).and_then(|c| c.parent) else {
            return ClickOutcome::PassThrough;
        };
        // Dock clients must not be focused.
        if self.get(parent).kind == ConKind::Dockarea {
            return ClickOutcome::PassThrough;
        }
        // A binding for this click overrides the default behaviour.
        if binding.is_some_and(|b| b.applies_to(dest)) {
            return ClickOutcome::RunBinding;
        }
        // Releases have no default behaviour.
        if input.release {
            return ClickOutcome::PassThrough;
        }

        let focused = self.focused(owner);
        let focused_ws = focused.and_then(|f| self.workspace_of(f));
        let Some(ws) = self.workspace_of(con).or_else(|| self.output_of(con).and_then(|o| self.visible_workspace(o)))
        else {
            return ClickOutcome::PassThrough;
        };
        let floating_con = self.floating_con_of(con);
        let proportional = input.shift;
        let in_stacked = matches!(self.get(parent).layout, Layout::Stacked | Layout::Tabbed);
        let was_focused = focused == Some(con);
        let left = input.button == BUTTON_LEFT;
        let right = input.button == BUTTON_RIGHT;
        let scroll = (BUTTON_SCROLL_UP..=BUTTON_SCROLL_RIGHT).contains(&input.button);
        let on_frame = matches!(dest, ClickDest::Border | ClickDest::Decoration);
        let tiling_drag = self.settings.tiling_drag;

        // 1: scrolling on a tab or stack title switches to the neighbouring tab of the selected one.
        if in_stacked && dest == ClickDest::Decoration && scroll {
            self.show_workspace(ws, owner);
            let current = self.get(parent).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
            if let Some(current) = current {
                let backwards = matches!(input.button, BUTTON_SCROLL_UP | BUTTON_SCROLL_LEFT);
                let nodes = &self.get(parent).nodes;
                let i = nodes.iter().position(|&n| n == current).unwrap();
                let sibling = if backwards { i.checked_sub(1).map(|j| nodes[j]) } else { nodes.get(i + 1).copied() };
                let next = sibling.filter(|&s| self.fullscreen_permits_focusing(s, owner)).unwrap_or(current);
                let target = self.descend_focused_for(next, owner);
                self.activate(target, owner);
            }
            return ClickOutcome::PassThrough;
        }

        // 2: floating_modifier + left button on a tiling container drags it.
        if input.mod_pressed
            && left
            && floating_con.is_none()
            && matches!(tiling_drag, TilingDrag::Modifier | TilingDrag::ModifierOrTitlebar)
            && self.has_drop_targets()
        {
            return ClickOutcome::TilingDrag { con, use_threshold: false };
        }

        // 3: focus the container, or on a tab title the tab's contents (the tab itself when they were focused).
        let mut to_focus = con;
        if in_stacked
            && dest == ClickDest::Decoration
            && (was_focused || !focused.is_some_and(|f| self.has_ancestor(f, con)))
        {
            to_focus = self.descend_focused(con);
        }
        if Some(ws) != focused_ws {
            self.show_workspace(ws, owner);
        }
        self.activate(to_focus, owner);

        // 4: floating windows (unless fullscreen) move and resize.
        let fullscreen = self.fullscreen_covering(ws);
        if let Some(fc) = floating_con.filter(|_| fullscreen != Some(con)) {
            let corner = self.corner_at(fc, x, y);
            let resize = ClickOutcome::FloatingResize { floating_con: fc, corner, proportional };
            // 5: floating_modifier + left button moves.
            if input.mod_pressed && left {
                return ClickOutcome::FloatingMove { floating_con: fc, use_threshold: false };
            }
            // 6: floating_modifier + right button, a right click on the titlebar or a click on the border
            // resizes (a tiling resize inside the floating container first, if there is one).
            if input.mod_pressed && right {
                return resize;
            }
            if on_frame && (left || right) {
                let use_threshold = dest == ClickDest::Decoration && !was_focused;
                if let Some(outcome) = self.tiling_resize(con, dest, x, y, use_threshold) {
                    return outcome;
                }
            }
            if (dest == ClickDest::Decoration && right) || (dest == ClickDest::Border && (left || right)) {
                return resize;
            }
            // 7: dragging the titlebar moves; only after the threshold if the click focused the window.
            if dest == ClickDest::Decoration && left {
                return ClickOutcome::FloatingMove { floating_con: fc, use_threshold: !was_focused };
            }
            return ClickOutcome::PassThrough;
        }

        // 8: dragging a tiling container by its titlebar (or with the modifier).
        let drags = match tiling_drag {
            TilingDrag::Titlebar => dest == ClickDest::Decoration,
            TilingDrag::ModifierOrTitlebar => input.mod_pressed || dest == ClickDest::Decoration,
            TilingDrag::Off | TilingDrag::Modifier => false,
        };
        if left && drags && self.has_drop_targets() {
            return ClickOutcome::TilingDrag { con, use_threshold: !input.mod_pressed };
        }

        // 9: floating_modifier + right button in a tiling window resizes at the nearest border; the click
        // never reaches the client.
        if dest == ClickDest::Inside && input.mod_pressed && right {
            return self.floating_mod_on_tiled_client(con, x, y).unwrap_or(ClickOutcome::Consume);
        }

        // 10: clicks on the border or titlebar resize.
        if on_frame && (left || right) {
            let use_threshold = dest == ClickDest::Decoration && !was_focused;
            if let Some(outcome) = self.tiling_resize(con, dest, x, y, use_threshold) {
                return outcome;
            }
        }
        ClickOutcome::PassThrough
    }

    /// A press on no container (i3's root window: gaps, empty workspaces): shows the visible workspace of the
    /// user's output at (x, y). The compositor runs `--whole-window` mouse bindings there itself, without
    /// criteria.
    pub fn click_on_root(&mut self, x: i32, y: i32) {
        let owner = &Owner::User;
        let Some(ws) = self.output_containing(x, y, owner).and_then(|o| self.visible_workspace(o)) else { return };
        if self.focused(owner).and_then(|f| self.workspace_of(f)) != Some(ws) {
            self.show_workspace(ws, owner);
            self.announce_focus();
        }
    }

    /// The corner of a floating container nearest to (x, y) (i3's `floating_resize_window`).
    fn corner_at(&self, fc: ConId, x: i32, y: i32) -> Corner {
        let r = self.get(fc).rect;
        match (x - r.x <= r.width / 2, y - r.y <= r.height / 2) {
            (true, true) => Corner::TopLeft,
            (false, true) => Corner::TopRight,
            (true, false) => Corner::BottomLeft,
            (false, false) => Corner::BottomRight,
        }
    }

    /// i3's `tiling_resize`: which border of `con` a titlebar or border click at (x, y) is on.
    fn tiling_resize(&self, con: ConId, dest: ClickDest, x: i32, y: i32, use_threshold: bool) -> Option<ClickOutcome> {
        if dest == ClickDest::Decoration {
            return self.tiling_resize_for_border(con, Direction::Up, use_threshold);
        }
        let c = self.get(con);
        let (r, w) = (c.rect, c.window_rect);
        let bsr = self.border_rect(con);
        let (ex, ey) = (x - r.x, y - r.y);
        let beside_window = ey >= bsr.y && ey <= r.height + bsr.height;
        if dest == ClickDest::Border && ey >= 0 && ey <= bsr.y && ex >= bsr.x && ex <= r.width + bsr.width {
            return self.tiling_resize_for_border(con, Direction::Up, false);
        }
        if ex >= 0 && ex <= bsr.x && beside_window {
            return self.tiling_resize_for_border(con, Direction::Left, false);
        }
        if ex >= w.x + w.width && beside_window {
            return self.tiling_resize_for_border(con, Direction::Right, false);
        }
        if ey >= w.y + w.height {
            return self.tiling_resize_for_border(con, Direction::Down, false);
        }
        None
    }

    /// i3's `floating_mod_on_tiled_client`: a resize at the border of `con` nearest to (x, y), if one border
    /// is strictly nearest.
    fn floating_mod_on_tiled_client(&self, con: ConId, x: i32, y: i32) -> Option<ClickOutcome> {
        let r = self.get(con).rect;
        let (left, top) = (x - r.x, y - r.y);
        let (right, bottom) = (r.width - left, r.height - top);
        let nearest = |d: i32, others: [i32; 3]| others.iter().all(|&o| d < o);
        let border = if nearest(right, [left, top, bottom]) {
            Direction::Right
        } else if nearest(left, [right, top, bottom]) {
            Direction::Left
        } else if nearest(top, [right, left, bottom]) {
            Direction::Up
        } else if nearest(bottom, [right, left, top]) {
            Direction::Down
        } else {
            return None;
        };
        self.tiling_resize_for_border(con, border, false)
    }

    /// i3's `tiling_resize_for_border`: the two containers sharing the border of `con` in `direction` (both
    /// with the same fullscreen mode), ordered left/top first.
    fn tiling_resize_for_border(&self, con: ConId, direction: Direction, use_threshold: bool) -> Option<ClickOutcome> {
        let (first, second) = self.resize_participants(con, direction, false);
        let second = second?;
        if self.get(first).fullscreen != self.get(second).fullscreen {
            return None;
        }
        let (first, second) = if direction.is_backwards() { (second, first) } else { (first, second) };
        let orientation = direction.orientation();
        let initial_position = self.resize_initial_position(first, second, orientation);
        Some(ClickOutcome::TilingResize { first, second, orientation, initial_position, use_threshold })
    }

    /// Where `resize_graphical_handler` puts the resize bar: the middle of the gap between the focused leaves
    /// of both containers (gaps are inside split containers).
    fn resize_initial_position(&self, first: ConId, second: ConId, orientation: Orientation) -> i32 {
        let owner = &Owner::User;
        let a = self.get(self.descend_focused_for(first, owner)).rect;
        let b = self.get(self.descend_focused_for(second, owner)).rect;
        if orientation == Orientation::Horizontal {
            b.x - (b.x - (a.x + a.width)) / 2
        } else {
            b.y - (b.y - (a.y + a.height)) / 2
        }
    }
}
