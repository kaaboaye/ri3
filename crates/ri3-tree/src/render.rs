//! Layout: computes every container's rectangles from the output rectangles, following i3's `render.c`
//! (splits, stacked and tabbed decorations, borders, gaps, fullscreen, floating).

use crate::con::*;
use crate::rect::Rect;
use crate::settings::{HideEdgeBorders, SmartGaps};
use crate::tree::Tree;

/// Which edges of a container touch the workspace edge (i3's `adjacent_t`).
const ADJ_LEFT: u8 = 1;
const ADJ_RIGHT: u8 = 2;
const ADJ_UPPER: u8 = 4;
const ADJ_LOWER: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    /// Horizontal for left/right, vertical for up/down (i3's `orientation_from_direction`).
    pub fn orientation(self) -> Orientation {
        match self {
            Direction::Left | Direction::Right => Orientation::Horizontal,
            Direction::Up | Direction::Down => Orientation::Vertical,
        }
    }

    /// Left and up point towards the start of a container's child list (i3's `BEFORE` position).
    pub fn is_backwards(self) -> bool {
        matches!(self, Direction::Left | Direction::Up)
    }

    /// The direction towards the start (`backwards`) or end of a container with this orientation
    /// (i3's `direction_from_orientation_position`).
    pub fn along(orientation: Orientation, backwards: bool) -> Direction {
        match (orientation == Orientation::Vertical, backwards) {
            (false, true) => Direction::Left,
            (false, false) => Direction::Right,
            (true, true) => Direction::Up,
            (true, false) => Direction::Down,
        }
    }

    /// The reverse direction.
    pub fn opposite(self) -> Direction {
        match self {
            Direction::Left => Direction::Right,
            Direction::Right => Direction::Left,
            Direction::Up => Direction::Down,
            Direction::Down => Direction::Up,
        }
    }
}

impl From<ri3_config::command::Direction> for Direction {
    fn from(direction: ri3_config::command::Direction) -> Direction {
        match direction {
            ri3_config::command::Direction::Left => Direction::Left,
            ri3_config::command::Direction::Right => Direction::Right,
            ri3_config::command::Direction::Up => Direction::Up,
            ri3_config::command::Direction::Down => Direction::Down,
        }
    }
}

struct Sizes {
    inline: [i32; 16],
    overflow: Vec<i32>,
}

impl Sizes {
    fn empty() -> Sizes {
        Sizes { inline: [0; 16], overflow: Vec::new() }
    }

    fn get(&self, i: usize) -> i32 {
        if self.overflow.is_empty() { self.inline[i] } else { self.overflow[i] }
    }
}

struct Params {
    rect: Rect,
    x: i32,
    y: i32,
    children: usize,
    deco_height: i32,
    sizes: Sizes,
}

impl Tree {
    /// The fullscreen mode as i3 sees it: the visible workspace of an output counts as output-fullscreen.
    pub fn fullscreen_mode(&self, id: ConId) -> FullscreenMode {
        let con = self.get(id);
        if con.kind == ConKind::Workspace {
            if self.is_visible_workspace(id) { FullscreenMode::Output } else { FullscreenMode::None }
        } else {
            con.fullscreen
        }
    }

    /// Breadth-first search below `con` for a container in fullscreen `mode` (i3's `con_get_fullscreen_con`).
    pub fn fullscreen_con(&self, con: ConId, mode: FullscreenMode) -> Option<ConId> {
        debug_assert_eq!(
            (self.fullscreen_output, self.fullscreen_global),
            (
                self.cons.values().filter(|c| c.fullscreen == FullscreenMode::Output).count(),
                self.cons.values().filter(|c| c.fullscreen == FullscreenMode::Global).count()
            ),
            "fullscreen counts out of step"
        );
        // Nothing is fullscreen: only the visible workspaces, which count as output fullscreen, can be found.
        match mode {
            FullscreenMode::Global if self.fullscreen_global == 0 => return None,
            FullscreenMode::Output if self.fullscreen_output == 0 => {
                let c = self.get(con);
                let may_contain_ws = matches!(c.kind, ConKind::Root | ConKind::Output)
                    || c.parent.is_some_and(|p| self.get(p).kind == ConKind::Output);
                if !may_contain_ws {
                    return None;
                }
            }
            _ => {}
        }
        let root = self.get(con);
        if root.nodes.is_empty() && root.floating_nodes.is_empty() {
            return None;
        }
        struct Queue {
            buf: [ConId; 64],
            head: usize,
            tail: usize,
            overflow: Option<std::collections::VecDeque<ConId>>,
        }
        impl Queue {
            fn push(&mut self, id: ConId) {
                if let Some(q) = &mut self.overflow {
                    q.push_back(id);
                } else if self.tail - self.head < self.buf.len() {
                    self.buf[self.tail % self.buf.len()] = id;
                    self.tail += 1;
                } else {
                    let mut q = std::collections::VecDeque::with_capacity(128);
                    for i in self.head..self.tail {
                        q.push_back(self.buf[i % self.buf.len()]);
                    }
                    q.push_back(id);
                    self.overflow = Some(q);
                }
            }
            fn pop(&mut self) -> Option<ConId> {
                if let Some(q) = &mut self.overflow {
                    q.pop_front()
                } else if self.head < self.tail {
                    let id = self.buf[self.head % self.buf.len()];
                    self.head += 1;
                    Some(id)
                } else {
                    None
                }
            }
        }
        let mut queue = Queue { buf: [ConId(0); 64], head: 0, tail: 0, overflow: None };
        for &c in &root.nodes {
            queue.push(c);
        }
        for &c in &root.floating_nodes {
            queue.push(c);
        }
        while let Some(current) = queue.pop() {
            let c = self.get(current);
            // As `fullscreen_mode`, without looking for the output of every workspace a global search passes.
            let found = if c.kind == ConKind::Workspace {
                mode != FullscreenMode::Global && self.fullscreen_mode(current) == mode
            } else {
                c.fullscreen == mode
            };
            if found {
                return Some(current);
            }
            for &child in c.nodes.iter().chain(&c.floating_nodes) {
                queue.push(child);
            }
        }
        None
    }

    /// The fullscreen container covering a workspace: output fullscreen inside it, or global fullscreen
    /// anywhere.
    pub fn fullscreen_covering(&self, ws: ConId) -> Option<ConId> {
        self.fullscreen_con(ws, FullscreenMode::Output).or_else(|| self.fullscreen_con(self.root, FullscreenMode::Global))
    }

    /// The border style actually drawn (i3's `con_border_style`).
    pub fn effective_border_style(&self, id: ConId) -> BorderStyle {
        let con = self.get(id);
        if self.fullscreen_mode(id) != FullscreenMode::None {
            return BorderStyle::None;
        }
        if let Some(p) = con.parent {
            let parent = self.get(p);
            if parent.layout == Layout::Stacked {
                return if parent.nodes.len() == 1 { con.border_style } else { BorderStyle::Normal };
            }
            if parent.layout == Layout::Tabbed && con.border_style != BorderStyle::Normal {
                return if parent.nodes.len() == 1 { con.border_style } else { BorderStyle::Normal };
            }
            if parent.kind == ConKind::Dockarea {
                return BorderStyle::None;
            }
        }
        con.border_style
    }

    pub fn effective_border_width(&self, id: ConId) -> i32 {
        let con = self.get(id);
        if con.border_width >= 0 {
            con.border_width
        } else if self.is_floating(id) {
            self.settings.default_floating_border_width
        } else {
            self.settings.default_border_width
        }
    }

    fn adjacent_borders(&self, id: ConId) -> u8 {
        if self.is_floating(id) {
            return 0;
        }
        let Some(ws) = self.workspace_of(id) else { return 0 };
        let r = self.get(id).rect;
        let w = self.get(ws).rect;
        let mut result = 0;
        if r.x == w.x {
            result |= ADJ_LEFT;
        }
        if r.x + r.width == w.x + w.width {
            result |= ADJ_RIGHT;
        }
        if r.y == w.y {
            result |= ADJ_UPPER;
        }
        if r.y + r.height == w.y + w.height {
            result |= ADJ_LOWER;
        }
        result
    }

    /// Inset of the window inside its container for borders, without the titlebar
    /// (i3's `con_border_style_rect_without_title`).
    fn border_rect_without_title(&self, id: ConId) -> Rect {
        let hide = self.settings.hide_edge_borders;
        let single = || self.workspace_of(id).is_some_and(|ws| self.num_visible_children(ws) <= 1);
        let smart = (hide == HideEdgeBorders::Smart && single())
            || (hide == HideEdgeBorders::SmartNoGaps && single() && !self.has_outer_gaps(self.effective_gaps(id)));
        if smart && !self.is_floating(id) {
            return Rect::default();
        }
        let style = self.effective_border_style(id);
        if style == BorderStyle::None {
            return Rect::default();
        }
        let bw = self.effective_border_width(id);
        let mut result = if style == BorderStyle::Normal {
            Rect::new(bw, 0, -(2 * bw), -bw)
        } else {
            Rect::new(bw, bw, -(2 * bw), -(2 * bw))
        };
        let mask = match hide {
            HideEdgeBorders::Vertical => ADJ_LEFT | ADJ_RIGHT,
            HideEdgeBorders::Horizontal => ADJ_UPPER | ADJ_LOWER,
            HideEdgeBorders::Both => ADJ_LEFT | ADJ_RIGHT | ADJ_UPPER | ADJ_LOWER,
            _ => 0,
        };
        let hidden = self.adjacent_borders(id) & mask;
        if hidden & ADJ_LEFT != 0 {
            result.x -= bw;
            result.width += bw;
        }
        if hidden & ADJ_RIGHT != 0 {
            result.width += bw;
        }
        if hidden & ADJ_UPPER != 0 && style != BorderStyle::Normal {
            result.y -= bw;
            result.height += bw;
        }
        if hidden & ADJ_LOWER != 0 {
            result.height += bw;
        }
        result
    }

    /// Inset of the window inside its container including the titlebar (i3's `con_border_style_rect`).
    pub fn border_rect(&self, id: ConId) -> Rect {
        let mut result = self.border_rect_without_title(id);
        if self.effective_border_style(id) == BorderStyle::Normal && self.draws_deco_into_frame(id) {
            result.y += self.settings.deco_height;
            result.height -= self.settings.deco_height;
        }
        result
    }

    // ----- gaps -----

    pub fn effective_gaps(&self, id: ConId) -> Gaps {
        let Some(ws) = self.workspace_of(id) else { return Gaps::default() };
        let w = self.get(ws);
        let one_child = self.num_visible_children(ws) <= 1
            || (w.nodes.len() == 1 && matches!(self.get(w.nodes[0]).layout, Layout::Tabbed | Layout::Stacked));
        let s = &self.settings;
        if s.smart_gaps == SmartGaps::On && one_child {
            return Gaps::default();
        }
        let mut gaps = Gaps { inner: w.gaps.inner + s.gaps.inner, ..Gaps::default() };
        if s.smart_gaps != SmartGaps::InverseOuter || one_child {
            gaps.top = w.gaps.top + s.gaps.top;
            gaps.right = w.gaps.right + s.gaps.right;
            gaps.bottom = w.gaps.bottom + s.gaps.bottom;
            gaps.left = w.gaps.left + s.gaps.left;
        }
        gaps
    }

    fn has_outer_gaps(&self, g: Gaps) -> bool {
        g.top > 0 || g.right > 0 || g.bottom > 0 || g.left > 0
    }

    fn inside_stacked_or_tabbed(&self, id: ConId) -> bool {
        self.ancestors(id).skip(1).any(|c| matches!(self.get(c).layout, Layout::Tabbed | Layout::Stacked))
    }

    fn gaps_should_inset(&self, id: ConId) -> bool {
        let con = self.get(id);
        let Some(p) = con.parent else { return false };
        if con.kind == ConKind::Workspace || self.is_floating(id) {
            return false;
        }
        let parent = self.get(p);
        let leaf_or_stacked_tabbed = con.is_leaf() || matches!(con.layout, Layout::Stacked | Layout::Tabbed);
        if leaf_or_stacked_tabbed && parent.kind == ConKind::Workspace {
            return true;
        }
        leaf_or_stacked_tabbed
            && !self.inside_stacked_or_tabbed(id)
            && parent.kind == ConKind::Con
            && parent.layout.is_split()
    }

    /// Whether there is a tiling neighbour in `direction` (i3's `resize_find_tiling_participants` as used by
    /// `gaps_has_adjacent_container`).
    pub fn has_tiling_neighbour(&self, id: ConId, direction: Direction) -> bool {
        // Like i3, only what is fullscreen within the workspace counts, also globally: a window fullscreen elsewhere
        // does not change the gaps of the workspaces it hides (which are laid out meanwhile).
        let ws = self.workspace_of(id);
        let fullscreen = ws.and_then(|w| {
            self.fullscreen_con(w, FullscreenMode::Global).or_else(|| self.fullscreen_con(w, FullscreenMode::Output))
        });
        if fullscreen == Some(id) {
            return false;
        }
        let Some((_, second)) = self.tiling_participants(id, direction) else { return false };
        match fullscreen {
            None => true,
            Some(f) => self.has_ancestor(id, f) && self.has_ancestor(second, f),
        }
    }

    /// Finds the container next to `id` in `direction` and the ancestor of `id` that borders it.
    pub fn tiling_participants(&self, id: ConId, direction: Direction) -> Option<(ConId, ConId)> {
        let (first, second) = self.resize_participants(id, direction, false);
        Some((first, second?))
    }

    /// i3's `resize_find_tiling_participants`: walks up from `id` to the first ancestor (or `id` itself) whose
    /// parent splits in `direction`'s orientation and that has a sibling in `direction` (or, with `both_sides`,
    /// in the opposite direction). Stacked and tabbed parents are skipped. Returns the last container looked at
    /// and the sibling, if one was found.
    pub fn resize_participants(&self, id: ConId, direction: Direction, both_sides: bool) -> (ConId, Option<ConId>) {
        let wanted = direction.orientation();
        let mut first = id;
        loop {
            let con = self.get(first);
            let Some(parent) = con.parent.filter(|_| !matches!(con.kind, ConKind::Workspace | ConKind::FloatingCon))
            else {
                return (first, None);
            };
            let p = self.get(parent);
            if p.layout.navigation_orientation() != wanted || matches!(p.layout, Layout::Stacked | Layout::Tabbed) {
                first = parent;
                continue;
            }
            let i = p.nodes.iter().position(|&c| c == first).expect("child not in its parent");
            let before = i.checked_sub(1).map(|j| p.nodes[j]);
            let after = p.nodes.get(i + 1).copied();
            let second = match (direction.is_backwards(), both_sides) {
                (true, true) => before.or(after),
                (true, false) => before,
                (false, true) => after.or(before),
                (false, false) => after,
            };
            if second.is_some() {
                return (first, second);
            }
            first = parent;
        }
    }

    // ----- layout -----

    /// Whether a change of focus alone needs [`Tree::render`] before the next [`Tree::snapshot`]: anything was changed
    /// since the last one, another workspace is shown, or something is fullscreen (where the focus decides what is
    /// shown above it). Otherwise [`Tree::snapshot_focus_only`] has the layout.
    pub fn focus_change_needs_layout(&self) -> bool {
        self.layout_dirty || self.mapped_dirty || self.fullscreen_global > 0 || self.fullscreen_output > 0
    }

    /// Recomputes all rectangles. `usable` gives each output's area minus panels (layer-shell exclusive
    /// zones), by output id; outputs not listed use their full rectangle.
    ///
    /// Workspaces that are not visible are laid out as if they were shown on their output, but stay unmapped:
    /// their windows get their real sizes, and a hidden container can be screen cast as it would look.
    ///
    /// Where nothing it reads changed since the last time (`layout_dirty`, the usable areas, the settings), it only
    /// maps the workspaces shown now: a change of focus or workspace lays out nothing. Not while anything is
    /// fullscreen, where the focus decides what is shown above what.
    pub fn render(&mut self, usable: &[(ConId, Rect)]) {
        let usable_changed = self.last_usable != usable;
        let settings_key = self.settings.layout_key();
        let settings_changed = self.last_layout_settings != Some(settings_key);
        if !self.layout_dirty
            && !usable_changed
            && !settings_changed
            && self.fullscreen_global == 0
            && self.fullscreen_output == 0
        {
            if self.mapped_dirty {
                self.update_workspace_visibility();
                self.mapped_dirty = false;
            }
            #[cfg(debug_assertions)]
            self.check_skipped_render(usable);
            return;
        }
        if usable_changed {
            self.last_usable = usable.to_vec();
        }
        self.render_full(usable);
        self.last_layout_settings = Some(settings_key);
        self.layout_dirty = false;
        self.mapped_dirty = false;
    }

    /// Lays the tree out in full after [`Tree::render`] skipped it and panics if anything came out differently.
    #[cfg(debug_assertions)]
    fn check_skipped_render(&mut self, usable: &[(ConId, Rect)]) {
        let state = |tree: &Tree| {
            let mut rows: Vec<_> = tree
                .cons
                .values()
                .map(|c| (c.id, c.rect, c.window_rect, c.deco_rect, c.mapped, c.shown_with_window))
                .collect();
            rows.sort_by_key(|row| row.0);
            rows
        };
        let skipped = state(self);
        let generation = self.generation;
        self.render_full(usable);
        self.generation = generation;
        self.layout_dirty = false;
        let full = state(self);
        if skipped != full {
            let differ: Vec<_> = skipped.iter().zip(&full).filter(|(a, b)| a != b).collect();
            panic!("a skipped layout differs from a full one (skipped, full): {differ:?}");
        }
    }

    /// Maps the workspaces that are shown now and unmaps the others, where the rest of the layout stays as it is.
    fn update_workspace_visibility(&mut self) {
        let outputs = self.outputs();
        for &o in &outputs {
            let visible = self.visible_workspace(o);
            let content = self.output_content(o);
            let ws_count = self.get(content).nodes.len();
            for i in 0..ws_count {
                let ws = self.get(content).nodes[i];
                let want = Some(ws) == visible;
                if self.get(ws).mapped != want {
                    self.set_subtree_mapped(ws, want);
                }
            }
        }
    }

    /// What a full layout gives a workspace and everything in it when it is shown or hidden, nothing being fullscreen.
    fn set_subtree_mapped(&mut self, ws: ConId, mapped: bool) {
        let mut stack = vec![ws];
        while let Some(id) = stack.pop() {
            let c = self.get_mut_focus_only(id);
            c.mapped = mapped;
            c.shown_with_window = mapped && c.window.is_some();
            stack.extend(c.nodes.iter().chain(&c.floating_nodes));
        }
    }

    fn render_full(&mut self, usable: &[(ConId, Rect)]) {
        // Like i3's mark_unmapped(croot): a container being moved (not in the tree in the middle of a command) keeps
        // what it had, see `announce_focus`.
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let c = self.get_mut(id);
            c.mapped = false;
            stack.extend(c.nodes.iter().chain(&c.floating_nodes));
        }
        let outputs = self.outputs();
        let mut root_rect = Rect::default();
        for &o in &outputs {
            let r = self.get(o).rect;
            let right = (root_rect.x + root_rect.width).max(r.x + r.width);
            let bottom = (root_rect.y + root_rect.height).max(r.y + r.height);
            root_rect = Rect::new(0, 0, right, bottom);
        }
        let root = self.root;
        self.get_mut(root).rect = root_rect;

        let global = self.fullscreen_con(root, FullscreenMode::Global);
        if global.is_none() {
            for &o in &outputs {
                let area = usable.iter().find(|(id, _)| *id == o).map(|(_, r)| *r);
                self.render_output(o, area);
            }
        }

        // Floating windows go on top of every output's tiling windows.
        for &o in &outputs {
            let Some(ws) = self.visible_workspace(o) else { continue };
            let fullscreen = self.fullscreen_covering(ws);
            let count = self.get(ws).floating_nodes.len();
            for i in 0..count {
                let f = self.get(ws).floating_nodes[i];
                if self.fullscreen_blocks_floating(fullscreen, f) {
                    continue;
                }
                self.render_con(f);
            }
        }

        for &o in &outputs {
            let area = usable.iter().find(|(id, _)| *id == o).map(|(_, r)| *r);
            self.render_hidden_workspaces(o, area);
        }

        // Last, as it may be on a workspace that is not shown.
        if let Some(f) = global {
            self.get_mut(f).rect = root_rect;
            self.render_con(f);
        }

        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let c = self.get_mut(id);
            c.shown_with_window = c.mapped && c.window.is_some();
            stack.extend(c.nodes.iter().chain(&c.floating_nodes));
        }
    }

    /// Lays out the workspaces of `output` that are not shown, then marks them unmapped again.
    fn render_hidden_workspaces(&mut self, output: ConId, usable: Option<Rect>) {
        if self.is_internal_output(output) {
            return;
        }
        let output_rect = self.get(output).rect;
        let area = self.output_content_area(output, usable);
        let visible = self.visible_workspace(output);
        let content = self.output_content(output);
        let ws_count = self.get(content).nodes.len();
        for i in 0..ws_count {
            let ws = self.get(content).nodes[i];
            if Some(ws) == visible {
                continue;
            }
            self.render_workspace(ws, area, output_rect);
            let f_count = self.get(ws).floating_nodes.len();
            for j in 0..f_count {
                let f = self.get(ws).floating_nodes[j];
                self.render_con(f);
            }
            self.mark_unmapped(ws);
        }
    }

    fn dockarea_height(&self, dockarea: ConId) -> i32 {
        self.get(dockarea).nodes.iter().map(|&c| self.get(c).geometry.height.max(0)).sum()
    }

    /// Usable area of `output` minus its top and bottom X11 dock areas.
    fn output_content_area(&self, output: ConId, usable: Option<Rect>) -> Rect {
        let area = usable.unwrap_or(self.get(output).rect);
        let top = self.output_dockarea(output, Dock::Top).map_or(0, |d| self.dockarea_height(d));
        let bottom = self.output_dockarea(output, Dock::Bottom).map_or(0, |d| self.dockarea_height(d));
        Rect::new(area.x, area.y + top, area.width, (area.height - top - bottom).max(0))
    }

    fn mark_unmapped(&mut self, id: ConId) {
        let mut stack = [ConId(0); 64];
        let mut len = 1usize;
        stack[0] = id;
        let mut overflow: Vec<ConId> = Vec::new();
        while let Some(current) = overflow.pop().or_else(|| {
            if len > 0 {
                len -= 1;
                Some(stack[len])
            } else {
                None
            }
        }) {
            let c = self.get_mut(current);
            c.mapped = false;
            for &child in c.nodes.iter().chain(c.floating_nodes.iter()) {
                if len < stack.len() {
                    stack[len] = child;
                    len += 1;
                } else {
                    overflow.push(child);
                }
            }
        }
    }

    pub(crate) fn fullscreen_blocks_floating(&self, fullscreen: Option<ConId>, floating: ConId) -> bool {
        use crate::settings::PopupDuringFullscreen::*;
        let Some(fs) = fullscreen else { return false };
        match self.settings.popup_during_fullscreen {
            LeaveFullscreen | Ignore => true,
            Smart => {
                let Some(fs_window) = self.get(fs).window.as_ref().and_then(|w| w.id) else { return true };
                let leaf = self.descend_focused(floating);
                !self.is_transient_for(leaf, fs_window)
            }
            All => self.has_ancestor(fs, floating),
        }
    }

    /// Whether the window in `con` is (transitively) transient for `window`.
    pub fn is_transient_for(&self, con: ConId, window: crate::con::WindowId) -> bool {
        let mut current = self.get(con).window.as_ref().and_then(|w| w.transient_for);
        let mut hops = 0;
        while let Some(t) = current {
            if t == window {
                return true;
            }
            hops += 1;
            if hops > 32 {
                return false;
            }
            current = self.find_window(t).and_then(|c| self.get(c).window.as_ref().and_then(|w| w.transient_for));
        }
        false
    }

    fn render_output(&mut self, output: ConId, usable: Option<Rect>) {
        if self.is_internal_output(output) {
            return;
        }
        let output_rect = self.get(output).rect;
        self.get_mut(output).mapped = true;
        let ws = self.visible_workspace(output);
        let content_area = self.output_content_area(output, usable);
        if let Some(ws) = ws
            && let Some(fs) = self.fullscreen_con(ws, FullscreenMode::Output)
        {
            // Like i3: a fullscreen window covers the entire output and hides its dockareas.
            let content = self.output_content(output);
            self.get_mut(content).rect = content_area;
            self.get_mut(content).mapped = true;
            // Like i3's `render_output`, leave `ws.rect` alone while fullscreen: it is what it was when the workspace was
            // last laid out (or created, see `create_workspace`).
            self.get_mut(ws).mapped = true;
            self.get_mut(fs).rect = output_rect;
            self.render_con(fs);
            return;
        }
        let area = usable.unwrap_or(output_rect);
        let child_count = self.get(output).nodes.len();
        let total_dock: i32 = self
            .get(output)
            .nodes
            .iter()
            .filter(|&&c| self.get(c).kind == ConKind::Dockarea)
            .map(|&c| self.dockarea_height(c))
            .sum();
        let content_height = (area.height - total_dock).max(0);
        let mut y = area.y;
        for i in 0..child_count {
            let child = self.get(output).nodes[i];
            let kind = self.get(child).kind;
            let height = if kind == ConKind::Dockarea { self.dockarea_height(child) } else { content_height };
            let rect = Rect::new(area.x, y, area.width, height);
            {
                let c = self.get_mut(child);
                c.rect = rect;
                c.deco_rect = Rect::default();
                c.mapped = true;
            }
            y += height;
            if kind == ConKind::Dockarea {
                self.render_con(child);
            } else if let Some(ws) = ws {
                self.render_workspace(ws, rect, output_rect);
            }
        }
    }

    /// Lays out the tree again with the usable areas of the last [`Tree::render`], in the middle of a change where i3
    /// does (`tree_render` in `tree_close_internal`), and announces the focus as i3 pushes it to X11 then: a window
    /// that keeps the focus after it went elsewhere for a moment (an empty workspace) is announced again.
    pub(crate) fn relayout(&mut self) {
        let usable = std::mem::take(&mut self.last_usable);
        self.render(&usable);
        self.announce_focus();
    }

    /// Lays out a workspace in `area` (its output's usable area); a fullscreen container in it covers the whole
    /// `output_rect`.
    fn render_workspace(&mut self, ws: ConId, area: Rect, output_rect: Rect) {
        if let Some(fs) = self.fullscreen_con(ws, FullscreenMode::Output) {
            self.get_mut(ws).mapped = true;
            self.get_mut(fs).rect = output_rect;
            self.render_con(fs);
            return;
        }
        self.get_mut(ws).rect = area;
        self.render_con(ws);
    }

    pub(crate) fn render_con(&mut self, id: ConId) {
        let children = self.get(id).nodes.len();
        let mut p = Params {
            rect: self.get(id).rect,
            x: self.get(id).rect.x,
            y: self.get(id).rect.y,
            children,
            deco_height: self.settings.deco_height,
            sizes: Sizes::empty(),
        };

        if self.get(id).kind == ConKind::Workspace {
            let g = self.effective_gaps(id);
            let inset = Rect::new(g.left, g.top, -(g.left + g.right), -(g.top + g.bottom));
            let con = self.get_mut(id);
            con.rect = con.rect + inset;
            p.rect = p.rect + inset;
            p.x += g.left;
            p.y += g.top;
        }

        if self.gaps_should_inset(id) {
            let g = self.effective_gaps(id);
            // Without inner gaps a neighbour changes nothing, and looking for one costs four searches per window.
            let half = |d| if g.inner != 0 && self.has_tiling_neighbour(id, d) { g.inner / 2 } else { g.inner };
            let mut inset = Rect::new(
                half(Direction::Left),
                half(Direction::Up),
                -half(Direction::Right),
                -half(Direction::Down),
            );
            inset.width -= inset.x;
            inset.height -= inset.y;
            if self.get(id).fullscreen == FullscreenMode::None {
                p.rect = p.rect + inset;
                let con = self.get_mut(id);
                con.rect = con.rect + inset;
            }
            p.x = self.get(id).rect.x;
            p.y = self.get(id).rect.y;
        }

        self.get_mut(id).mapped = true;

        if self.get(id).window.is_some() {
            let r = self.get(id).rect;
            let mut inset = Rect::new(0, 0, r.width, r.height);
            if self.get(id).fullscreen == FullscreenMode::None {
                inset = inset + self.border_rect(id);
            }
            self.get_mut(id).window_rect = inset.sanitize();
        }

        let kind = self.get(id).kind;
        if kind != ConKind::Output {
            let mode = if kind == ConKind::Root { FullscreenMode::Global } else { FullscreenMode::Output };
            if let Some(fs) = self.fullscreen_con(id, mode)
                && (kind != ConKind::Workspace || self.get(fs).kind != ConKind::Workspace)
            {
                self.get_mut(fs).rect = p.rect;
                self.render_con(fs);
                if kind != ConKind::Root {
                    return;
                }
            }
        }

        let layout = self.get(id).layout;
        if layout.is_split() && children > 0 {
            p.sizes = self.precalculate_sizes(id, &p);
        }

        for i in 0..children {
            let child = self.get(id).nodes[i];
            match layout {
                Layout::SplitH | Layout::SplitV => self.render_split(id, child, &mut p, i),
                Layout::Stacked => self.render_stacked(id, child, &p, i),
                Layout::Tabbed => self.render_tabbed(id, child, &p, i),
                Layout::Dockarea => self.render_dockarea(child, &mut p),
                _ => {}
            }
            let r = self.get(child).rect.sanitize();
            self.get_mut(child).rect = r;
            self.render_con(child);
            if layout.is_split() && self.get(child).is_leaf() && self.get(child).border_style == BorderStyle::Normal {
                let w = self.get(child).rect.width;
                self.get_mut(child).deco_rect.width = w;
            }
        }
    }

    fn precalculate_sizes(&self, id: ConId, p: &Params) -> Sizes {
        let con = self.get(id);
        let total = if con.layout == Layout::SplitH { p.rect.width } else { p.rect.height };
        let n = p.children;
        let mut sizes = Sizes::empty();
        let slice: &mut [i32] = if n <= sizes.inline.len() {
            &mut sizes.inline[..n]
        } else {
            sizes.overflow.resize(n, 0);
            &mut sizes.overflow
        };
        let mut assigned: i32 = 0;
        for (slot, &c) in slice.iter_mut().zip(&con.nodes) {
            let pct = self.get(c).percent;
            let pct = if pct > 0.0 { pct } else { 1.0 / n as f64 };
            *slot = (pct * total as f64).round() as i32;
            assigned += *slot;
        }
        let signal = if assigned < total { 1 } else { -1 };
        while assigned != total {
            for s in slice.iter_mut() {
                if assigned == total {
                    break;
                }
                *s += signal;
                assigned += signal;
            }
        }
        sizes
    }

    fn render_split(&mut self, _parent: ConId, child: ConId, p: &mut Params, i: usize) {
        let layout = self.get(_parent).layout;
        let rect = if layout == Layout::SplitH {
            let r = Rect::new(p.x, p.y, p.sizes.get(i), p.rect.height);
            p.x += r.width;
            r
        } else {
            let r = Rect::new(p.x, p.y, p.rect.width, p.sizes.get(i));
            p.y += r.height;
            r
        };
        let c = self.get_mut(child);
        c.rect = rect;
        if c.is_leaf() {
            c.deco_rect = if c.border_style == BorderStyle::Normal {
                Rect::new(0, 0, rect.width, p.deco_height)
            } else {
                Rect::default()
            };
        }
    }

    fn render_stacked(&mut self, parent: ConId, child: ConId, p: &Params, i: usize) {
        let parent_rect = self.get(parent).rect;
        let style = self.get(child).border_style;
        let c = self.get_mut(child);
        c.rect = Rect::new(p.x, p.y, p.rect.width, p.rect.height);
        c.deco_rect = Rect::new(
            p.x - parent_rect.x,
            p.y - parent_rect.y + i as i32 * p.deco_height,
            c.rect.width,
            p.deco_height,
        );
        if p.children > 1 || (style != BorderStyle::Pixel && style != BorderStyle::None) {
            c.rect.y += p.deco_height * p.children as i32;
            c.rect.height -= p.deco_height * p.children as i32;
        }
    }

    fn render_tabbed(&mut self, parent: ConId, child: ConId, p: &Params, i: usize) {
        let parent_rect = self.get(parent).rect;
        let style = self.get(child).border_style;
        let c = self.get_mut(child);
        c.rect = Rect::new(p.x, p.y, p.rect.width, p.rect.height);
        let tab_width = (c.rect.width as f32 / p.children as f32).floor() as i32;
        c.deco_rect.width = tab_width;
        c.deco_rect.x = p.x - parent_rect.x + i as i32 * tab_width;
        c.deco_rect.y = p.y - parent_rect.y;
        if i == p.children - 1 {
            c.deco_rect.width = c.rect.width - c.deco_rect.x;
        }
        if p.children > 1 || (style != BorderStyle::Pixel && style != BorderStyle::None) {
            c.rect.y += p.deco_height;
            c.rect.height -= p.deco_height;
            c.deco_rect.height = p.deco_height;
        } else {
            c.deco_rect.height = if style == BorderStyle::Pixel { 1 } else { 0 };
        }
    }

    fn render_dockarea(&mut self, child: ConId, p: &mut Params) {
        let c = self.get_mut(child);
        c.rect = Rect::new(p.x, p.y, p.rect.width, c.geometry.height.max(0));
        c.deco_rect = Rect::default();
        p.y += c.rect.height;
    }

    /// Whether a window is actually visible: mapped, and the selected child of every tabbed/stacked
    /// ancestor, up to a fullscreen one: that covers everything, also the selected tab next to it.
    pub fn is_window_visible(&self, id: ConId) -> bool {
        if !self.get(id).mapped {
            return false;
        }
        let mut child = id;
        while let Some(parent) = self.get(child).parent.filter(|_| self.get(child).fullscreen == FullscreenMode::None) {
            let p = self.get(parent);
            if matches!(p.layout, Layout::Tabbed | Layout::Stacked) {
                let selected = p.focus.iter().copied().find(|&c| self.get(c).kind != ConKind::FloatingCon);
                if selected != Some(child) {
                    return false;
                }
            }
            child = parent;
        }
        true
    }
}
