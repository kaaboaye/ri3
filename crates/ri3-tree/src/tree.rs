//! The tree: an arena of containers shaped like i3's (root → outputs → content → workspaces → containers),
//! with a focused container per owner (the user and each agent session) instead of one global focus.

use std::collections::HashMap;

use crate::commands::Effect;
use crate::con::*;
use crate::event::{Event, IpcEvent};
use crate::id_map::IdMap;
use crate::rect::Rect;
use crate::settings::{LayoutSettingsKey, Settings};

/// Name of i3's internal output and of the scratchpad workspace on it.
pub const INTERNAL_OUTPUT: &str = "__i3";
pub const SCRATCH_WORKSPACE: &str = "__i3_scratch";

pub struct Tree {
    pub(crate) cons: IdMap<ConId, Con>,
    pub(crate) next_id: u64,
    pub root: ConId,
    pub settings: Settings,
    /// The focused container of each owner (user, agents).
    pub(crate) focused: IdMap<Owner, ConId>,
    /// Name of the previously focused workspace per owner, for `workspace back_and_forth`.
    pub previous_workspace: HashMap<Owner, String>,
    pub(crate) events: Vec<IpcEvent>,
    /// Bitmask of [`ri3_ipc::EventType::bit`] currently subscribed to. Defaults to all events so
    /// standalone callers and unit tests observe them; the compositor updates it from IPC clients.
    event_mask: u32,
    /// Effects produced outside of [`Tree::run_commands`] (by `for_window` rules), see [`Tree::take_effects`].
    pub(crate) pending_effects: Vec<Effect>,
    /// The user's focused window as last announced with a `window::focus` event.
    announced_focus: Option<(ConId, Option<WindowId>)>,
    /// Counts changes to the containers and the focus, so that [`Tree::announce_focus`], which runs at every turn of the
    /// compositor's event loop, looks at the tree only when something changed since it last did.
    pub(crate) generation: u64,
    focus_announced_at: u64,
    /// Pointer position for the user (fast path without hashing) and per agent owner, for `move position mouse`.
    pub(crate) user_pointer: Option<(i32, i32)>,
    pub(crate) pointers: HashMap<Owner, (i32, i32)>,
    /// Sequence number handed out when a window becomes urgent.
    pub(crate) urgency_clock: u64,
    pub scratch_workspace: ConId,
    /// The usable areas of the outputs the last [`Tree::render`] had, to lay out again in the middle of a command.
    pub(crate) last_usable: Vec<(ConId, Rect)>,
    /// The container of each window, so that [`Tree::find_window`] does not go through all containers.
    pub(crate) window_index: IdMap<WindowId, ConId>,
    /// How many containers have `fullscreen` set to `Output` and to `Global` (the field, not
    /// [`Tree::fullscreen_mode`]): with none, [`Tree::fullscreen_con`] has nothing to search for.
    pub(crate) fullscreen_output: usize,
    pub(crate) fullscreen_global: usize,
    /// Whether anything changed since the last [`Tree::render`] that it has to lay out: every change through
    /// [`Tree::get_mut`] counts. See also [`Tree::focus_change_needs_layout`].
    pub(crate) layout_dirty: bool,
    /// Whether an output shows another workspace since the last [`Tree::render`].
    pub(crate) mapped_dirty: bool,
    /// What [`Tree::render`] reads of the settings, as it last laid the tree out: compared every time, so that
    /// `tree.settings` changed directly counts too.
    pub(crate) last_layout_settings: Option<LayoutSettingsKey>,
}

impl Tree {
    pub fn new(settings: Settings) -> Tree {
        let mut tree = Tree {
            cons: IdMap::default(),
            next_id: 1,
            root: ConId(0),
            settings,
            focused: IdMap::default(),
            previous_workspace: HashMap::new(),
            events: Vec::new(),
            event_mask: u32::MAX,
            pending_effects: Vec::new(),
            announced_focus: None,
            generation: 0,
            focus_announced_at: 0,
            user_pointer: None,
            pointers: HashMap::new(),
            urgency_clock: 0,
            scratch_workspace: ConId(0),
            last_usable: Vec::new(),
            window_index: IdMap::default(),
            fullscreen_output: 0,
            fullscreen_global: 0,
            layout_dirty: true,
            mapped_dirty: true,
            last_layout_settings: None,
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
        self.generation += 1;
        self.layout_dirty = true;
        self.cons.get_mut(&id).unwrap_or_else(|| panic!("no container {id:?}"))
    }

    /// Mutable access that leaves the layout as it is ([`Tree::render`] skips laying out an unchanged tree): only for
    /// focus stacks, and only where they cannot change any container's geometry. The visible workspace of an output
    /// sets `mapped_dirty` instead, the front child of a tabbed or stacked container `layout_dirty`. Debug builds
    /// check every skipped layout against a full one.
    pub(crate) fn get_mut_focus_only(&mut self, id: ConId) -> &mut Con {
        self.generation += 1;
        self.cons.get_mut(&id).unwrap_or_else(|| panic!("no container {id:?}"))
    }

    /// Sets `con`'s window info and keeps `window_index` in sync.
    pub(crate) fn set_window_info(&mut self, con: ConId, window: Option<WindowInfo>) {
        if let Some(old_id) = self.get(con).window.as_ref().and_then(|w| w.id) {
            self.window_index.remove(&old_id);
        }
        if let Some(new_id) = window.as_ref().and_then(|w| w.id) {
            self.window_index.insert(new_id, con);
        }
        self.get_mut(con).window = window;
    }

    /// Sets `con`'s fullscreen mode and keeps `fullscreen_output`/`fullscreen_global` counts in sync.
    pub(crate) fn set_con_fullscreen(&mut self, con: ConId, mode: FullscreenMode) {
        let old = self.get(con).fullscreen;
        if old == mode {
            return;
        }
        match old {
            FullscreenMode::Output => self.fullscreen_output = self.fullscreen_output.saturating_sub(1),
            FullscreenMode::Global => self.fullscreen_global = self.fullscreen_global.saturating_sub(1),
            FullscreenMode::None => {}
        }
        match mode {
            FullscreenMode::Output => self.fullscreen_output += 1,
            FullscreenMode::Global => self.fullscreen_global += 1,
            FullscreenMode::None => {}
        }
        self.get_mut(con).fullscreen = mode;
    }

    pub fn try_get(&self, id: ConId) -> Option<&Con> {
        self.cons.get(&id)
    }

    pub fn exists(&self, id: ConId) -> bool {
        self.cons.contains_key(&id)
    }

    /// A new detached container. Like i3's `con_new`, every container starts with the configured
    /// `default_border`.
    pub(crate) fn new_con(&mut self, kind: ConKind) -> ConId {
        let id = ConId(self.next_id);
        self.next_id += 1;
        let mut con = Con::new(id, kind);
        con.border_style = self.settings.default_border;
        self.generation += 1;
        self.layout_dirty = true;
        self.cons.insert(id, con);
        id
    }

    pub(crate) fn free(&mut self, id: ConId) {
        self.generation += 1;
        self.layout_dirty = true;
        if let Some(removed) = self.cons.remove(&id) {
            if let Some(win_id) = removed.window.as_ref().and_then(|w| w.id)
                && self.window_index.get(&win_id) == Some(&id)
            {
                self.window_index.remove(&win_id);
            }
            match removed.fullscreen {
                FullscreenMode::Output => self.fullscreen_output = self.fullscreen_output.saturating_sub(1),
                FullscreenMode::Global => self.fullscreen_global = self.fullscreen_global.saturating_sub(1),
                FullscreenMode::None => {}
            }
        }
    }

    pub fn all(&self) -> impl Iterator<Item = &Con> {
        self.cons.values()
    }

    /// All containers of `owner` in creation order (i3's `all_cons` list).
    pub fn cons_of(&self, owner: &Owner) -> Vec<ConId> {
        let mut ids: Vec<ConId> = self.cons.values().filter(|c| &c.owner == owner).map(|c| c.id).collect();
        ids.sort();
        ids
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

    /// Whether `id` is a dock client (direct child of a `Dockarea`).
    pub fn is_dock(&self, id: ConId) -> bool {
        self.get(id).parent.is_some_and(|p| self.get(p).kind == ConKind::Dockarea)
    }

    /// The top or bottom `Dockarea` container of `output`.
    pub fn output_dockarea(&self, output: ConId, dock: Dock) -> Option<ConId> {
        let wanted = match dock {
            Dock::Top => "topdock",
            Dock::Bottom => "bottomdock",
            Dock::None => return None,
        };
        self.get(output).nodes.iter().copied().find(|&c| self.get(c).kind == ConKind::Dockarea && self.get(c).name() == wanted)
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

    /// Whether `id` is inside a floating container.
    pub fn is_floating(&self, id: ConId) -> bool {
        self.ancestors(id).any(|c| self.get(c).kind == ConKind::FloatingCon)
    }

    /// The `FloatingCon` wrapping `id` (or `id` itself), if it floats (i3's `con_inside_floating`).
    pub fn floating_con_of(&self, id: ConId) -> Option<ConId> {
        self.ancestor_of_kind(id, ConKind::FloatingCon)
    }

    pub fn is_window(&self, id: ConId) -> bool {
        self.get(id).window.is_some()
    }

    /// Number of tiling children (i3's `con_num_children`).
    pub fn num_children(&self, id: ConId) -> usize {
        self.get(id).nodes.len()
    }

    /// All windows below `id` (including `id`), tiling and floating.
    pub fn for_each_window_below(&self, id: ConId, mut f: impl FnMut(ConId)) {
        let mut stack = [ConId(0); 64];
        let mut len = 1usize;
        stack[0] = id;
        let mut overflow: Vec<ConId> = Vec::new();
        while let Some(c) = overflow.pop().or_else(|| {
            if len > 0 {
                len -= 1;
                Some(stack[len])
            } else {
                None
            }
        }) {
            let con = self.get(c);
            if con.window.is_some() {
                f(c);
            }
            for &child in con.nodes.iter().rev().chain(con.floating_nodes.iter().rev()) {
                if len < stack.len() {
                    stack[len] = child;
                    len += 1;
                } else {
                    overflow.push(child);
                }
            }
        }
    }

    pub fn windows_below(&self, id: ConId) -> Vec<ConId> {
        let mut out = Vec::with_capacity(8);
        self.for_each_window_below(id, |c| out.push(c));
        out
    }

    /// Whether the workspace has no windows at all (i3 closes such workspaces when leaving them).
    pub fn workspace_is_empty(&self, ws: ConId) -> bool {
        !self.get(ws).has_children()
    }

    /// Number of visible tiling children of a workspace, counting through tabbed/stacked like i3's
    /// Number of visible tiling leaves under `id` (i3's `con_num_visible_children`).
    pub fn num_visible_children(&self, id: ConId) -> usize {
        let con = self.get(id);
        let visible_child = if matches!(con.layout, Layout::Tabbed | Layout::Stacked) {
            con.focus.first().copied()
        } else {
            None
        };
        let mut count = 0;
        for &c in &con.nodes {
            if visible_child.is_some_and(|first| first != c) {
                continue;
            }
            if self.get(c).is_leaf() {
                count += 1;
            } else {
                count += self.num_visible_children(c);
            }
        }
        count
    }

    // ----- attaching -----

    /// Attaches `con` to `parent` like i3's `con_attach`: workspaces sorted by number, floating containers
    /// to the floating list, tiling containers after the parent's focused tiling child (unless
    /// `ignore_focus`). Windows attached to a workspace with a `workspace_layout` go into a new container
    /// with that layout.
    pub fn attach(&mut self, con: ConId, parent: ConId, ignore_focus: bool) {
        self.attach_after(con, parent, None, ignore_focus);
    }

    /// i3's `_con_attach`: like [`Tree::attach`], but a tiling container goes right after `previous` when
    /// given (and focus is ignored).
    pub(crate) fn attach_after(&mut self, con: ConId, parent: ConId, previous: Option<ConId>, ignore_focus: bool) {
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
            let mut after = previous;
            if !ignore_focus {
                let focused_tiling =
                    self.get(parent).focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
                after = focused_tiling.or(after);
            }
            let p = self.get(parent);
            if self.get(con).window.is_some() && p.kind == ConKind::Workspace && p.workspace_layout != Layout::Default {
                target = self.workspace_attach_to(parent);
                after = None;
            }
            let position = after.and_then(|a| self.get(target).nodes.iter().position(|&c| c == a));
            match position {
                Some(i) if self.get(target).kind != ConKind::Output => self.get_mut(target).nodes.insert(i + 1, con),
                _ => self.get_mut(target).nodes.push(con),
            }
        }
        self.get_mut(con).parent = Some(target);
        self.get_mut(target).focus.push(con);
    }

    /// The container a window attached to `ws` goes into (i3's `workspace_attach_to`): the workspace itself,
    /// or a new container with the workspace's `workspace_layout`.
    pub(crate) fn workspace_attach_to(&mut self, ws: ConId) -> ConId {
        let layout = self.get(ws).workspace_layout;
        if layout == Layout::Default {
            return ws;
        }
        let new = self.new_con(ConKind::Con);
        let owner = self.get(ws).owner.clone();
        {
            let c = self.get_mut(new);
            c.layout = layout;
            c.owner = owner;
        }
        self.attach(new, ws, false);
        self.fix_percent(ws);
        new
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

    /// Normalizes the children's shares of a split container (i3's `con_fix_percent`): children without a
    /// share get the average of the others (the running total, as i3 computes it), then all are scaled to
    /// sum up to 1.
    pub fn fix_percent(&mut self, con: ConId) {
        let children = self.get(con).nodes.clone();
        if children.is_empty() {
            return;
        }
        let mut total: f64 = 0.0;
        let mut with_percent = 0;
        for &c in &children {
            let p = self.get(c).percent;
            if p > 0.0 {
                total += p;
                with_percent += 1;
            }
        }
        if with_percent != children.len() {
            for &c in &children {
                if self.get(c).percent <= 0.0 {
                    let share = if with_percent == 0 { 1.0 } else { total / with_percent as f64 };
                    self.get_mut(c).percent = share;
                    total += share;
                }
            }
        }
        if total == 0.0 {
            for &c in &children {
                self.get_mut(c).percent = 1.0 / children.len() as f64;
            }
        } else if total != 1.0 {
            for &c in &children {
                self.get_mut(c).percent /= total;
            }
        }
    }

    // ----- focus -----

    /// The focused container of `owner`.
    pub fn focused(&self, owner: &Owner) -> Option<ConId> {
        self.focused.get(owner).copied().filter(|&c| self.exists(c))
    }

    /// Makes `con` what `owner` has focused, without touching the focus stacks (see [`Tree::focus`]).
    pub(crate) fn set_focused(&mut self, owner: &Owner, con: ConId) {
        self.generation += 1;
        self.focused.insert(owner.clone(), con);
    }

    /// Focuses `con` for `owner`: moves it to the front of every focus stack up to the root (i3's
    /// `con_focus`) and clears its urgency. Which workspace an output shows is not a focus matter (i3 tracks
    /// it separately), so the workspace order of an output's content container is left alone; see
    /// [`Tree::show_workspace`].
    pub fn focus(&mut self, con: ConId, owner: &Owner) {
        if self.get(con).kind == ConKind::Dockarea || self.is_dock(con) {
            return;
        }
        let mut child = con;
        while let Some(parent) = self.get(child).parent {
            if self.get(child).kind != ConKind::Workspace {
                // The child in front of a tabbed or stacked container counts for smart borders and gaps
                // (`num_visible_children`), so bringing another one to the front lays the tree out again.
                let selects_tab = matches!(self.get(parent).layout, Layout::Tabbed | Layout::Stacked);
                let focus = &mut self.get_mut_focus_only(parent).focus;
                if focus.first() != Some(&child) {
                    focus.retain(|&c| c != child);
                    focus.insert(0, child);
                    self.layout_dirty |= selects_tab;
                }
            }
            child = parent;
        }
        self.set_focused(owner, con);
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

    /// Like [`Tree::descend_focused`] but skips floating containers, and stops at the container its owner focused, a
    /// split container or workspace after `focus parent` (i3's `con_descend_tiling_focused`).
    pub fn descend_tiling_focused(&self, con: ConId) -> ConId {
        self.descend_tiling_focused_for(con, &self.get(con).owner)
    }

    /// Sets or clears a container's urgency (i3's `con_set_urgency`), updating its parents and workspace.
    /// A window focused by its owner never becomes urgent.
    pub fn set_urgent(&mut self, con: ConId, urgent: bool) {
        let owner = self.get(con).owner.clone();
        if urgent && self.focused(&owner) == Some(con) {
            return;
        }
        let old = self.get(con).urgent;
        self.get_mut(con).urgent = urgent;
        if self.get(con).window.is_some() {
            let since = if urgent {
                self.urgency_clock += 1;
                Some(self.urgency_clock)
            } else {
                None
            };
            self.get_mut(con).urgent_since = since;
        }
        self.update_parents_urgency(con);
        if let Some(ws) = self.workspace_of(con) {
            self.update_workspace_urgency(ws);
        }
        if old != urgent {
            self.push_event(Event::window("urgent", con));
        }
    }

    /// i3's `con_update_parents_urgency`: split containers up to the workspace are urgent while any child is.
    pub(crate) fn update_parents_urgency(&mut self, con: ConId) {
        if self.get(con).kind == ConKind::Workspace {
            return;
        }
        let urgent = self.get(con).urgent;
        let mut parent = self.get(con).parent;
        while let Some(p) = parent.filter(|&p| !matches!(self.get(p).kind, ConKind::Workspace | ConKind::Dockarea)) {
            if urgent {
                self.get_mut(p).urgent = true;
            } else if !self.has_urgent_child(p) {
                self.get_mut(p).urgent = false;
            }
            parent = self.get(p).parent;
        }
    }

    /// i3's `con_has_urgent_child` (tiling children only).
    pub(crate) fn has_urgent_child(&self, con: ConId) -> bool {
        let c = self.get(con);
        if c.is_leaf() { c.urgent } else { c.nodes.iter().any(|&n| self.has_urgent_child(n)) }
    }

    /// Recomputes a workspace's urgency from all its descendants (i3's `workspace_update_urgent_flag`).
    pub(crate) fn update_workspace_urgency(&mut self, ws: ConId) {
        fn any_urgent(tree: &Tree, con: ConId) -> bool {
            let c = tree.get(con);
            c.nodes.iter().chain(&c.floating_nodes).any(|&n| tree.get(n).urgent || any_urgent(tree, n))
        }
        let urgent = any_urgent(self, ws);
        if self.get(ws).urgent != urgent {
            self.get_mut(ws).urgent = urgent;
            self.push_event(Event::workspace("urgent", Some(ws), None));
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
        for (kind, name) in
            [(ConKind::Dockarea, "topdock"), (ConKind::Con, "content"), (ConKind::Dockarea, "bottomdock")]
        {
            let c = self.new_con(kind);
            let con = self.get_mut(c);
            con.name = Some(name.into());
            con.layout = if kind == ConKind::Dockarea { Layout::Dockarea } else { Layout::SplitH };
            con.owner = owner.clone();
            self.attach(c, output, true);
        }
        // Focus content ahead of the dock areas, like i3's output_init_con.
        let content = self.output_content(output);
        let focus = &mut self.get_mut(output).focus;
        focus.retain(|&c| c != content);
        focus.insert(0, content);
        output
    }

    pub fn outputs(&self) -> Vec<ConId> {
        self.get(self.root).nodes.iter().copied().filter(|&o| !self.is_internal_output(o)).collect()
    }

    pub fn outputs_of(&self, owner: &Owner) -> Vec<ConId> {
        self.outputs().into_iter().filter(|&o| &self.get(o).owner == owner).collect()
    }

    pub fn output_by_name(&self, name: &str) -> Option<ConId> {
        self.get(self.root)
            .nodes
            .iter()
            .copied()
            .find(|&o| !self.is_internal_output(o) && self.get(o).name() == name)
    }

    /// The focused output of `owner`: the first of its outputs in the root's focus stack.
    pub fn focused_output(&self, owner: &Owner) -> Option<ConId> {
        if let Some(f) = self.focused(owner)
            && let Some(o) = self.output_of(f)
            && !self.is_internal_output(o)
        {
            return Some(o);
        }
        self.get(self.root).focus.iter().copied().find(|&o| !self.is_internal_output(o) && &self.get(o).owner == owner)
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

    /// Adds an output and gives it a workspace, or gives the output of that name its new rectangle; see
    /// [`Tree::set_outputs`].
    pub fn add_output(&mut self, name: &str, rect: Rect, owner: Owner) -> ConId {
        if let Some(existing) = self.output_by_name(name) {
            self.set_output_rect(existing, rect);
            return existing;
        }
        let old = self.scratchpad_rect();
        let output = self.new_output_con(name, rect, owner.clone());
        self.adjust_scratchpad(old);
        self.init_output(output, &owner);
        output
    }

    /// Makes `owner`'s outputs these (in the order the backend has them), like i3's `randr_query_outputs`
    /// (i3/src/randr.c:1004-1061): outputs there already get their new rectangle, every new one is in the tree before
    /// the ones that went away give their workspaces to another (see [`Tree::remove_output`]) and before any new one gets
    /// workspaces. So a workspace assigned to a later output is made there, not on an earlier one first and moved; at
    /// the start, as with a dock that brings several monitors at once. Without any output, the tree keeps the last one
    /// until another one comes.
    pub fn set_outputs(&mut self, outputs: &[(String, Rect)], owner: &Owner) {
        let old = self.scratchpad_rect();
        let mut new = Vec::new();
        for (name, rect) in outputs {
            match self.output_by_name(name) {
                Some(existing) => self.resize_output(existing, *rect),
                None => new.push(self.new_output_con(name, *rect, owner.clone())),
            }
        }
        for con in self.outputs_of(owner) {
            if !outputs.iter().any(|(name, _)| name == self.get(con).name()) {
                self.detach_output(con);
            }
        }
        self.adjust_scratchpad(old);
        for output in new {
            self.init_output(output, owner);
        }
    }

    /// Gives a new output its workspaces (i3's `init_ws_for_output`): the ones assigned to it, the ones it had when it
    /// was last removed, else a new one.
    fn init_output(&mut self, output: ConId, owner: &Owner) {
        let owner = owner.clone();
        let name = self.get(output).name().to_string();
        let name = name.as_str();
        let focused_ws = self.focused(&owner).and_then(|f| self.workspace_of(f));
        let mut shown = None;
        // init_ws_for_output walks all_cons in creation order (i3/src/randr.c:466).
        // Each move can allocate the next free number on its old output.
        let mut workspaces = self.workspaces();
        workspaces.sort_unstable();
        for ws in workspaces {
            let old_output = self.output_of(ws).unwrap();
            if old_output == output || self.get(old_output).owner != owner {
                continue;
            }
            let displaced = self.get(ws).displaced.as_ref().filter(|d| d.output == name);
            // One coming back is shown if it was when its output went; one assigned here if it was shown where it was,
            // as i3's workspace_move_to_output does (i3/src/workspace.c:1133-1136).
            let was_visible = match displaced {
                Some(d) => d.visible,
                None => self.is_visible_workspace(ws),
            };
            let assigned = self.output_assigned_to(self.get(ws).name(), self.get(ws).num, &owner);
            if displaced.is_none() && assigned != Some(output) {
                continue;
            }
            self.move_workspace_to_output(ws, output);
            self.get_mut(ws).displaced = None;
            if focused_ws == Some(ws) || (was_visible && shown != focused_ws) {
                shown = Some(ws);
            }
        }
        if let Some(ws) = shown {
            self.show_workspace_on_output(ws);
        }
        // What was shown here before and is empty goes, as in i3 (on_remove_child of the previously visible one,
        // i3/src/workspace.c:1142-1159): no empty workspace stays hidden.
        for ws in self.get(self.output_content(output)).nodes.clone() {
            if Some(ws) != focused_ws && !self.is_visible_workspace(ws) && self.workspace_is_empty(ws) {
                self.close_workspace(ws);
            }
        }

        // Return dock clients that were displaced when this output went away (e.g. a sleeping DisplayPort monitor).
        for other in self.outputs_of(&owner) {
            if other == output {
                continue;
            }
            for child in self.get(other).nodes.clone() {
                if self.get(child).kind != ConKind::Dockarea {
                    continue;
                }
                for dock in self.get(child).nodes.clone() {
                    if self.get(dock).displaced.as_ref().is_none_or(|d| d.output != name) {
                        continue;
                    }
                    let side = self.get(dock).window.as_ref().map_or(Dock::Top, |w| w.dock);
                    let side = if side == Dock::None { Dock::Top } else { side };
                    if let Some(dest) = self.output_dockarea(output, side) {
                        self.detach(dock);
                        self.attach(dock, dest, true);
                        self.get_mut(dock).displaced = None;
                    }
                }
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
        self.focus_again_on(output, &owner);
        self.push_event(Event::output_change());
    }

    /// When the focused workspace moved to `output` with the monitors, the output is first in the root's focus stack
    /// too, as after i3's `workspace_show` of it (i3/src/randr.c:533-535, 894).
    fn focus_again_on(&mut self, output: ConId, owner: &Owner) {
        if let Some(focused) = self.focused(owner).filter(|&f| self.output_of(f) == Some(output)) {
            self.focus(focused, owner);
        }
    }

    /// Where the focus is at the start: on the output with the pointer, else on the first one, like in i3. It need not be
    /// there by itself: a workspace assigned to a list of outputs moves to the first one of them when that appears.
    pub fn focus_initial_output(&mut self, owner: &Owner) {
        let pointer = self.pointer_position(owner).unwrap_or_default();
        let output =
            self.output_containing(pointer.0, pointer.1, owner).or_else(|| self.outputs_of(owner).first().copied());
        if let Some(ws) = output.and_then(|o| self.visible_workspace(o)) {
            let target = self.descend_focused(ws);
            self.focus(target, owner);
        }
    }

    fn scratchpad_rect(&self) -> Rect {
        if self.get(self.scratch_workspace).floating_nodes.is_empty() {
            return Rect::default();
        }
        self.output_rect(self.output_of(self.scratch_workspace).unwrap())
    }

    // Like i3's scratchpad_fix_resolution, scale once after the whole monitor
    // change. Rounding at every intermediate resolution would lose position.
    fn adjust_scratchpad(&mut self, old: Rect) {
        let new = self.scratchpad_rect();
        if old != new {
            self.fix_floating_coordinates(self.scratch_workspace, old, new);
        }
    }

    /// Moves or resizes an output; floating windows keep their relative position (i3's `output_change_mode`). With an
    /// automatic `default_orientation`, a workspace with at most one tiling child takes the orientation of the new shape,
    /// and so does that child if it is a split container (a monitor turned to portrait splits its empty workspaces
    /// vertically, i3/src/randr.c:562-579).
    pub fn set_output_rect(&mut self, output: ConId, rect: Rect) {
        let old = self.scratchpad_rect();
        self.resize_output(output, rect);
        self.adjust_scratchpad(old);
    }

    fn resize_output(&mut self, output: ConId, rect: Rect) {
        let old = self.get(output).rect;
        if old == rect {
            return;
        }
        self.get_mut(output).rect = rect;
        for ws in self.get(self.output_content(output)).nodes.clone() {
            self.fix_floating_coordinates(ws, old, rect);
        }
        if self.settings.default_orientation != Orientation::None {
            return;
        }
        let layout = if rect.height > rect.width { Layout::SplitV } else { Layout::SplitH };
        for ws in self.get(self.output_content(output)).nodes.clone() {
            if self.get(ws).nodes.len() > 1 {
                continue;
            }
            self.get_mut(ws).layout = layout;
            if let Some(&child) = self.get(ws).nodes.first()
                && matches!(self.get(child).layout, Layout::SplitH | Layout::SplitV)
            {
                self.get_mut(child).layout = layout;
            }
        }
    }

    /// Removes an output. Its workspaces move to another output of the same owner like in i3's `move_content`
    /// (empty ones close unless the owner is on them), and what was focused stays focused and visible.
    ///
    /// On X11 a monitor that is switched off stays part of the layout until a tool like xrandr removes it. Here
    /// it is gone at once, also when a DisplayPort monitor merely goes to sleep, so (unlike in i3) the
    /// workspaces return when the output does.
    pub fn remove_output(&mut self, output: ConId) {
        let old = self.scratchpad_rect();
        self.detach_output(output);
        self.adjust_scratchpad(old);
    }

    fn detach_output(&mut self, output: ConId) {
        let owner = self.get(output).owner.clone();
        let Some(target) = self.outputs_of(&owner).into_iter().find(|&o| o != output) else {
            // Last output: keep everything until a new output appears.
            return;
        };
        let name = self.get(output).name().to_string();
        let visible = self.visible_workspace(output);
        let focused_ws = self.focused(&owner).and_then(|f| self.workspace_of(f));
        for ws in self.get(self.output_content(output)).nodes.clone() {
            if self.get(ws).focus.is_empty() && focused_ws != Some(ws) {
                self.close_workspace(ws);
                continue;
            }
            let here = Displaced { output: name.clone(), visible: visible == Some(ws) };
            let displaced = self.get_mut(ws).displaced.take().unwrap_or(here);
            self.transfer_workspace(ws, target);
            self.get_mut(ws).displaced = Some(displaced);
        }
        // Move dock clients to the surviving output's matching dockarea, like i3's move_content, remembering their
        // original output so they return when it wakes up.
        for child in self.get(output).nodes.clone() {
            if self.get(child).kind != ConKind::Dockarea {
                continue;
            }
            for dock in self.get(child).nodes.clone() {
                let side = self.get(dock).window.as_ref().map_or(Dock::Top, |w| w.dock);
                let side = if side == Dock::None { Dock::Top } else { side };
                if let Some(dest) = self.output_dockarea(target, side) {
                    let here = Displaced { output: name.clone(), visible: true };
                    let displaced = self.get_mut(dock).displaced.take().unwrap_or(here);
                    self.detach(dock);
                    self.attach(dock, dest, true);
                    self.get_mut(dock).displaced = Some(displaced);
                }
            }
        }
        self.close_recursive(output);
        if let Some(ws) = focused_ws.filter(|&ws| self.output_of(ws) == Some(target)) {
            let previous = self.visible_workspace(target);
            self.show_workspace_on_output(ws);
            if let Some(previous) = previous {
                self.on_remove_child(previous);
            }
        }
        self.focus_again_on(target, &owner);
        self.push_event(Event::output_change());
    }

    pub(crate) fn close_recursive(&mut self, con: ConId) {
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
    pub(crate) fn free_workspace_name_for(&self, output: ConId) -> String {
        let owner = &self.get(output).owner;
        for (ws_name, _) in &self.settings.workspace_outputs {
            if self.output_assigned_to(ws_name, -1, owner) == Some(output) && self.workspace_by_name(ws_name).is_none() {
                return ws_name.clone();
            }
        }
        self.free_workspace_number_for(output)
    }

    /// The lowest number free for a new workspace on `output`: no workspace has it, and it is not assigned to another
    /// output (i3's `create_workspace_on_output`).
    pub(crate) fn free_workspace_number_for(&self, output: ConId) -> String {
        let owner = &self.get(output).owner;
        // Agent outputs number their workspaces from 11 so they never shadow the user's 1-10.
        let start = if *owner == Owner::User { 1 } else { 11 };
        (start..)
            .find(|&n| {
                self.workspace_by_name(&n.to_string()).is_none()
                    && self.workspace_by_number(n).is_none()
                    && self.output_assigned_to(&n.to_string(), n, owner).is_none_or(|o| o == output)
            })
            .unwrap()
            .to_string()
    }

    pub(crate) fn create_workspace(&mut self, name: &str, output: ConId) -> ConId {
        let ws = self.new_con(ConKind::Workspace);
        let owner = self.get(output).owner.clone();
        let output_rect = self.get(output).rect;
        let orientation_layout = self.default_layout_for(output);
        {
            let w = self.get_mut(ws);
            w.name = Some(name.to_string());
            w.num = workspace_number(name);
            w.layout = orientation_layout;
            w.last_split_layout = orientation_layout;
            w.owner = owner;
        }
        // What i3's `_workspace_apply_default_orientation` does: only an automatic orientation looks at the output, and
        // sets the rectangle to it on the way. It shows while a fullscreen window keeps the workspace from being laid out.
        if self.settings.default_orientation == Orientation::None {
            self.get_mut(ws).rect = output_rect;
        }
        let workspace_layout = self.settings.workspace_layout;
        self.get_mut(ws).workspace_layout = workspace_layout;
        self.get_mut(ws).gaps = self.settings.gaps_for_workspace(name, workspace_number(name));
        let content = self.output_content(output);
        self.attach(ws, content, false);
        self.push_event(Event::workspace("init", Some(ws), None));
        ws
    }

    /// Replaces the settings with those of a reloaded config. Workspaces get the gaps it has for them; gaps changed by
    /// commands are gone, like in i3.
    pub fn apply_settings(&mut self, settings: Settings) {
        self.settings = settings;
        self.layout_dirty = true;
        for ws in self.workspaces().into_iter().chain([self.scratch_workspace]).collect::<Vec<_>>() {
            let w = self.get(ws);
            let gaps = self.settings.gaps_for_workspace(w.name(), w.num);
            self.get_mut(ws).gaps = gaps;
        }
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
    pub(crate) fn show_workspace_on_output(&mut self, ws: ConId) {
        let content = self.get(ws).parent.unwrap();
        let focus = &mut self.get_mut_focus_only(content).focus;
        if focus.first() != Some(&ws) {
            focus.retain(|&c| c != ws);
            focus.insert(0, ws);
            self.mapped_dirty = true;
        }
    }

    /// Makes `ws` the one its output shows once the visible one goes elsewhere: something happened there last. (In i3 the
    /// focus is there for a moment.)
    pub(crate) fn show_workspace_next(&mut self, ws: ConId) {
        let content = self.get(ws).parent.unwrap();
        let shown = &mut self.get_mut_focus_only(content).focus;
        if shown.first() != Some(&ws) {
            shown.retain(|&w| w != ws);
            let idx = 1.min(shown.len());
            shown.insert(idx, ws);
            if idx == 0 {
                self.mapped_dirty = true;
            }
        }
    }

    /// The workspace called `name` among `owner`'s workspaces (case-insensitively, like i3's
    /// `get_existing_workspace_by_name`). Each owner has its own workspace names.
    pub fn workspace_named(&self, owner: &Owner, name: &str) -> Option<ConId> {
        self.find_workspace(owner, |ws| ws.name().eq_ignore_ascii_case(name))
    }

    /// The owner's workspace with number `num` (i3's `get_existing_workspace_by_num`).
    pub fn workspace_numbered(&self, owner: &Owner, num: i32) -> Option<ConId> {
        self.find_workspace(owner, |ws| ws.num == num)
    }

    /// The first matching workspace of an output, where a later output's match wins like in i3.
    fn find_workspace(&self, owner: &Owner, matches: impl Fn(&Con) -> bool) -> Option<ConId> {
        for &o in self.get(self.root).nodes.iter().rev() {
            if self.is_internal_output(o) || &self.get(o).owner != owner {
                continue;
            }
            if let Some(&ws) = self.get(self.output_content(o)).nodes.iter().find(|&&w| matches(self.get(w))) {
                return Some(ws);
            }
        }
        None
    }

    /// The workspace called `name`, created on the owner's focused output (or its assigned output) if missing
    /// (i3's `workspace_get`).
    pub fn get_or_create_workspace(&mut self, name: &str, owner: &Owner) -> ConId {
        if let Some(ws) = self.workspace_named(owner, name) {
            return ws;
        }
        let num = workspace_number(name);
        let output = self
            .output_assigned_to(name, num, owner)
            .or_else(|| self.focused_output(owner))
            .expect("no output to create a workspace on");
        self.create_workspace(name, output)
    }

    /// Switches `owner` to `ws` (i3's `workspace_show`): shows it on its output, focuses its focused
    /// container, closes the workspace the output showed before if it is empty, and pushes sticky windows
    /// to the visible workspaces.
    pub fn show_workspace(&mut self, ws: ConId, owner: &Owner) {
        if self.get(ws).is_internal() {
            return;
        }
        let Some(output) = self.output_of(ws) else { return };
        let old = self.visible_workspace(output);
        self.show_workspace_on_output(ws);
        let current = self.focused(owner).and_then(|f| self.workspace_of(f));
        if current == Some(ws) {
            return;
        }
        let mut old_focus = old.map(|o| self.descend_focused_for(o, owner));
        if let Some(cur) = current.filter(|&c| !self.get(c).is_internal()) {
            self.previous_workspace.insert(owner.clone(), self.get(cur).name().to_string());
        }
        let next = self.descend_focused_for(ws, owner);
        self.focus(next, owner);
        if owner == &Owner::User {
            self.push_event(Event::workspace("focus", Some(ws), current));
        }

        if let Some(old) = old.filter(|&o| o != ws && self.workspace_is_empty(o) && !self.is_visible_workspace(o)) {
            self.close_workspace(old);
            if old_focus == Some(old) {
                old_focus = None;
            }
        }
        self.push_sticky_windows(old_focus, owner);
    }

    /// With `mouse_warping output`, asks the compositor to move the user's pointer into the focused container
    /// when focus ended up on another output than `before` (and the pointer is not there already), like i3
    /// does when it pushes focus changes.
    pub(crate) fn warp_pointer_if_output_changed(&mut self, before: Option<ConId>) {
        if !self.settings.mouse_warping {
            return;
        }
        let Some(focused) = self.focused(&Owner::User) else { return };
        let Some(after) = self.output_of(focused).filter(|&o| Some(o) != before && !self.is_internal_output(o)) else {
            return;
        };
        let rect = self.get(focused).rect;
        // `focused.rect` may still be on the previous output before `render()` runs (e.g. after
        // `move workspace to output`); only use it when it already lies on `after`.
        let rect = if rect.width > 0 && rect.height > 0 && self.output_from_rect(rect, &Owner::User) == Some(after) {
            rect
        } else {
            self.get(after).rect
        };
        if self.pointer_position(&Owner::User).is_some_and(|(x, y)| rect.contains(x, y)) {
            return;
        }
        let (x, y) = rect.center();
        self.pending_effects.push(Effect::WarpPointer { x, y });
    }

    pub(crate) fn close_workspace(&mut self, ws: ConId) {
        if ws == self.scratch_workspace {
            return;
        }
        self.push_event(Event::workspace("empty", Some(ws), None));
        self.close_recursive(ws);
        // tree_close_internal lays out the tree when it closes a workspace too (i3/src/workspace.c:535).
        self.relayout();
    }

    /// Moves a workspace to another output when outputs come and go, keeping the target output's visible
    /// workspace visible and giving the old output a new workspace if it would be left without one.
    fn move_workspace_to_output(&mut self, ws: ConId, output: ConId) {
        let old_output = self.output_of(ws).unwrap();
        // The old output's new workspace first, as in i3 (its `init` before the `move`, i3/src/workspace.c:1083-1112).
        if self.get(self.output_content(old_output)).nodes.len() == 1 {
            let owner = self.get(old_output).owner.clone();
            let new_ws = self.create_replacement_workspace(old_output, &owner);
            self.transfer_workspace(ws, output);
            self.show_workspace_on_output(new_ws);
        } else {
            self.transfer_workspace(ws, output);
        }
    }

    /// Moves a workspace behind the ones `output` has, which keeps showing the same one.
    fn transfer_workspace(&mut self, ws: ConId, output: ConId) {
        let old_output = self.output_of(ws).unwrap();
        self.detach(ws);
        let content = self.output_content(output);
        self.attach(ws, content, true);
        let focus = &mut self.get_mut(content).focus;
        focus.retain(|&c| c != ws);
        focus.push(ws);
        self.fix_floating_coordinates(ws, self.get(old_output).rect, self.get(output).rect);
        self.push_event(Event::workspace("move", Some(ws), None));
    }

    /// Keeps a workspace's floating windows at the same relative position when its output area changes.
    fn fix_floating_coordinates(&mut self, ws: ConId, from: Rect, to: Rect) {
        for fc in self.get(ws).floating_nodes.clone() {
            self.floating_fix_coordinates(fc, from, to);
        }
    }

    // ----- windows -----

    /// Closes a container (and everything below it) like i3's `tree_close_internal`: clears its urgency,
    /// moves the focus of every owner focused inside it to the next container (i3's `con_next_focused`),
    /// then lets the parent clean up (empty split containers and floating containers close, empty hidden
    /// workspaces too).
    pub fn close(&mut self, con: ConId) {
        let parent = self.get(con).parent;
        if self.get(con).urgent {
            self.set_urgent(con, false);
        }

        let owners: Vec<Owner> = self
            .focused
            .iter()
            .filter(|&(_, &f)| self.exists(f) && (f == con || self.has_ancestor(f, con)))
            .map(|(o, _)| o.clone())
            .collect();
        let next_focus = if owners.is_empty() { None } else { self.next_focused(con) };
        let ws = self.workspace_of(con);

        if self.get(con).window.is_some() {
            self.push_event(Event::window("close", con));
        }
        let floating = self.get(con).kind == ConKind::FloatingCon;
        let in_dock = parent.is_some_and(|p| self.get(p).kind == ConKind::Dockarea);
        self.close_recursive(con);
        if let Some(p) = parent.filter(|_| !floating && !in_dock) {
            self.fix_percent(p);
        }
        // i3's tree_close_internal lays out the tree here (i3/src/tree.c:286-296), so that what a later command of the
        // same line computes from rectangles (`resize set` in pixels after `move`) starts from the new layout.
        self.relayout();

        for owner in owners {
            let target = next_focus
                .filter(|&n| self.exists(n))
                .or_else(|| ws.filter(|&w| self.exists(w)).map(|w| self.descend_focused(w)));
            if let Some(t) = target {
                self.activate(t, &owner);
            } else if let Some(o) = self.focused_output(&owner).or_else(|| self.outputs_of(&owner).first().copied()) {
                let w = self.visible_workspace(o).unwrap();
                let t = self.descend_focused(w);
                self.activate(t, &owner);
            }
        }

        if let Some(w) = ws.filter(|&w| self.exists(w)) {
            self.update_workspace_urgency(w);
        }
        if let Some(p) = parent {
            self.on_remove_child(p);
        }
    }

    /// i3's `con_on_remove_child`: split and floating containers left without children close, empty
    /// workspaces close once they are no longer visible.
    pub(crate) fn on_remove_child(&mut self, con: ConId) {
        if !self.exists(con) {
            return;
        }
        let c = self.get(con);
        let above_content = matches!(c.kind, ConKind::Output | ConKind::Root | ConKind::Dockarea)
            || c.parent.is_some_and(|p| self.get(p).kind == ConKind::Output);
        if above_content {
            return;
        }
        if c.kind == ConKind::Workspace {
            if c.focus.is_empty() && !self.is_visible_workspace(con) {
                self.close_workspace(con);
            }
            return;
        }
        let urgent = self.has_urgent_child(con);
        self.get_mut(con).urgent = urgent;
        self.update_parents_urgency(con);
        let c = self.get(con);
        if c.nodes.is_empty() && c.window.is_none() {
            self.close(con);
        }
    }

    /// Where focus goes when `con` disappears (i3's `con_next_focused`): the first other entry of its
    /// parent's focus stack (or the parent), descended along the focus stacks.
    pub fn next_focused(&self, con: ConId) -> Option<ConId> {
        let con = if self.get(con).floating.is_on() { self.get(con).parent? } else { con };
        let parent = self.get(con).parent?;
        let focus = &self.get(parent).focus;
        let mut next = match focus.first() {
            Some(&first) if first != con => first,
            _ => focus.iter().skip_while(|&&c| c != con).nth(1).copied().unwrap_or(parent),
        };
        while let Some(&first) = self.get(next).focus.first() {
            if first == con {
                break;
            }
            next = first;
        }
        if self.get(con).kind == ConKind::FloatingCon && next != parent {
            next = self.descend_focused(next);
        }
        Some(next)
    }

    /// Sets which IPC event types are serialized and queued (bitmask of [`ri3_ipc::EventType::bit`]).
    pub fn set_event_mask(&mut self, mask: u32) {
        self.event_mask = mask;
    }

    pub(crate) fn push_event(&mut self, event: Event) {
        if self.event_mask & event.event_type().bit() == 0 {
            return;
        }
        let event = self.serialize_event(event);
        self.events.push(event);
    }

    /// Whether `con` hangs in the tree, up to the root.
    fn is_attached(&self, con: ConId) -> bool {
        let mut current = con;
        while let Some(parent) = self.get(current).parent {
            if !self.get(parent).nodes.contains(&current) && !self.get(parent).floating_nodes.contains(&current) {
                return false;
            }
            current = parent;
        }
        current == self.root
    }

    /// Whether i3 would skip X11 focus because the workspace or window is hidden.
    fn is_hidden_for_focus(&self, con: ConId) -> bool {
        let Some(ws) = self.workspace_of(con) else { return false };
        if ws == self.scratch_workspace || !self.is_visible_workspace(ws) {
            // Global fullscreen is drawn even when its workspace is hidden.
            let Some(global) = self.fullscreen_con(self.root, FullscreenMode::Global) else { return true };
            return con != global && !self.has_ancestor(con, global);
        }
        let Some(fs) = self.fullscreen_covering(ws) else { return false };
        if con == fs || self.has_ancestor(con, fs) {
            return false;
        }
        if let Some(fc) = self.floating_con_of(con) {
            return self.fullscreen_blocks_floating(Some(fs), fc);
        }
        true
    }

    /// Sends a `window::focus` event when the user's focused window changed since the last one (i3 does this
    /// when it pushes focus to X11 after a change, skipping unmapped/fullscreen-covered containers).
    pub(crate) fn announce_focus(&mut self) {
        // Its outcome depends on the containers and the focus alone: unchanged, it would announce nothing.
        if self.focus_announced_at == self.generation {
            return;
        }
        self.focus_announced_at = self.generation;
        let focused = self.focused(&Owner::User);
        if focused.is_some_and(|f| self.is_hidden_for_focus(f)) {
            self.announced_focus = None;
            return;
        }
        // With its window: one may open in the focused empty container.
        let announced = focused.map(|f| (f, self.get(f).window.as_ref().and_then(|w| w.id)));
        if announced == self.announced_focus {
            return;
        }
        self.announced_focus = announced;
        // A container that is being moved (floating_enable lays out the tree while it is detached): if it was shown,
        // i3 gives it the X11 focus without an event (i3/src/x.c:1440, is_con_attached), and so none comes when it is
        // back; a new window that was not shown yet gets none, and its event later (x.c:1405-1408).
        if let Some(f) = focused.filter(|&f| !self.is_attached(f)) {
            if !self.get(f).shown_with_window {
                self.announced_focus = None;
            }
            return;
        }
        if let Some(f) = focused.filter(|&f| self.get(f).window.is_some()) {
            self.push_event(Event::window("focus", f));
        }
    }

    /// Events since the last call, for IPC subscribers.
    pub fn take_events(&mut self) -> Vec<IpcEvent> {
        self.announce_focus();
        std::mem::take(&mut self.events)
    }

    /// Effects produced outside of a command run, by `for_window` rules applied in [`Tree::manage`] or when a
    /// window's class or type changes. The compositor carries them out like a command's effects.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.pending_effects)
    }

    /// Records where `owner`'s pointer is, in absolute logical coordinates (for `move position mouse`).
    pub fn set_pointer_position(&mut self, owner: &Owner, x: i32, y: i32) {
        if matches!(owner, Owner::User) {
            self.user_pointer = Some((x, y));
        } else {
            self.pointers.insert(owner.clone(), (x, y));
        }
    }

    pub(crate) fn pointer_position(&self, owner: &Owner) -> Option<(i32, i32)> {
        if matches!(owner, Owner::User) { self.user_pointer } else { self.pointers.get(owner).copied() }
    }

    /// Containers with a window, in tree order.
    pub fn for_each_window(&self, f: impl FnMut(ConId)) {
        self.for_each_window_below(self.root, f);
    }

    pub fn all_windows(&self) -> Vec<ConId> {
        self.windows_below(self.root)
    }

    pub fn find_window(&self, id: WindowId) -> Option<ConId> {
        let found = self.window_index.get(&id).copied().filter(|&con| self.exists(con));
        debug_assert_eq!(
            found,
            self.cons.values().find(|c| c.window.as_ref().is_some_and(|w| w.id == Some(id))).map(|c| c.id),
            "window_index out of step for {id:?}"
        );
        found
    }
}
