//! Desktops as X11's EWMH sees them (i3's `ewmh.c`): every workspace of the user's outputs is a desktop, numbered
//! in the order of the outputs and their workspaces. Pagers, `wmctrl` and `xdotool` switch desktops and move windows
//! by these numbers; the compositor writes them onto the root window and onto every X11 window.

use crate::con::*;
use crate::tree::Tree;

/// `_NET_WM_DESKTOP` of a window that is on every desktop.
pub const ALL_DESKTOPS: u32 = 0xFFFF_FFFF;

impl Tree {
    /// The workspaces that are desktops, in their order (i3's `FOREACH_NONINTERNAL`).
    pub fn ewmh_desktops(&self) -> Vec<ConId> {
        let outputs = self.outputs_of(&Owner::User);
        let workspaces = outputs.into_iter().flat_map(|o| self.get(self.output_content(o)).nodes.clone());
        workspaces.filter(|&ws| !self.get(ws).is_internal()).collect()
    }

    /// The desktop of the workspace `con` is on (i3's `ewmh_get_workspace_index`).
    pub fn ewmh_desktop_of(&self, con: ConId) -> Option<u32> {
        let ws = self.workspace_of(con)?;
        self.ewmh_desktops().iter().position(|&w| w == ws).map(|i| i as u32)
    }

    /// The workspace that is desktop `index` (i3's `ewmh_get_workspace_by_index`).
    pub fn ewmh_desktop(&self, index: u32) -> Option<ConId> {
        self.ewmh_desktops().get(index as usize).copied()
    }

    /// What a window's `_NET_WM_DESKTOP` says: its desktop, or all of them for a sticky floating window and for one in
    /// the scratchpad, which can be shown anywhere (i3's `ewmh_update_wm_desktop_recursively`). `None` if it is on no
    /// desktop.
    pub fn ewmh_wm_desktop(&self, con: ConId) -> Option<u32> {
        let c = self.get(con);
        let ws = self.workspace_of(con)?;
        if (c.sticky && c.floating.is_on()) || self.get(ws).is_internal() {
            return Some(ALL_DESKTOPS);
        }
        self.ewmh_desktop_of(con)
    }

    /// A window asked to be on every desktop: it floats and sticks, like in i3.
    pub fn stick_to_all_desktops(&mut self, con: ConId) {
        let owner = self.get(con).owner.clone();
        if self.floating_enable(con, false, &owner) {
            self.get_mut(con).floating = FloatingState::AutoOn;
            self.get_mut(con).sticky = true;
            let focused = self.focused(&owner);
            self.push_sticky_windows(focused, &owner);
            self.run_for_window(con);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::con::{Owner, WindowId, WindowInfo};
    use crate::rect::Rect;
    use crate::settings::Settings;
    use crate::tree::Tree;

    use super::ALL_DESKTOPS;

    fn tree() -> Tree {
        let mut tree = Tree::new(Settings::default());
        tree.add_output("A", Rect::new(0, 0, 1000, 800), Owner::User);
        tree.add_output("B", Rect::new(1000, 0, 1000, 800), Owner::User);
        tree
    }

    fn window(tree: &mut Tree, id: u64) -> crate::con::ConId {
        tree.manage(WindowInfo { id: Some(WindowId(id)), class: Some(format!("w{id}")), ..Default::default() })
    }

    fn names(tree: &Tree) -> Vec<String> {
        tree.ewmh_desktops().iter().map(|&ws| tree.get(ws).name().to_string()).collect()
    }

    #[test]
    fn desktops_follow_outputs_and_their_workspaces() {
        let mut tree = tree();
        assert_eq!(names(&tree), ["1", "2"]);
        let w = window(&mut tree, 1);
        tree.run_command_str("workspace 5", &Owner::User);
        assert_eq!(names(&tree), ["1", "5", "2"]);
        assert_eq!(tree.ewmh_desktop_of(w), Some(0));
        assert_eq!(tree.ewmh_desktop(1).map(|ws| tree.get(ws).name().to_string()), Some("5".into()));
        assert_eq!(tree.ewmh_desktop(3), None);
    }

    #[test]
    fn scratchpad_and_sticky_floating_windows_are_on_all_desktops() {
        let mut tree = tree();
        let w = window(&mut tree, 1);
        assert_eq!(tree.ewmh_wm_desktop(w), Some(0));
        tree.run_command_str("sticky enable", &Owner::User);
        assert_eq!(tree.ewmh_wm_desktop(w), Some(0), "sticky only counts when it floats");
        tree.run_command_str("floating enable", &Owner::User);
        assert_eq!(tree.ewmh_wm_desktop(w), Some(ALL_DESKTOPS));
        tree.run_command_str("sticky disable, move scratchpad", &Owner::User);
        assert_eq!(tree.ewmh_wm_desktop(w), Some(ALL_DESKTOPS));
        assert!(!tree.ewmh_desktops().iter().any(|&ws| tree.get(ws).is_internal()));
    }

    #[test]
    fn windows_open_on_the_desktop_they_ask_for() {
        let mut tree = tree();
        let info = |id, desktop, modal, sticky| WindowInfo {
            id: Some(WindowId(id)),
            desktop,
            modal,
            sticky,
            ..Default::default()
        };
        let w = tree.manage(info(1, Some(1), false, false));
        assert_eq!(tree.workspace_of(w).map(|ws| tree.get(ws).name().to_string()), Some("2".into()));
        assert!(!tree.get(w).floating.is_on());
        let w = tree.manage(info(2, Some(9), false, false));
        assert_eq!(tree.workspace_of(w).map(|ws| tree.get(ws).name().to_string()), Some("1".into()), "no such desktop");
        let w = tree.manage(info(3, Some(ALL_DESKTOPS), false, false));
        assert!(tree.get(w).floating.is_on() && tree.get(w).sticky);
        let w = tree.manage(info(4, None, true, true));
        assert!(tree.get(w).floating.is_on() && tree.get(w).sticky, "modal dialogs float");
        assert_eq!(tree.get(w).window.as_ref().map(|w| (w.desktop, w.modal, w.sticky)), Some((None, false, false)));
    }

    #[test]
    fn a_window_on_all_desktops_floats_and_follows_the_workspace() {
        let mut tree = tree();
        let w = window(&mut tree, 1);
        tree.stick_to_all_desktops(w);
        assert!(tree.get(w).floating.is_on() && tree.get(w).sticky);
        tree.run_command_str("workspace 7", &Owner::User);
        assert_eq!(tree.workspace_of(w).map(|ws| tree.get(ws).name().to_string()), Some("7".into()));
    }
}
