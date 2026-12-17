//! `focus_follows_mouse` (i3's `handle_enter_notify`, `handle_motion_notify` and
//! `check_crossing_screen_boundary`).

use super::*;

impl Tree {
    /// The container the pointer at (x, y) is in, as i3's EnterNotify sees it: a window (anywhere on its
    /// frame), a tabbed or stacked container when over its tab bar, or the visible workspace of the output when
    /// over empty space. `None` outside the user's outputs.
    ///
    /// X11 only reports entering a window, so the compositor calls [`Tree::focus_follows_mouse`] when this
    /// changes as the pointer moves. When the layout changes under a resting pointer, or a drag ends, it updates
    /// what it remembers without calling it (i3 ignores the EnterNotify events its own changes and ungrabs
    /// cause).
    pub fn hover_target(&self, x: i32, y: i32) -> Option<ConId> {
        let output = self.output_containing(x, y, &Owner::User)?;
        let ws = self.visible_workspace(output)?;
        let Some(Click { con, dest }) = self.click_at(x, y) else { return Some(ws) };
        let parent = self.get(con).parent.unwrap();
        let p = self.get(parent);
        Some(match p.kind {
            ConKind::Dockarea => ws,
            _ if dest == ClickDest::Decoration && matches!(p.layout, Layout::Tabbed | Layout::Stacked) => parent,
            _ => con,
        })
    }

    /// Focus follows the pointer onto (x, y), see [`Tree::hover_target`]: entering a window focuses it
    /// (without raising it), entering a tab bar focuses what the tabbed container shows (it does not switch
    /// tabs), and empty space focuses the output's visible workspace. Like any focus change this sends the
    /// `workspace` and `window` focus events; the pointer is never warped. Returns whether focus changed.
    pub fn focus_follows_mouse(&mut self, x: i32, y: i32) -> bool {
        if !self.settings.focus_follows_mouse {
            return false;
        }
        let owner = &Owner::User;
        let before = self.focused(owner);
        match self.hover_target(x, y) {
            None => return false,
            Some(ws) if self.get(ws).kind == ConKind::Workspace => self.check_crossing_screen_boundary(x, y),
            Some(con) if Some(con) != before => {
                if let Some(ws) = self.workspace_of(con)
                    && Some(ws) != before.and_then(|f| self.workspace_of(f))
                {
                    self.show_workspace(ws, owner);
                }
                let next = self.descend_focused_for(con, owner);
                self.focus(next, owner);
            }
            Some(_) => {}
        }
        self.announce_focus();
        self.focused(owner) != before
    }

    /// i3's `check_crossing_screen_boundary`: focuses what the output under (x, y) shows. Without a window
    /// under the pointer this is how focus moves to another output.
    fn check_crossing_screen_boundary(&mut self, x: i32, y: i32) {
        let owner = &Owner::User;
        let Some(output) = self.output_containing(x, y, owner) else { return };
        let next = self.descend_focused_for(self.output_content(output), owner);
        if let Some(ws) = self.workspace_of(next) {
            self.show_workspace(ws, owner);
        }
        self.focus(next, owner);
    }
}
