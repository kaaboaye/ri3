//! New windows, floating, and window property changes.

use crate::con::*;
use crate::event::Event;
use crate::rect::Rect;
use crate::tree::Tree;

/// Window types that float by default, like in i3 (`_NET_WM_WINDOW_TYPE_DIALOG` etc.).
const FLOATING_TYPES: &[&str] = &["dialog", "utility", "toolbar", "splash", "menu", "dropdown_menu", "popup_menu"];

impl Tree {
    /// Places a new window like i3's `manage_window` + `tree_open_con`: next to the owner's focused
    /// container, floating for dialogs, transient and fixed-size windows; focused if it opened on the
    /// owner's focused workspace.
    pub fn manage(&mut self, info: WindowInfo) -> ConId {
        let owner = info.owner.clone();
        let focused = self.focused(&owner).or_else(|| {
            let o = self.outputs_of(&owner).first().copied()?;
            self.visible_workspace(o)
        });
        let Some(focused) = focused else { panic!("manage() without an output for {owner:?}") };

        // Transient windows open on their parent's workspace.
        let parent_ws = info
            .transient_for
            .and_then(|t| self.find_window(t))
            .and_then(|c| self.workspace_of(c))
            .filter(|&ws| self.get(ws).owner == owner);
        let open_at = match parent_ws {
            Some(ws) if Some(ws) != self.workspace_of(focused) => self.descend_tiling_focused(ws),
            _ => focused,
        };

        let nc = self.open_con(open_at);
        let should_float = info.window_type.as_deref().is_some_and(|t| FLOATING_TYPES.contains(&t))
            || info.transient_for.is_some()
            || matches!((info.min_size, info.max_size), (Some(min), Some(max)) if min == max && min.0 > 0);
        let requested = info.requested_size;
        {
            let c = self.get_mut(nc);
            c.window = Some(info);
            c.owner = owner.clone();
        }
        self.get_mut(nc).border_style = self.settings.default_border;
        if let Some((w, h)) = requested {
            self.get_mut(nc).geometry = Rect::new(0, 0, w, h);
        }

        if should_float {
            self.floating_enable(nc, true, &owner);
            self.get_mut(nc).floating = FloatingState::AutoOn;
        }

        let ws = self.workspace_of(nc);
        let focused_ws = self.focused(&owner).and_then(|f| self.workspace_of(f));
        let blocked_by_fullscreen = ws.and_then(|w| self.fullscreen_covering(w)).is_some_and(|fs| {
            let fs_window = self.get(fs).window.as_ref().and_then(|w| w.id);
            fs_window.is_none_or(|fw| !self.is_transient_for(nc, fw))
        });
        if ws.is_some() && ws == focused_ws && !blocked_by_fullscreen {
            self.focus(nc, &owner);
        }
        self.push_event(Event::window("new", nc));
        nc
    }

    /// Creates an empty container next to `focused` (i3's `tree_open_con` with no explicit parent).
    pub fn open_con(&mut self, focused: ConId) -> ConId {
        let mut parent = if self.get(focused).kind == ConKind::Workspace {
            focused
        } else {
            self.get(focused).parent.expect("focused container without parent")
        };
        if self.get(parent).kind == ConKind::FloatingCon {
            let ws = self.workspace_of(parent).unwrap();
            parent = self.descend_tiling_focused(ws);
            if self.get(parent).kind != ConKind::Workspace {
                parent = self.get(parent).parent.unwrap();
            }
        }
        let nc = self.new_con(ConKind::Con);
        let owner = self.get(parent).owner.clone();
        {
            let c = self.get_mut(nc);
            c.layout = Layout::SplitH;
            c.owner = owner;
        }
        self.attach(nc, parent, false);
        let actual_parent = self.get(nc).parent.unwrap();
        self.fix_percent(actual_parent);
        nc
    }

    /// Makes `con` float (i3's `floating_enable`). `automatic` applies `default_floating_border`.
    pub fn floating_enable(&mut self, con: ConId, automatic: bool, owner: &Owner) -> bool {
        if self.is_floating(con) || self.get(con).kind == ConKind::Workspace {
            return false;
        }
        let Some(ws) = self.workspace_of(con) else { return false };
        let set_focus = self.focused(owner) == Some(con);

        // Remember where in the workspace's focus stack the floating container should go.
        let mut ancestor = con;
        let mut focus_before_parent = true;
        while let Some(p) = self.get(ancestor).parent {
            if p == ws {
                break;
            }
            focus_before_parent &= self.get(p).focus.first() == Some(&ancestor);
            ancestor = p;
        }
        let ws_focus = self.get(ws).focus.clone();
        let anc_pos = ws_focus.iter().position(|&c| c == ancestor);

        let old_parent = self.get(con).parent.unwrap();
        self.detach(con);
        self.fix_percent(old_parent);

        let nc = self.new_con(ConKind::FloatingCon);
        let ws_owner = self.get(ws).owner.clone();
        {
            let c = self.get_mut(nc);
            c.layout = Layout::SplitH;
            c.parent = Some(ws);
            c.owner = ws_owner;
        }
        self.get_mut(ws).floating_nodes.insert(0, nc);
        let insert_at = if set_focus {
            0
        } else {
            match (anc_pos, focus_before_parent) {
                (Some(i), true) => i,
                (Some(i), false) => i + 1,
                (None, _) => self.get(ws).focus.len(),
            }
        };
        let fh = &mut self.get_mut(ws).focus;
        let at = insert_at.min(fh.len());
        fh.insert(at, nc);

        // Drop the old parent if it became an empty split container.
        if old_parent != ws
            && self.exists(old_parent)
            && matches!(self.get(old_parent).kind, ConKind::Con | ConKind::FloatingCon)
            && self.get(old_parent).nodes.is_empty()
            && self.get(old_parent).window.is_none()
        {
            self.close(old_parent);
        }

        let mut rect = self.get(con).geometry;
        if rect.width == 0 && rect.height == 0 {
            for &child in &self.get(con).nodes {
                let g = self.get(child).geometry;
                rect.width += g.width;
                rect.height = rect.height.max(g.height);
            }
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
            self.floating_center(nc, ws_rect);
        }
        if set_focus {
            self.focus(con, owner);
        }
        self.push_event(Event::window("floating", con));
        true
    }

    /// Puts a floating container back into the tiling layout (i3's `floating_disable`).
    pub fn floating_disable(&mut self, con: ConId, owner: &Owner) -> bool {
        let Some(fc) = self.floating_con_of(con) else { return false };
        let Some(ws) = self.workspace_of(con) else { return false };
        let was_focused = self.focused(owner) == Some(con);
        let tiling_focused = self.descend_tiling_focused(ws);
        self.detach(con);
        self.close(fc);
        if !self.exists(ws) {
            return false;
        }
        if self.get(tiling_focused).kind == ConKind::Workspace || !self.exists(tiling_focused) {
            self.attach(con, ws, false);
        } else {
            let parent = self.get(tiling_focused).parent.unwrap();
            let pos = self.get(parent).nodes.iter().position(|&c| c == tiling_focused).unwrap();
            self.get_mut(parent).nodes.insert(pos + 1, con);
            self.get_mut(parent).focus.push(con);
            self.get_mut(con).parent = Some(parent);
        }
        self.get_mut(con).percent = 0.0;
        let parent = self.get(con).parent.unwrap();
        self.fix_percent(parent);
        self.get_mut(con).floating = FloatingState::UserOff;
        if was_focused {
            self.focus(con, owner);
        }
        self.push_event(Event::window("floating", con));
        true
    }

    /// Clamps a floating container to `floating_minimum_size` / `floating_maximum_size`.
    pub fn floating_check_size(&mut self, fc: ConId) {
        let (min_w, min_h) = self.settings.floating_minimum_size;
        let (max_w, max_h) = self.settings.floating_maximum_size;
        let ws_rect = self.workspace_of(fc).map(|w| self.workspace_area(w)).unwrap_or_default();
        let r = &mut self.get_mut(fc).rect;
        if min_w > 0 {
            r.width = r.width.max(min_w);
        }
        if min_h > 0 {
            r.height = r.height.max(min_h);
        }
        let max_w = if max_w == 0 { ws_rect.width } else { max_w };
        let max_h = if max_h == 0 { ws_rect.height } else { max_h };
        if max_w > 0 {
            r.width = r.width.min(max_w);
        }
        if max_h > 0 {
            r.height = r.height.min(max_h);
        }
    }

    /// The workspace's rectangle, or its output's before the first layout pass.
    pub fn workspace_area(&self, ws: ConId) -> Rect {
        let r = self.get(ws).rect;
        if r.width > 0 && r.height > 0 {
            return r;
        }
        self.output_of(ws).map(|o| self.get(o).rect).unwrap_or_default()
    }

    pub fn floating_center(&mut self, fc: ConId, within: Rect) {
        let r = &mut self.get_mut(fc).rect;
        r.x = within.x + (within.width - r.width) / 2;
        r.y = within.y + (within.height - r.height) / 2;
    }

    /// Updates a window's properties; emits a `title` event when the title changed.
    pub fn update_window(&mut self, con: ConId, update: impl FnOnce(&mut WindowInfo)) {
        let Some(window) = self.get_mut(con).window.as_mut() else { return };
        let old_title = window.title.clone();
        update(window);
        let changed = window.title != old_title;
        if changed {
            self.push_event(Event::window("title", con));
        }
    }
}
