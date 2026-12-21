//! What is on screen, as plain data: every output's windows, borders and titlebars in stacking order, and the
//! size and state of every window. The compositor renders from a snapshot and finds what is under the pointer in
//! it, so the tree can already hold the next layout while the previous one is still shown (see
//! [`crate::transaction`]), and two equal snapshots mean there is nothing to repaint.

use crate::con::{BorderStyle, ConId, ConKind, FullscreenMode, Layout, Owner, WindowId};
use crate::groups::Group;
use crate::rect::Rect;
use crate::tree::Tree;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Every window, on screen or not.
    pub windows: Vec<Placement>,
    pub outputs: Vec<OutputLayout>,
    /// Containers shown elsewhere too (in screen casts), whether or not they are on an output.
    pub groups: Vec<Group>,
}

/// Size and state of one window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub con: ConId,
    pub window: WindowId,
    /// The window's content area, without border and titlebar, in absolute coordinates.
    pub rect: Rect,
    /// The window chooses its own size; `rect` is only a guess until it has drawn something.
    pub natural_size: bool,
    pub visible: bool,
    pub dock: bool,
    pub floating: bool,
    /// Its container is fullscreen.
    pub fullscreen: bool,
    /// It is told that it is fullscreen: it asked for it (see [`AppFullscreen`]).
    ///
    /// [`AppFullscreen`]: crate::con::AppFullscreen
    pub app_fullscreen: bool,
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputLayout {
    pub output: ConId,
    pub name: String,
    pub rect: Rect,
    /// A fullscreen container covers the output (panels go below it).
    pub fullscreen: bool,
    /// What the output shows, front to back, in absolute coordinates.
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Window { con: ConId, window: WindowId, rect: Rect },
    /// One side of a window's border.
    Border { con: ConId, side: Side, rect: Rect, role: Role },
    /// A titlebar, tab or stack line.
    Title(Title),
}

impl Item {
    /// The container it belongs to.
    pub fn con(&self) -> ConId {
        match self {
            Item::Window { con, .. } | Item::Border { con, .. } | Item::Title(Title { con, .. }) => *con,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
    Bottom,
    Top,
    /// The side where the next window opens, in the indicator color: only for the single child of a split.
    IndicatorRight,
    IndicatorBottom,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleIcon {
    /// The window itself, for per-window icons such as X11's `_NET_WM_ICON`.
    pub window: Option<WindowId>,
    /// The X11 window ID when the window is an X11 client.
    pub x11_id: Option<u32>,
    /// The application's class or Wayland app id, for `.desktop` / icon theme lookup.
    pub app: Option<String>,
    /// Horizontal padding around the icon in pixels.
    pub padding: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Title {
    pub con: ConId,
    pub rect: Rect,
    pub role: Role,
    pub text: String,
    /// The container's marks as i3 shows them, `[a][b]`, without those starting with `_`.
    pub marks: String,
    /// When `title_window_icon` is on, which icon to draw and its padding.
    pub icon: Option<TitleIcon>,
}

/// Which `client.*` color class a container is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Focused,
    /// The tab of a split container with the focused window; falls back to `FocusedInactive` when
    /// `client.focused_tab_title` is not configured.
    FocusedTabTitle,
    FocusedInactive,
    Unfocused,
    Urgent,
}

impl Snapshot {
    pub fn output(&self, name: &str) -> Option<&OutputLayout> {
        self.outputs.iter().find(|o| o.name == name)
    }

    pub fn placement(&self, window: WindowId) -> Option<&Placement> {
        self.windows.iter().find(|w| w.window == window)
    }

    pub fn group(&self, con: ConId) -> Option<&Group> {
        self.groups.iter().find(|g| g.con == con)
    }

    /// Whether somebody sees the window: on an output or in a group.
    pub fn is_seen(&self, placement: &Placement) -> bool {
        placement.visible || self.groups.iter().flat_map(|g| &g.windows).any(|(w, _)| *w == placement.window)
    }
}

impl Tree {
    /// The current layout as computed by the last [`Tree::render`], with what the containers `groups` show.
    pub fn snapshot(&self, groups: &[ConId]) -> Snapshot {
        let outputs = self.outputs();
        let global = self.fullscreen_con(self.root, FullscreenMode::Global);
        let focused = self.focused(&Owner::User);
        let mut windows = Vec::with_capacity(self.window_index.len().max(8));
        self.for_each_window(|con| {
            if let Some(p) = self.placement_of(con, focused) {
                windows.push(p);
            }
        });
        Snapshot {
            windows,
            outputs: outputs.iter().map(|&o| self.output_layout(o, &outputs, global, focused)).collect(),
            groups: groups.iter().filter(|&&con| self.exists(con)).filter_map(|&con| self.group(con)).collect(),
        }
    }

    /// [`Tree::snapshot`] where only the focus changed since `prev`, the newest snapshot, was taken: `prev` with the new
    /// focus and the colors that follow from it, without going through the whole tree again. The full one where
    /// [`Tree::focus_change_needs_layout`] or anything is screen cast (groups show their containers' focus too). Debug
    /// builds check it against the full one.
    pub fn snapshot_focus_only(&self, prev: &Snapshot, groups: &[ConId]) -> Snapshot {
        if self.focus_change_needs_layout() || !groups.is_empty() || !prev.groups.is_empty() || prev.outputs.is_empty() {
            return self.snapshot(groups);
        }
        let focused = self.focused(&Owner::User);
        let mut snap = prev.clone();
        for p in &mut snap.windows {
            p.focused = focused == Some(p.con);
        }
        for item in snap.outputs.iter_mut().flat_map(|o| &mut o.items) {
            match item {
                Item::Border { con, role, .. } => *role = self.role(*con, focused),
                Item::Title(title) => title.role = self.role(title.con, focused),
                Item::Window { .. } => {}
            }
        }
        debug_assert_eq!(snap, self.snapshot(groups), "a snapshot for a change of focus differs from a full one");
        snap
    }

    fn placement_of(&self, con: ConId, focused: Option<ConId>) -> Option<Placement> {
        let c = self.get(con);
        Some(Placement {
            con,
            window: c.window.as_ref()?.id?,
            rect: self.content_rect(con),
            natural_size: c.natural_size,
            visible: self.is_window_visible(con),
            dock: self.is_dock(con),
            floating: self.is_floating(con),
            fullscreen: c.fullscreen != FullscreenMode::None,
            app_fullscreen: c.tells_fullscreen(),
            focused: focused == Some(con),
        })
    }

    pub(crate) fn content_rect(&self, con: ConId) -> Rect {
        let c = self.get(con);
        Rect::new(c.rect.x + c.window_rect.x, c.rect.y + c.window_rect.y, c.window_rect.width, c.window_rect.height)
    }

    fn output_layout(
        &self,
        output: ConId,
        outputs: &[ConId],
        global: Option<ConId>,
        focused: Option<ConId>,
    ) -> OutputLayout {
        let rect = self.get(output).rect;
        let ws = self.visible_workspace(output);
        let fullscreen = global.or_else(|| ws.and_then(|ws| self.fullscreen_con(ws, FullscreenMode::Output)));

        let cap = ws.map_or(8, |ws| self.get(ws).nodes.len().saturating_mul(6) + 8);
        let mut items = Vec::with_capacity(cap);
        // Floating windows first (they are on top), including those reaching over from other outputs.
        let others = outputs.iter().copied().filter(|&o| o != output).filter_map(|o| self.visible_workspace(o));
        for (own, ws) in ws.into_iter().map(|ws| (true, ws)).chain(others.map(|ws| (false, ws))) {
            for &floating in self.get(ws).floating_nodes.iter().rev() {
                let c = self.get(floating);
                if c.mapped && (own || c.rect.intersects(&rect)) {
                    self.push_items(floating, focused, &mut items);
                }
            }
        }
        // Like i3, which raises it above everything: a fullscreen container shows wherever it is in the tree, also
        // when it is floating. Across all outputs, each one shows its part of it.
        if let Some(con) = fullscreen.or(ws) {
            self.push_items(con, focused, &mut items);
        }
        if fullscreen.is_none() {
            for &child in &self.get(output).nodes {
                let c = self.get(child);
                if c.kind == ConKind::Dockarea && c.mapped {
                    self.push_items(child, focused, &mut items);
                }
            }
        }
        let name = self.get(output).name().to_string();
        OutputLayout { output, name, rect, fullscreen: fullscreen.is_some(), items }
    }

    /// The mapped tiling containers from `con` down, front to back.
    fn push_items(&self, con: ConId, focused: Option<ConId>, items: &mut Vec<Item>) {
        let c = self.get(con);
        if c.window.is_some() {
            if let Some(window) = c.window.as_ref().and_then(|w| w.id)
                && self.is_window_visible(con)
            {
                items.push(Item::Window { con, window, rect: self.content_rect(con) });
                self.push_border(con, focused, items);
                if self.draws_deco_into_frame(con) {
                    let d = c.deco_rect;
                    self.push_title(con, Rect::new(c.rect.x, c.rect.y, d.width, d.height), focused, items);
                }
            }
            return;
        }
        if matches!(c.layout, Layout::Tabbed | Layout::Stacked) && self.is_window_visible(con) {
            for &child in &c.nodes {
                let d = self.get(child).deco_rect;
                if self.effective_border_style(child) == BorderStyle::Normal {
                    let rect = Rect::new(c.rect.x + d.x, c.rect.y + d.y, d.width, d.height);
                    self.push_title(child, rect, focused, items);
                }
            }
        }
        for &child in &c.nodes {
            if self.get(child).mapped {
                self.push_items(child, focused, items);
            }
        }
    }

    /// The border around a window, side by side with it (i3's `x_get_border_rectangles`).
    fn push_border(&self, con: ConId, focused: Option<ConId>, items: &mut Vec<Item>) {
        if self.effective_border_style(con) == BorderStyle::None {
            return;
        }
        let c = self.get(con);
        let (r, w) = (c.rect, c.window_rect);
        let titlebar = if self.draws_deco_into_frame(con) { c.deco_rect.height } else { 0 };
        let right = r.width - (w.x + w.width);
        let bottom = r.height - (w.y + w.height);

        // The single window of a split container shows where the next one will open.
        let split = c.parent.map(|p| self.get(p)).filter(|p| p.nodes.len() == 1 && p.kind != ConKind::FloatingCon);
        let indicator = match split.map(|p| p.layout) {
            Some(Layout::SplitH) => Some(Side::IndicatorRight),
            Some(Layout::SplitV) => Some(Side::IndicatorBottom),
            _ => None,
        };
        let role = self.role(con, focused);
        let mut side = |side: Side, x: i32, y: i32, width: i32, height: i32| {
            if width > 0 && height > 0 {
                items.push(Item::Border { con, side, rect: Rect::new(r.x + x, r.y + y, width, height), role });
            }
        };
        match indicator {
            Some(Side::IndicatorRight) => side(Side::IndicatorRight, w.x + w.width, w.y, right, w.height),
            Some(_) => side(Side::IndicatorBottom, w.x, w.y + w.height, w.width, bottom),
            None => {}
        }
        // Listed after the indicator, so the indicator is drawn over them.
        side(Side::Left, 0, titlebar, w.x, r.height - titlebar);
        side(Side::Right, w.x + w.width, titlebar, right, r.height - titlebar);
        side(Side::Bottom, w.x, w.y + w.height, w.width, bottom);
        side(Side::Top, w.x, titlebar, w.width, w.y - titlebar);
    }

    fn push_title(&self, con: ConId, rect: Rect, focused: Option<ConId>, items: &mut Vec<Item>) {
        if rect.width <= 0 || rect.height <= 0 {
            return;
        }
        let c = self.get(con);
        let mut marks = String::new();
        for m in &c.marks {
            if !m.starts_with('_') {
                marks.push('[');
                marks.push_str(m);
                marks.push(']');
            }
        }
        let icon = c.window.as_ref().filter(|_| c.window_icon_padding > -1).map(|w| TitleIcon {
            window: w.id,
            x11_id: w.x11_id,
            app: w.class.clone(),
            padding: c.window_icon_padding.max(1),
        });
        items.push(Item::Title(Title {
            con,
            rect,
            role: self.role(con, focused),
            text: self.title(con),
            marks,
            icon,
        }));
    }

    /// The color class of a container (i3's `x_draw_decoration`).
    fn role(&self, con: ConId, focused: Option<ConId>) -> Role {
        let c = self.get(con);
        let Some(focused) = focused else { return Role::Unfocused };
        if c.urgent {
            Role::Urgent
        } else if con == focused || self.has_ancestor(con, focused) {
            // Also everything inside a focused container (`focus parent`).
            Role::Focused
        } else if c.parent.is_some_and(|p| self.get(p).focus.first() == Some(&con)) {
            if !c.is_leaf() && self.has_ancestor(focused, con) { Role::FocusedTabTitle } else { Role::FocusedInactive }
        } else {
            Role::Unfocused
        }
    }

    /// A titlebar's text: the window title, the container's layout (`i3: H[foot foot]`), or `title_format` with
    /// its placeholders filled in.
    fn title(&self, con: ConId) -> String {
        self.formatted_title(con).unwrap_or_else(|| self.plain_title(con))
    }

    fn plain_title(&self, con: ConId) -> String {
        let c = self.get(con);
        match &c.window {
            Some(w) => w.title.clone().unwrap_or_default(),
            None => format!("i3: {}", self.layout_summary(con)),
        }
    }

    /// The custom title from `title_format` with its placeholders filled in (`None` when no `title_format` is set).
    /// Used both for titlebar rendering and for X11's `_NET_WM_VISIBLE_NAME`.
    pub fn formatted_title(&self, con: ConId) -> Option<String> {
        let c = self.get(con);
        let format = c.title_format.as_deref()?;
        let title = self.plain_title(con);
        let field = |f: fn(&crate::con::WindowInfo) -> &Option<String>| {
            c.window.as_ref().and_then(|w| f(w).as_deref()).unwrap_or("")
        };
        let (class, instance, machine) = (field(|w| &w.class), field(|w| &w.instance), field(|w| &w.machine));
        let mut out = String::with_capacity(format.len());
        let mut rest = format;
        while let Some(i) = rest.find('%') {
            out.push_str(&rest[..i]);
            rest = &rest[i..];
            if let Some(after) = rest.strip_prefix("%title") {
                out.push_str(&title);
                rest = after;
            } else if let Some(after) = rest.strip_prefix("%class") {
                out.push_str(class);
                rest = after;
            } else if let Some(after) = rest.strip_prefix("%instance") {
                out.push_str(instance);
                rest = after;
            } else if let Some(after) = rest.strip_prefix("%machine") {
                out.push_str(machine);
                rest = after;
            } else {
                out.push('%');
                rest = &rest[1..];
            }
        }
        out.push_str(rest);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::con::WindowInfo;
    use crate::settings::Settings;

    fn info(id: u64) -> WindowInfo {
        let name = format!("w{id}");
        WindowInfo { id: Some(WindowId(id)), title: Some(name.clone()), class: Some(name), ..Default::default() }
    }

    fn tree() -> Tree {
        let mut tree = Tree::new(Settings::default());
        tree.add_output("A", Rect::new(0, 0, 1000, 600), Owner::User);
        tree
    }

    fn snapshot(tree: &mut Tree) -> Snapshot {
        tree.render(&[]);
        tree.snapshot(&[])
    }

    fn run(tree: &mut Tree, command: &str) {
        let out = tree.run_command_str(command, &Owner::User);
        assert!(out.results.iter().all(|r| r.success), "{command}: {:?}", out.results);
    }

    fn titles(layout: &OutputLayout) -> Vec<(&str, Role)> {
        let title = |i: &'_ Item| matches!(i, Item::Title(_));
        layout
            .items
            .iter()
            .filter(|i| title(i))
            .map(|i| match i {
                Item::Title(t) => (t.text.as_str(), t.role),
                _ => unreachable!(),
            })
            .collect()
    }

    fn windows(layout: &OutputLayout) -> Vec<u64> {
        layout.items.iter().filter_map(|i| if let Item::Window { window, .. } = i { Some(window.0) } else { None }).collect()
    }

    #[test]
    fn border_and_titlebar_surround_the_window_without_gaps_or_overlap() {
        let mut tree = tree();
        tree.manage(info(1));
        tree.manage(info(2));
        let s = snapshot(&mut tree);
        let out = s.output("A").unwrap();
        let area = |r: &Rect| i64::from(r.width) * i64::from(r.height);
        let covered: i64 = out
            .items
            .iter()
            .map(|i| match i {
                Item::Window { rect, .. } | Item::Border { rect, .. } => area(rect),
                Item::Title(t) => area(&t.rect),
            })
            .sum();
        assert_eq!(covered, 1000 * 600);
        assert_eq!(titles(out), [("w1", Role::Unfocused), ("w2", Role::Focused)]);
    }

    #[test]
    fn the_only_window_of_a_split_shows_where_the_next_one_opens() {
        let mut tree = tree();
        tree.manage(info(1));
        let side = |s: &Snapshot| {
            s.outputs[0].items.iter().find_map(|i| match i {
                Item::Border { side: side @ (Side::IndicatorRight | Side::IndicatorBottom), .. } => Some(*side),
                _ => None,
            })
        };
        assert_eq!(side(&snapshot(&mut tree)), Some(Side::IndicatorRight));
        run(&mut tree, "split v");
        assert_eq!(side(&snapshot(&mut tree)), Some(Side::IndicatorBottom));
        tree.manage(info(2));
        assert_eq!(side(&snapshot(&mut tree)), None);
    }

    #[test]
    fn tabs_show_the_selected_window_and_all_titles() {
        let mut tree = tree();
        tree.manage(info(1));
        tree.manage(info(2));
        run(&mut tree, "layout tabbed");
        let s = snapshot(&mut tree);
        let out = s.output("A").unwrap();
        assert_eq!(windows(out), [2]);
        assert_eq!(titles(out), [("w1", Role::Unfocused), ("w2", Role::Focused)]);
        assert!(!s.placement(WindowId(1)).unwrap().visible);
        assert_eq!(s.placement(WindowId(1)).unwrap().rect, s.placement(WindowId(2)).unwrap().rect);
    }

    #[test]
    fn the_tab_of_a_split_with_the_focus_is_not_focused_itself_like_in_i3() {
        let mut tree = tree();
        tree.manage(info(1));
        tree.manage(info(2));
        run(&mut tree, "layout tabbed, split v");
        tree.manage(info(3));
        let s = snapshot(&mut tree);
        let all = titles(s.output("A").unwrap());
        assert!(all.contains(&("i3: V[w2 w3]", Role::FocusedTabTitle)), "{all:?}");
        assert!(all.contains(&("w3", Role::Focused)), "{all:?}");
        assert!(all.contains(&("w2", Role::Unfocused)), "{all:?}");

        run(&mut tree, "focus parent");
        let s = snapshot(&mut tree);
        let all = titles(s.output("A").unwrap());
        assert!(all.contains(&("i3: V[w2 w3]", Role::Focused)), "{all:?}");
        assert!(all.contains(&("w2", Role::Focused)), "everything in a focused container: {all:?}");
    }

    #[test]
    fn title_format_marks_and_icons() {
        let mut tree = tree();
        let con = tree.manage(info(1));
        assert_eq!(tree.formatted_title(con), None);
        run(&mut tree, "title_format \"%class: %title\", mark --add a, mark --add _hidden, title_window_icon padding 3px");
        assert_eq!(tree.formatted_title(con).as_deref(), Some("w1: w1"));
        let s = snapshot(&mut tree);
        let title = s.outputs[0].items.iter().find_map(|i| if let Item::Title(t) = i { Some(t) } else { None }).unwrap();
        assert_eq!(title.text, "w1: w1");
        assert_eq!(title.marks, "[a]");
        assert_eq!(
            title.icon,
            Some(TitleIcon { window: Some(WindowId(1)), x11_id: None, app: Some("w1".to_string()), padding: 3 })
        );
        // Placeholders inside the title itself are not expanded a second time.
        tree.update_window(con, |w| w.title = Some("100% %class".into()));
        assert_eq!(tree.formatted_title(con).as_deref(), Some("w1: 100% %class"));
        run(&mut tree, "title_format %title");
        assert_eq!(tree.formatted_title(con), None);
    }

    #[test]
    fn floating_windows_are_on_top_and_reach_over_to_other_outputs() {
        let mut tree = tree();
        tree.add_output("B", Rect::new(1000, 0, 1000, 600), Owner::User);
        tree.manage(info(1));
        tree.manage(info(2));
        run(&mut tree, "floating enable, resize set 400 px 300 px, move position 800 px 100 px");
        let s = snapshot(&mut tree);
        assert_eq!(windows(s.output("A").unwrap()), [2, 1]);
        assert_eq!(windows(s.output("B").unwrap()), [2]);
        run(&mut tree, "move position 100 px 100 px");
        assert!(windows(snapshot(&mut tree).output("B").unwrap()).is_empty());
    }

    /// Content size and centre of a window.
    fn size_and_centre(s: &Snapshot, window: u64) -> ((i32, i32), (i32, i32)) {
        let r = s.placement(WindowId(window)).unwrap().rect;
        ((r.width, r.height), r.center())
    }

    #[test]
    fn dialogs_choose_their_size_and_open_over_their_parent() {
        let mut tree = tree();
        tree.manage(info(1));
        let parent = tree.manage(info(2));
        tree.render(&[]);
        let dialog = WindowInfo { transient_for: Some(WindowId(2)), window_type: Some("dialog".into()), ..info(3) };
        let con = tree.manage(dialog);
        let s = snapshot(&mut tree);
        assert!(s.placement(WindowId(3)).unwrap().natural_size);

        assert!(tree.window_drew(con, 300, 200));
        let s = snapshot(&mut tree);
        assert!(!s.placement(WindowId(3)).unwrap().natural_size);
        let (size, centre) = size_and_centre(&s, 3);
        assert_eq!(size, (300, 200));
        let over = tree.get(parent).rect.center();
        assert!((centre.0 - over.0).abs() <= 1 && (centre.1 - over.1).abs() <= 10, "{centre:?} over {over:?}");

        assert!(!tree.window_drew(con, 300, 200), "nothing new");
        let corner = |s: &Snapshot| (s.placement(WindowId(3)).unwrap().rect.x, s.placement(WindowId(3)).unwrap().rect.y);
        let before = corner(&s);
        assert!(tree.window_drew(con, 300, 350), "the dialog grew");
        let s = snapshot(&mut tree);
        assert_eq!((size_and_centre(&s, 3).0, corner(&s)), ((300, 350), before));
    }

    #[test]
    fn a_dialog_larger_than_the_screen_is_made_to_fit() {
        let mut tree = tree();
        let con = tree.manage(WindowInfo { window_type: Some("dialog".into()), ..info(1) });
        tree.render(&[]);
        tree.window_drew(con, 3000, 2000);
        tree.render(&[]);
        let fc = tree.floating_con_of(con).unwrap();
        assert_eq!(tree.get(fc).rect, Rect::new(0, 0, 1000, 600));
    }

    #[test]
    fn tiled_windows_get_a_usable_size_when_made_floating() {
        let mut tree = tree();
        let con = tree.manage(info(1));
        tree.render(&[]);
        assert!(!tree.window_drew(con, 996, 580), "tiled windows do not change the layout");
        run(&mut tree, "floating enable");
        let s = snapshot(&mut tree);
        assert!(!s.placement(WindowId(1)).unwrap().natural_size);
        assert_eq!(size_and_centre(&s, 1).0, (500, 450));
    }

    #[test]
    fn fullscreen_hides_the_rest() {
        let mut tree = tree();
        tree.add_output("B", Rect::new(1000, 0, 1000, 600), Owner::User);
        tree.manage(info(1));
        tree.manage(info(2));
        run(&mut tree, "fullscreen enable");
        let s = snapshot(&mut tree);
        let a = s.output("A").unwrap();
        assert!(a.fullscreen && !s.output("B").unwrap().fullscreen);
        assert_eq!(a.items, [Item::Window { con: a_con(&s, 2), window: WindowId(2), rect: Rect::new(0, 0, 1000, 600) }]);

        run(&mut tree, "fullscreen disable, fullscreen enable global");
        let s = snapshot(&mut tree);
        for name in ["A", "B"] {
            let out = s.output(name).unwrap();
            assert!(out.fullscreen);
            assert_eq!(windows(out), [2], "{name} shows its part of the window");
        }
        assert_eq!(s.placement(WindowId(2)).unwrap().rect, Rect::new(0, 0, 2000, 600));
    }

    fn a_con(s: &Snapshot, window: u64) -> ConId {
        s.placement(WindowId(window)).unwrap().con
    }

    #[test]
    fn hidden_workspaces_are_laid_out_but_not_shown() {
        let mut tree = tree();
        tree.manage(info(1));
        run(&mut tree, "workspace 2");
        let s = snapshot(&mut tree);
        assert!(s.output("A").unwrap().items.is_empty());
        let hidden = s.placement(WindowId(1)).unwrap();
        assert!(!hidden.visible);
        assert!(hidden.rect.width > 900, "has its real size already: {:?}", hidden.rect);
    }

    #[test]
    fn nothing_changed_means_equal_snapshots() {
        let mut tree = tree();
        tree.manage(info(1));
        tree.manage(info(2));
        let before = snapshot(&mut tree);
        assert_eq!(before, snapshot(&mut tree));
        run(&mut tree, "focus left");
        assert_ne!(before, snapshot(&mut tree));
    }

    /// Every place the pointer can go to, one after the other, on two outputs with tabs, a stack, a floating window and
    /// marks: where a change of focus needs no layout, the snapshot made from the one before is the full one.
    #[test]
    fn a_snapshot_for_a_change_of_focus_by_the_mouse_is_the_full_one() {
        let mut tree = tree();
        tree.add_output("B", Rect::new(1000, 0, 800, 600), Owner::User);
        tree.manage(info(1));
        tree.manage(info(2));
        run(&mut tree, "split v");
        tree.manage(info(3));
        run(&mut tree, "layout stacking, mark --add s");
        run(&mut tree, "focus left, split v");
        tree.manage(info(4));
        run(&mut tree, "layout tabbed");
        tree.manage(info(5));
        run(&mut tree, "floating enable");
        run(&mut tree, "focus output B");
        tree.manage(info(6));
        tree.manage(info(7));
        run(&mut tree, "split v");
        tree.manage(info(8));
        let mut prev = snapshot(&mut tree);
        let points: Vec<(i32, i32)> = prev
            .outputs
            .iter()
            .flat_map(|o| &o.items)
            .filter_map(|item| match item {
                Item::Window { rect, .. } => Some(*rect),
                Item::Title(title) => Some(title.rect),
                Item::Border { .. } => None,
            })
            .map(|r| (r.x + r.width / 2, r.y + r.height / 2))
            .collect();
        let mut quick = 0;
        for &(x, y) in points.iter().chain(points.iter().rev()) {
            if !tree.focus_follows_mouse(x, y) {
                continue;
            }
            let next = if tree.focus_change_needs_layout() {
                snapshot(&mut tree)
            } else {
                quick += 1;
                tree.snapshot_focus_only(&prev, &[])
            };
            assert_eq!(next, snapshot(&mut tree), "after the pointer went to {x},{y}");
            prev = next;
        }
        assert!(quick >= 8, "only {quick} changes of focus without a layout");
    }
}
