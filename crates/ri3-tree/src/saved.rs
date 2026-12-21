//! The tree as text, for the ri3 that takes over when this one restarts: containers keep their ids, places,
//! marks and focus, windows the ids they had.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::con::{Con, ConId, ConKind, FullscreenMode, Owner, WindowId};
use crate::tree::Tree;

#[derive(Serialize, Deserialize)]
pub struct SavedTree {
    cons: Vec<Con>,
    next_id: u64,
    root: ConId,
    scratch_workspace: ConId,
    focused: Vec<(Owner, ConId)>,
    previous_workspace: Vec<(Owner, String)>,
    urgency_clock: u64,
}

/// Borrowed view of the tree for direct serialization without cloning containers or building a `Value`.
#[derive(Serialize)]
pub struct SavedTreeRef<'a> {
    cons: Vec<&'a Con>,
    next_id: u64,
    root: ConId,
    scratch_workspace: ConId,
    focused: Vec<(&'a Owner, ConId)>,
    previous_workspace: Vec<(&'a Owner, &'a str)>,
    urgency_clock: u64,
}

impl SavedTree {
    /// Whether every container is where its parent says, so the tree can be walked without surprises.
    fn is_sound(&self) -> bool {
        let cons: HashMap<ConId, &Con> = self.cons.iter().map(|c| (c.id, c)).collect();
        let (Some(root), Some(scratch)) = (cons.get(&self.root), cons.get(&self.scratch_workspace)) else { return false };
        let mut seen = HashSet::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let Some(con) = cons.get(&id).filter(|_| seen.insert(id)) else { return false };
            let children: HashSet<ConId> = con.nodes.iter().chain(&con.floating_nodes).copied().collect();
            let focusable: HashSet<ConId> = con.focus.iter().copied().collect();
            let belongs = |child: &ConId| cons.get(child).is_some_and(|c| c.parent == Some(id));
            if children != focusable || !children.iter().all(belongs) {
                return false;
            }
            stack.extend(children);
        }
        root.kind == ConKind::Root
            && root.parent.is_none()
            && scratch.kind == ConKind::Workspace
            && seen.len() == cons.len()
            && cons.len() == self.cons.len()
            && self.cons.iter().all(|c| c.id.0 < self.next_id)
            && self.focused.iter().all(|(_, con)| cons.contains_key(con))
    }
}

impl Tree {
    /// A borrowed snapshot of the tree that serializes in the same JSON format as [`Tree::save`].
    pub fn saved(&self) -> SavedTreeRef<'_> {
        let mut cons: Vec<&Con> = self.all().collect();
        cons.sort_by_key(|c| c.id);
        SavedTreeRef {
            cons,
            next_id: self.next_id,
            root: self.root,
            scratch_workspace: self.scratch_workspace,
            focused: self.focused.iter().map(|(owner, con)| (owner, *con)).collect(),
            previous_workspace: self.previous_workspace.iter().map(|(o, name)| (o, name.as_str())).collect(),
            urgency_clock: self.urgency_clock,
        }
    }

    pub fn save(&self) -> Value {
        serde_json::to_value(self.saved()).expect("containers are plain data")
    }

    /// Takes over a saved tree. Outputs have to be added and removed as usual afterwards. On an error this tree
    /// stays as it is.
    pub fn restore(&mut self, saved: Value) -> Result<(), String> {
        let saved: SavedTree = serde_json::from_value(saved).map_err(|err| err.to_string())?;
        self.restore_saved(saved)
    }

    /// Like [`Tree::restore`], from an already deserialized [`SavedTree`].
    pub fn restore_saved(&mut self, saved: SavedTree) -> Result<(), String> {
        if !saved.is_sound() {
            return Err("the containers do not fit together".into());
        }
        self.cons = saved.cons.into_iter().map(|c| (c.id, c)).collect();
        self.window_index.clear();
        self.fullscreen_output = 0;
        self.fullscreen_global = 0;
        for c in self.cons.values() {
            if let Some(id) = c.window.as_ref().and_then(|w| w.id) {
                self.window_index.insert(id, c.id);
            }
            match c.fullscreen {
                FullscreenMode::Output => self.fullscreen_output += 1,
                FullscreenMode::Global => self.fullscreen_global += 1,
                FullscreenMode::None => {}
            }
        }
        self.next_id = saved.next_id;
        self.root = saved.root;
        self.scratch_workspace = saved.scratch_workspace;
        self.focused = saved.focused.into_iter().collect();
        self.previous_workspace = saved.previous_workspace.into_iter().collect();
        self.urgency_clock = saved.urgency_clock;
        self.generation += 1;
        self.layout_dirty = true;
        self.mapped_dirty = true;
        self.last_layout_settings = None;
        for window in self.all_windows() {
            self.skip_matching_rules(window);
        }
        Ok(())
    }

    /// Closes the containers of windows that did not come back after a restart.
    pub fn close_missing(&mut self, exists: impl Fn(WindowId) -> bool) {
        for con in self.all_windows() {
            let id = self.get(con).window.as_ref().and_then(|w| w.id);
            if !id.is_some_and(&exists) {
                self.close(con);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ri3_config::command::CommandList;
    use ri3_config::criteria::{Criteria, Pattern};

    use super::*;
    use crate::Rect;
    use crate::settings::Settings;
    use crate::con::{AppFullscreen, FullscreenMode};
    use crate::{Layout, WindowInfo};

    /// Two outputs, two workspaces, a tabbed container, a mark, a floating and a scratchpad window.
    fn busy_tree() -> Tree {
        let mut tree = Tree::new(Settings::default());
        tree.add_output("A", Rect::new(0, 0, 1000, 600), Owner::User);
        tree.add_output("B", Rect::new(1000, 0, 1000, 600), Owner::User);
        let run = |tree: &mut Tree, n: u64, commands: &str| {
            tree.manage(WindowInfo { id: Some(WindowId(n)), title: Some(format!("w{n}")), ..Default::default() });
            tree.run_commands(&CommandList::parse(commands), &Owner::User);
        };
        run(&mut tree, 1, "split v; layout tabbed");
        run(&mut tree, 2, "mark here; title_format <b>%title</b>");
        run(&mut tree, 3, "focus parent; focus right; floating enable");
        run(&mut tree, 4, "move scratchpad");
        run(&mut tree, 5, "move container to workspace 7; workspace 7");
        tree.render(&[]);
        tree.take_events();
        tree
    }

    #[test]
    fn a_restored_tree_is_the_same() {
        let tree = busy_tree();
        let text = tree.save().to_string();
        let direct = serde_json::to_string(&tree.saved()).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&direct).unwrap(), serde_json::from_str::<Value>(&text).unwrap());
        let mut other = Tree::new(Settings::default());
        other.add_output("C", Rect::new(0, 0, 100, 100), Owner::User);
        other.restore_saved(serde_json::from_str(&direct).unwrap()).unwrap();
        assert_eq!(other.dump_node(other.root), tree.dump_node(tree.root));
        other.render(&[]);
        assert_eq!(other.snapshot(&[]), tree.snapshot(&[]));
        // New containers do not clash with old ones.
        let con = other.manage(WindowInfo { id: Some(WindowId(9)), ..Default::default() });
        assert!(tree.try_get(con).is_none());
    }

    #[test]
    fn windows_that_did_not_come_back_leave_no_holes() {
        let mut tree = busy_tree();
        tree.close_missing(|id| id == WindowId(2));
        assert_eq!(tree.all_windows().len(), 1);
        tree.render(&[]);
        let con = tree.find_window(WindowId(2)).unwrap();
        assert_eq!(tree.get(tree.parent(con).unwrap()).layout, Layout::Tabbed);
    }

    #[test]
    fn another_version_may_know_other_fields() {
        let tree = busy_tree();
        let mut saved = tree.save();
        for con in saved["cons"].as_array_mut().unwrap() {
            con.as_object_mut().unwrap().remove("sticky");
            con["from_the_future"] = serde_json::json!(1);
        }
        let mut other = Tree::new(Settings::default());
        other.restore(saved).unwrap();
        assert_eq!(other.all_windows().len(), tree.all_windows().len());
    }

    #[test]
    fn rules_do_not_run_again() {
        let title = Some(Pattern::Regex("w1".into()));
        let rule = (Criteria { title, ..Criteria::default() }, "floating enable".to_string());
        let settings = Settings { for_window: vec![rule], ..Settings::default() };
        let mut tree = Tree::new(settings.clone());
        tree.add_output("A", Rect::new(0, 0, 1000, 600), Owner::User);
        let con = tree.manage(WindowInfo { id: Some(WindowId(1)), title: Some("w1".into()), ..Default::default() });
        assert!(tree.is_floating(con));
        tree.run_commands(&CommandList::parse("floating disable"), &Owner::User);
        let mut other = Tree::new(settings);
        other.restore(tree.save()).unwrap();
        other.update_window(con, |w| w.title = Some("w1 changed".into()));
        assert!(!other.is_floating(con), "the user took it back");
    }

    /// Whether a window asked for its fullscreen decides what it is told, before a restart and after.
    #[test]
    fn who_made_a_window_fullscreen() {
        let mut tree = Tree::new(Settings::default());
        tree.add_output("A", Rect::new(0, 0, 1000, 600), Owner::User);
        let wishes = [Some(AppFullscreen::Asked), None, Some(AppFullscreen::AskedInCommand)];
        let mut cons = Vec::new();
        for (n, wish) in (1..).zip(wishes) {
            tree.run_commands(&CommandList::parse(&format!("workspace {n}")), &Owner::User);
            let con = tree.manage(WindowInfo { id: Some(WindowId(n)), ..Default::default() });
            tree.run_commands(&CommandList::parse("fullscreen enable"), &Owner::User);
            if let Some(wish) = wish {
                tree.set_app_fullscreen(con, wish);
            }
            cons.push(con);
        }
        let told = |tree: &Tree| cons.iter().map(|&c| tree.get(c).app_fullscreen).collect::<Vec<_>>();
        let wished = [AppFullscreen::Asked, AppFullscreen::No, AppFullscreen::AskedInCommand];
        assert_eq!(told(&tree), wished);
        let mut other = Tree::new(Settings::default());
        other.restore(tree.save()).unwrap();
        assert_eq!(told(&other), wished);
        // An older ri3 did not save it: the window is no longer told it is fullscreen.
        let mut saved = tree.save();
        for con in saved["cons"].as_array_mut().unwrap() {
            con.as_object_mut().unwrap().remove("app_fullscreen");
        }
        other.restore(saved).unwrap();
        assert_eq!(told(&other), [AppFullscreen::No; 3]);
        assert!(cons.iter().all(|&c| other.get(c).fullscreen == FullscreenMode::Output));
    }

    #[test]
    fn a_damaged_tree_is_refused() {
        let good = busy_tree().save();
        let mut tree = Tree::new(Settings::default());
        let before = tree.dump_node(tree.root);
        let mut without_a_child = good.clone();
        without_a_child["cons"].as_array_mut().unwrap().pop();
        assert!(tree.restore(without_a_child).is_err());
        let mut unfocusable = good.clone();
        unfocusable["cons"][0]["focus"] = serde_json::json!([]);
        assert!(tree.restore(unfocusable).is_err());
        assert!(tree.restore(serde_json::json!({ "cons": 5 })).is_err());
        assert_eq!(tree.dump_node(tree.root), before);
        assert!(tree.restore(good).is_ok());
    }
}
