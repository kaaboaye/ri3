//! The tree: an arena of containers shaped like i3's (root → outputs → content → workspaces → containers),
//! with a focused container per owner (the user and each agent session) instead of one global focus.

use std::collections::HashMap;

use crate::con::*;
use crate::event::{Event, IpcEvent};
use crate::rect::Rect;
use crate::settings::Settings;

/// Name of i3's internal output and of the scratchpad workspace on it.
pub const INTERNAL_OUTPUT: &str = "__i3";
pub const SCRATCH_WORKSPACE: &str = "__i3_scratch";

pub struct Tree {
    cons: HashMap<ConId, Con>,
    next_id: u64,
    pub root: ConId,
    pub settings: Settings,
    /// The focused container of each owner (user, agents).
    focused: HashMap<Owner, ConId>,
    /// Name of the previously focused workspace per owner, for `workspace back_and_forth`.
    pub previous_workspace: HashMap<Owner, String>,
    pub(crate) events: Vec<IpcEvent>,
    pub scratch_workspace: ConId,
}

impl Tree {
    pub fn new(settings: Settings) -> Tree {
        let mut tree = Tree {
            cons: HashMap::new(),
            next_id: 1,
            root: ConId(0),
            settings,
            focused: HashMap::new(),
            previous_workspace: HashMap::new(),
            events: Vec::new(),
            scratch_workspace: ConId(0),
        };
        let root = tree.new_con(ConKind::Root);
        tree.get_mut(root).name = Some("root".into());
        tree.root = root;

        // The internal output holds the scratchpad workspace, like in i3.
        let output = tree.new_output_con(INTERNAL_OUTPUT, Rect::default(), Owner::User);
        let content = tree.output_content(output);
        let scratch = tree.new_con(ConKind::Workspace);
        {
            let ws = tree.get_mut(scratch);
            ws.name = Some(SCRATCH_WORKSPACE.into());
            ws.layout = Layout::SplitH;
        }
        tree.attach(scratch, content, true);
        tree.scratch_workspace = scratch;
        tree
    }

    // ----- arena -----

    pub fn get(&self, id: ConId) -> &Con {
        self.cons.get(&id).unwrap_or_else(|| panic!("no container {id:?}"))
    }

    pub fn get_mut(&mut self, id: ConId) -> &mut Con {
        self.cons.get_mut(&id).unwrap_or_else(|| panic!("no container {id:?}"))
    }

    pub fn try_get(&self, id: ConId) -> Option<&Con> {
        self.cons.get(&id)
    }

    pub fn exists(&self, id: ConId) -> bool {
        self.cons.contains_key(&id)
    }

    pub(crate) fn new_con(&mut self, kind: ConKind) -> ConId {
        let id = ConId(self.next_id);
        self.next_id += 1;
        self.cons.insert(id, Con::new(id, kind));
        id
    }

    pub(crate) fn free(&mut self, id: ConId) {
        self.cons.remove(&id);
    }

    pub fn all(&self) -> impl Iterator<Item = &Con> {
        self.cons.values()
    }

    // ----- structure -----

    pub fn parent(&self, id: ConId) -> Option<ConId> {
        self.get(id).parent
    }

    /// `id` and all its ancestors, innermost first.
    pub fn ancestors(&self, id: ConId) -> impl Iterator<Item = ConId> + '_ {
        std::iter::successors(Some(id), |&c| self.get(c).parent)
    }

    pub fn has_ancestor(&self, id: ConId, ancestor: ConId) -> bool {
        self.ancestors(id).skip(1).any(|c| c == ancestor)
    }

    pub fn ancestor_of_kind(&self, id: ConId, kind: ConKind) -> Option<ConId> {
        self.ancestors(id).find(|&c| self.get(c).kind == kind)
    }

    pub fn workspace_of(&self, id: ConId) -> Option<ConId> {
        self.ancestor_of_kind(id, ConKind::Workspace)
    }

    pub fn output_of(&self, id: ConId) -> Option<ConId> {
        self.ancestor_of_kind(id, ConKind::Output)
    }

    /// The `content` container of an output, which holds its workspaces.
    pub fn output_content(&self, output: ConId) -> ConId {
        *self
            .get(output)
            .nodes
            .iter()
            .find(|&&c| self.get(c).kind == ConKind::Con)
            .expect("output without content container")
    }

    pub fn is_internal_output(&self, output: ConId) -> bool {
        self.get(output).name() == INTERNAL_OUTPUT
    }

    pub fn is_floating(&self, id: ConId) -> bool {
        self.ancestors(id).any(|c| self.get(c).kind == ConKind::FloatingCon)
    }

    /// The `FloatingCon` wrapping `id`, if it floats.
    pub fn floating_con_of(&self, id: ConId) -> Option<ConId> {
        self.ancestor_of_kind(id, ConKind::FloatingCon)
    }

    pub fn is_window(&self, id: ConId) -> bool {
        self.get(id).window.is_some()
    }

    /// Children in the tiling list plus floating list.
    pub fn num_children(&self, id: ConId) -> usize {
        self.get(id).nodes.len()
    }

    /// All windows below `id` (including `id`), tiling and floating.
    pub fn windows_below(&self, id: ConId) -> Vec<ConId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(c) = stack.pop() {
            let con = self.get(c);
            if con.window.is_some() {
                out.push(c);
            }
            stack.extend(con.nodes.iter().rev());
            stack.extend(con.floating_nodes.iter().rev());
        }
        out
    }

    /// Whether the workspace has no windows at all (i3 closes such workspaces when leaving them).
    pub fn workspace_is_empty(&self, ws: ConId) -> bool {
        let con = self.get(ws);
        con.nodes.is_empty() && con.floating_nodes.is_empty()
    }

    /// Number of visible tiling children of a workspace, counting through tabbed/stacked like i3's
    /// `con_num_visible_children`.
    pub fn num_visible_children(&self, id: ConId) -> usize {
        let con = self.get(id);
        if matches!(con.layout, Layout::Tabbed | Layout::Stacked) && con.kind != ConKind::Workspace {
            return 1;
        }
        con.nodes
            .iter()
            .map(|&c| {
                let child = self.get(c);
                if child.is_leaf() { 1 } else { self.num_visible_children(c).max(1) }
            })
            .sum()
    }

    // ----- attaching -----

    /// Attaches `con` to `parent` like i3's `con_attach`: workspaces sorted by number, floating containers
    /// to the floating list, tiling containers after the parent's focused tiling child (unless
    /// `ignore_focus`). Workspaces with a `workspace_layout` get a wrapping container.
    pub fn attach(&mut self, con: ConId, parent: ConId, ignore_focus: bool) {
        let kind = self.get(con).kind;
        let mut target = parent;

        if kind == ConKind::Workspace {
            let num = self.get(con).num;
            let nodes = &self.get(parent).nodes;
            let pos = if num == -1 {
                nodes.len()
            } else {
                nodes
                    .iter()
                    .position(|&c| {
                        let n = self.get(c).num;
                        n == -1 || num < n
                    })
                    .unwrap_or(nodes.len())
            };
            self.get_mut(parent).nodes.insert(pos, con);
        } else if kind == ConKind::FloatingCon {
            self.get_mut(parent).floating_nodes.push(con);
        } else {
            let mut after = None;
            if !ignore_focus {
                after = self.get(parent).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
            }
            let p = self.get(parent);
            if self.get(con).window.is_some() && p.kind == ConKind::Workspace && p.workspace_layout != Layout::Default
            {
                target = self.workspace_attach_target(parent);
                after = None;
            }
            let nodes = &mut self.get_mut(target).nodes;
            match after.and_then(|a| nodes.iter().position(|&c| c == a)) {
                Some(i) if self.get(target).kind != ConKind::Output => {
                    self.get_mut(target).nodes.insert(i + 1, con)
                }
                _ => self.get_mut(target).nodes.push(con),
            }
        }
        self.get_mut(con).parent = Some(target);
        self.get_mut(target).focus.push(con);
    }

    /// For workspaces with `workspace_layout stacked|tabbed`: the container new windows go into, creating it
    /// (and moving existing children into it) when needed. i3's `workspace_attach_to`.
    fn workspace_attach_target(&mut self, ws: ConId) -> ConId {
        let layout = self.get(ws).workspace_layout;
        if self.get(ws).nodes.is_empty() {
            let new = self.new_con(ConKind::Con);
            self.get_mut(new).layout = layout;
            self.get_mut(new).parent = Some(ws);
            self.get_mut(ws).nodes.push(new);
            self.get_mut(ws).focus.push(new);
            return new;
        }
        // Use the focused tiling child if it already has the layout; otherwise the existing single child.
        let first = self.get(ws).nodes[0];
        if self.get(ws).nodes.len() == 1 && self.get(first).layout == layout && !self.get(first).is_leaf() {
            return first;
        }
        let focused = self.get(ws).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
        if let Some(f) = focused {
            if self.get(f).layout == layout && !self.get(f).is_leaf() {
                return f;
            }
        }
        first
    }

    /// Removes `con` from its parent's lists (it stays in the arena).
    pub fn detach(&mut self, con: ConId) {
        let Some(parent) = self.get(con).parent else { return };
        let p = self.get_mut(parent);
        p.nodes.retain(|&c| c != con);
        p.floating_nodes.retain(|&c| c != con);
        p.focus.retain(|&c| c != con);
        self.get_mut(con).parent = None;
    }

    /// Gives every child of a split container an equal share, keeping existing proportions where set
    /// (i3's `con_fix_percent`).
    pub fn fix_percent(&mut self, con: ConId) {
        let children = self.get(con).nodes.clone();
        if children.is_empty() {
            return;
        }
        let n = children.len() as f64;
        let total: f64 = children.iter().map(|&c| self.get(c).percent).sum();
        let has_unset = children.iter().any(|&c| self.get(c).percent <= 0.0);
        if has_unset {
            // New children get the average of the others; then normalize.
            let set: Vec<f64> = children.iter().map(|&c| self.get(c).percent).filter(|&p| p > 0.0).collect();
            let fill = if set.is_empty() { 1.0 / n } else { total / set.len() as f64 };
            for &c in &children {
                if self.get(c).percent <= 0.0 {
                    self.get_mut(c).percent = fill;
                }
            }
        }
        let total: f64 = children.iter().map(|&c| self.get(c).percent).sum();
        for &c in &children {
            let p = self.get(c).percent;
            self.get_mut(c).percent = if total > 0.0 { p / total } else { 1.0 / n };
        }
    }

    // ----- focus -----

    /// The focused container of `owner`.
    pub fn focused(&self, owner: &Owner) -> Option<ConId> {
        self.focused.get(owner).copied().filter(|&c| self.exists(c))
    }

    /// Focuses `con` for its owner: moves it to the front of every focus stack up to the root
    /// (i3's `con_focus`) and clears its urgency.
    pub fn focus(&mut self, con: ConId, owner: &Owner) {
        let mut child = con;
        while let Some(parent) = self.get(child).parent {
            let focus = &mut self.get_mut(parent).focus;
            focus.retain(|&c| c != child);
            focus.insert(0, child);
            child = parent;
        }
        self.focused.insert(owner.clone(), con);
        if self.get(con).urgent && self.get(con).is_leaf() {
            self.set_urgent(con, false);
        }
    }

    /// Follows the focus stacks down from `con` to a leaf (i3's `con_descend_focused`).
    pub fn descend_focused(&self, con: ConId) -> ConId {
        let mut next = con;
        while let Some(&first) = self.get(next).focus.first() {
            next = first;
        }
        next
    }

    /// Like [`Tree::descend_focused`] but skips floating containers (i3's `con_descend_tiling_focused`).
    pub fn descend_tiling_focused(&self, con: ConId) -> ConId {
        let mut next = con;
        loop {
            let found = self.get(next).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
            match found {
                Some(c) => next = c,
                None => return next,
            }
        }
    }

    pub fn set_urgent(&mut self, con: ConId, urgent: bool) {
        if self.get(con).urgent == urgent {
            return;
        }
        self.get_mut(con).urgent = urgent;
        if self.get(con).window.is_some() {
            self.push_event(Event::window("urgent", con));
        }
        // Propagate to parents: a container is urgent if any child is.
        let mut cur = self.get(con).parent;
        while let Some(p) = cur {
            let any = {
                let pc = self.get(p);
                pc.nodes.iter().chain(pc.floating_nodes.iter()).any(|&c| self.get(c).urgent)
            };
            if self.get(p).urgent == any {
                break;
            }
            self.get_mut(p).urgent = any;
            if self.get(p).kind == ConKind::Workspace {
                self.push_event(Event::workspace("urgent", Some(p), None));
                break;
            }
            cur = self.get(p).parent;
        }
    }

    // ----- outputs -----

    pub(crate) fn new_output_con(&mut self, name: &str, rect: Rect, owner: Owner) -> ConId {
        let output = self.new_con(ConKind::Output);
        {
            let o = self.get_mut(output);
            o.name = Some(name.to_string());
            o.layout = Layout::Output;
            o.rect = rect;
            o.owner = owner.clone();
        }
        self.attach(output, self.root, true);
        for (kind, name) in [(ConKind::Dockarea, "topdock"), (ConKind::Con, "content"), (ConKind::Dockarea, "bottomdock")]
        {
            let c = self.new_con(kind);
            let con = self.get_mut(c);
            con.name = Some(name.into());
            con.layout = if kind == ConKind::Dockarea { Layout::Dockarea } else { Layout::SplitH };
            con.owner = owner.clone();
            self.attach(c, output, true);
        }
        output
    }

    pub fn outputs(&self) -> Vec<ConId> {
        self.get(self.root).nodes.iter().copied().filter(|&o| !self.is_internal_output(o)).collect()
    }

    pub fn outputs_of(&self, owner: &Owner) -> Vec<ConId> {
        self.outputs().into_iter().filter(|&o| &self.get(o).owner == owner).collect()
    }

    pub fn output_by_name(&self, name: &str) -> Option<ConId> {
        self.outputs().into_iter().find(|&o| self.get(o).name() == name)
    }

    /// The focused output of `owner`: the first of its outputs in the root's focus stack.
    pub fn focused_output(&self, owner: &Owner) -> Option<ConId> {
        if let Some(f) = self.focused(owner) {
            if let Some(o) = self.output_of(f) {
                if !self.is_internal_output(o) {
                    return Some(o);
                }
            }
        }
        self.get(self.root)
            .focus
            .iter()
            .copied()
            .find(|&o| !self.is_internal_output(o) && &self.get(o).owner == owner)
    }

    /// The visible workspace on `output`.
    pub fn visible_workspace(&self, output: ConId) -> Option<ConId> {
        let content = self.output_content(output);
        self.get(content).focus.first().copied()
    }

    pub fn is_visible_workspace(&self, ws: ConId) -> bool {
        self.output_of(ws).is_some_and(|o| self.visible_workspace(o) == Some(ws))
    }

    pub fn workspaces(&self) -> Vec<ConId> {
        let mut out = Vec::new();
        for o in self.outputs() {
            out.extend(self.get(self.output_content(o)).nodes.iter().copied());
        }
        out
    }

    pub fn workspace_by_name(&self, name: &str) -> Option<ConId> {
        self.workspaces().into_iter().find(|&w| self.get(w).name() == name)
    }

    pub fn workspace_by_number(&self, num: i32) -> Option<ConId> {
        self.workspaces().into_iter().find(|&w| self.get(w).num == num)
    }

    /// Adds an output and gives it a workspace (i3's `init_ws_for_output`).
    pub fn add_output(&mut self, name: &str, rect: Rect, owner: Owner) -> ConId {
        if let Some(existing) = self.output_by_name(name) {
            self.set_output_rect(existing, rect);
            return existing;
        }
        let output = self.new_output_con(name, rect, owner.clone());

        // Move workspaces assigned to this output over from other outputs.
        for ws in self.workspaces() {
            let ws_name = self.get(ws).name().to_string();
            let current_output = self.output_of(ws).unwrap();
            if current_output != output
                && self.get(current_output).owner == owner
                && self.settings.assigned_output(&ws_name, self.get(ws).num).is_some_and(|o| o == name)
            {
                self.move_workspace_to_output(ws, output);
            }
        }

        if self.visible_workspace(output).is_none() {
            let ws_name = self.free_workspace_name_for(output);
            let ws = self.create_workspace(&ws_name, output);
            self.show_workspace_on_output(ws);
        }
        if self.focused(&owner).is_none() {
            let ws = self.visible_workspace(output).unwrap();
            let target = self.descend_focused(ws);
            self.focus(target, &owner);
        }
        self.push_event(Event::output_change());
        output
    }

    pub fn set_output_rect(&mut self, output: ConId, rect: Rect) {
        if self.get(output).rect != rect {
            self.get_mut(output).rect = rect;
        }
    }

    /// Removes an output, moving its workspaces to another output of the same owner (if any).
    pub fn remove_output(&mut self, output: ConId) {
        let owner = self.get(output).owner.clone();
        let Some(target) = self.outputs_of(&owner).into_iter().find(|&o| o != output) else {
            // Last output: keep everything until a new output appears.
            return;
        };
        let content = self.output_content(output);
        let workspaces = self.get(content).nodes.clone();
        for ws in workspaces {
            self.move_workspace_to_output(ws, target);
        }
        let focused_here = self.focused(&owner).is_some_and(|f| self.output_of(f) == Some(output));
        self.close_recursive(output);
        if focused_here {
            let ws = self.visible_workspace(target).unwrap();
            let next = self.descend_focused(ws);
            self.focus(next, &owner);
        }
        self.push_event(Event::output_change());
    }

    fn close_recursive(&mut self, con: ConId) {
        let children: Vec<ConId> = {
            let c = self.get(con);
            c.nodes.iter().chain(c.floating_nodes.iter()).copied().collect()
        };
        for child in children {
            self.close_recursive(child);
        }
        self.detach(con);
        self.free(con);
    }

    // ----- workspaces -----

    /// The name for a new workspace on `output`: its assigned workspace if one is free, else the lowest free
    /// number (i3's `create_workspace_on_output`).
    fn free_workspace_name_for(&self, output: ConId) -> String {
        let output_name = self.get(output).name().to_string();
        for (ws_name, outputs) in &self.settings.workspace_outputs {
            if outputs.first().is_some_and(|o| *o == output_name || o == "primary" && false)
                && self.workspace_by_name(ws_name).is_none()
            {
                return ws_name.clone();
            }
        }
        // Agent outputs number their workspaces from 11 so they never shadow the user's 1-10.
        let start = if self.get(output).owner == Owner::User { 1 } else { 11 };
        (start..)
            .map(|n| n.to_string())
            .find(|n| {
                self.workspace_by_name(n).is_none()
                    && self.workspace_by_number(n.parse().unwrap()).is_none()
                    && self.settings.assigned_output(n, n.parse().unwrap()).is_none_or(|o| o == output_name)
            })
            .unwrap()
    }

    pub(crate) fn create_workspace(&mut self, name: &str, output: ConId) -> ConId {
        let ws = self.new_con(ConKind::Workspace);
        let owner = self.get(output).owner.clone();
        let orientation_layout = self.default_layout_for(output);
        {
            let w = self.get_mut(ws);
            w.name = Some(name.to_string());
            w.num = workspace_number(name);
            w.layout = orientation_layout;
            w.last_split_layout = orientation_layout;
            w.owner = owner;
        }
        let workspace_layout = self.settings.workspace_layout;
        self.get_mut(ws).workspace_layout = workspace_layout;
        if let Some(gaps) = self.settings.workspace_gaps(name) {
            self.get_mut(ws).gaps = gaps;
        }
        let content = self.output_content(output);
        self.attach(ws, content, false);
        self.push_event(Event::workspace("init", Some(ws), None));
        ws
    }

    /// splith or splitv per `default_orientation` (auto: by the output's aspect ratio).
    fn default_layout_for(&self, output: ConId) -> Layout {
        match self.settings.default_orientation {
            Orientation::Horizontal => Layout::SplitH,
            Orientation::Vertical => Layout::SplitV,
            Orientation::None => {
                let r = self.get(output).rect;
                if r.height > r.width { Layout::SplitV } else { Layout::SplitH }
            }
        }
    }

    /// Makes `ws` the visible workspace of its output without changing focus.
    fn show_workspace_on_output(&mut self, ws: ConId) {
        let content = self.get(ws).parent.unwrap();
        let focus = &mut self.get_mut(content).focus;
        focus.retain(|&c| c != ws);
        focus.insert(0, ws);
    }

    /// The workspace called `name`, created on the owner's focused output (or its assigned output) if missing
    /// (i3's `workspace_get`).
    pub fn get_or_create_workspace(&mut self, name: &str, owner: &Owner) -> ConId {
        if let Some(ws) = self.workspace_by_name(name) {
            return ws;
        }
        let num = workspace_number(name);
        let output = self
            .settings
            .assigned_output(name, num)
            .and_then(|o| self.output_by_name(o))
            .filter(|&o| &self.get(o).owner == owner)
            .or_else(|| self.focused_output(owner))
            .expect("no output to create a workspace on");
        self.create_workspace(name, output)
    }

    /// Switches `owner` to `ws` (i3's `workspace_show`): shows it on its output, focuses its focused
    /// container, and closes the previous workspace if it is now empty and hidden.
    pub fn show_workspace(&mut self, ws: ConId, owner: &Owner) {
        let old_focused = self.focused(owner);
        let old_ws = old_focused.and_then(|f| self.workspace_of(f));
        if old_ws == Some(ws) {
            return;
        }
        if let Some(old) = old_ws {
            self.previous_workspace.insert(owner.clone(), self.get(old).name().to_string());
        }
        let output = self.output_of(ws).unwrap();
        let old_visible_here = self.visible_workspace(output);
        self.show_workspace_on_output(ws);
        let next = self.descend_focused(ws);
        self.focus(next, owner);

        // Sticky floating windows follow to the newly shown workspace on the same output.
        if let Some(prev) = old_visible_here.filter(|&p| p != ws) {
            self.move_sticky_windows(prev, ws);
        }

        self.push_event(Event::workspace("focus", Some(ws), old_ws));
        for old in [old_ws, old_visible_here].into_iter().flatten() {
            if old != ws && self.exists(old) && self.workspace_is_empty(old) && !self.is_visible_workspace(old) {
                self.close_workspace(old);
            }
        }
    }

    fn move_sticky_windows(&mut self, from: ConId, to: ConId) {
        let sticky: Vec<ConId> = self
            .get(from)
            .floating_nodes
            .iter()
            .copied()
            .filter(|&f| self.windows_below(f).iter().any(|&w| self.get(w).sticky) || self.get(f).sticky)
            .collect();
        for f in sticky {
            self.detach(f);
            self.attach(f, to, true);
        }
    }

    pub(crate) fn close_workspace(&mut self, ws: ConId) {
        if ws == self.scratch_workspace {
            return;
        }
        self.push_event(Event::workspace("empty", Some(ws), None));
        self.close_recursive(ws);
    }

    pub fn move_workspace_to_output(&mut self, ws: ConId, output: ConId) {
        let old_output = self.output_of(ws).unwrap();
        if old_output == output {
            return;
        }
        let was_visible = self.is_visible_workspace(ws);
        self.detach(ws);
        let content = self.output_content(output);
        self.attach(ws, content, true);
        // Keep the target output's visible workspace visible.
        if self.get(content).focus.len() > 1 {
            let focus = &mut self.get_mut(content).focus;
            if let Some(pos) = focus.iter().position(|&c| c == ws) {
                let w = focus.remove(pos);
                focus.push(w);
            }
        }
        // The old output must still show something.
        if was_visible {
            let old_content = self.output_content(old_output);
            if self.get(old_content).nodes.is_empty() {
                let name = self.free_workspace_name_for(old_output);
                let new_ws = self.create_workspace(&name, old_output);
                self.show_workspace_on_output(new_ws);
            }
        }
        self.push_event(Event::workspace("move", Some(ws), None));
    }

    // ----- windows -----

    /// Closes a container (and everything below it). Moves focus away first if needed, then removes
    /// split containers left empty (i3's `tree_close_internal` + `con_on_remove_child`).
    pub fn close(&mut self, con: ConId) {
        let parent = self.get(con).parent;
        let ws = self.workspace_of(con);
        let had_window = self.get(con).window.is_some();

        // Pick the next focus for every owner whose focus is inside the closed subtree.
        let owners: Vec<Owner> = self
            .focused
            .iter()
            .filter(|&(_, &f)| f == con || self.has_ancestor(f, con))
            .map(|(o, _)| o.clone())
            .collect();
        let next_focus = self.next_focused(con);

        if had_window {
            self.push_event(Event::window("close", con));
        }
        // Detach first so floating parents can be cleaned up.
        let floating_parent = parent.filter(|&p| self.get(p).kind == ConKind::FloatingCon);
        self.close_recursive(con);

        if let Some(fp) = floating_parent {
            if self.get(fp).nodes.is_empty() {
                self.close_recursive(fp);
            }
        } else if let Some(p) = parent {
            self.on_remove_child(p);
        }

        for owner in owners {
            let target = next_focus.filter(|&n| self.exists(n)).or_else(|| {
                ws.filter(|&w| self.exists(w)).map(|w| self.descend_focused(w))
            });
            if let Some(t) = target {
                self.focus(t, &owner);
            } else if let Some(o) = self.focused_output(&owner).or_else(|| self.outputs_of(&owner).first().copied()) {
                let w = self.visible_workspace(o).unwrap();
                let t = self.descend_focused(w);
                self.focus(t, &owner);
            }
        }
    }

    /// After a child was removed: split containers that became empty are closed; one-child split
    /// containers keep existing (i3 only flattens on explicit commands).
    fn on_remove_child(&mut self, con: ConId) {
        if !self.exists(con) {
            return;
        }
        let c = self.get(con);
        match c.kind {
            ConKind::Con if c.nodes.is_empty() && c.floating_nodes.is_empty() && c.window.is_none() => {
                let parent = c.parent;
                self.close_recursive(con);
                if let Some(p) = parent {
                    self.on_remove_child(p);
                }
            }
            ConKind::Con => self.fix_percent(con),
            ConKind::Workspace => {
                self.fix_percent(con);
                if self.workspace_is_empty(con) && !self.is_visible_workspace(con) {
                    self.close_workspace(con);
                }
            }
            _ => {}
        }
    }

    /// Where focus goes when `con` disappears (i3's `con_next_focused`): the next in its parent's focus
    /// stack, descended; for floating windows the next floating window or the tiling focus.
    pub fn next_focused(&self, con: ConId) -> Option<ConId> {
        if let Some(f) = self.floating_con_of(con) {
            let ws = self.workspace_of(f)?;
            let next = self.get(ws).focus.iter().copied().find(|&c| c != f);
            return next.map(|n| self.descend_focused(n)).or(Some(ws));
        }
        let mut cur = con;
        loop {
            let parent = self.get(cur).parent?;
            let p = self.get(parent);
            if let Some(&next) = p.focus.iter().find(|&&c| c != cur) {
                return Some(self.descend_focused(next));
            }
            if p.kind == ConKind::Workspace {
                return Some(parent);
            }
            cur = parent;
        }
    }

    pub(crate) fn push_event(&mut self, event: Event) {
        let event = self.serialize_event(event);
        self.events.push(event);
    }

    /// Events since the last call, for IPC subscribers.
    pub fn take_events(&mut self) -> Vec<IpcEvent> {
        std::mem::take(&mut self.events)
    }

    /// Containers with a window, in tree order.
    pub fn all_windows(&self) -> Vec<ConId> {
        self.windows_below(self.root)
    }

    pub fn find_window(&self, id: WindowId) -> Option<ConId> {
        self.cons.values().find(|c| c.window.as_ref().is_some_and(|w| w.id == Some(id))).map(|c| c.id)
    }
}
