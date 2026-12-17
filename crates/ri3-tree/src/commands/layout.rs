//! Layout and decoration commands: `split`, `layout`, `layout toggle`, `border`, `title_format`,
//! `title_window_icon` (i3's `tree_split`, `con_set_layout`, `con_toggle_layout`, `con_set_border_style`).

use ri3_config::command::{self as cmd, BorderAction, LayoutToggle, SplitDirection, TitleWindowIcon, ToggleLayout};
use ri3_config::config::BorderStyle as ConfigBorderStyle;

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::tree::Tree;

impl Tree {
    /// `split h|v|toggle` (`toggle` splits against the parent's current orientation).
    pub(super) fn cmd_split(&mut self, ctx: &Ctx, direction: SplitDirection, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            let orientation = match direction {
                SplitDirection::Horizontal => Orientation::Horizontal,
                SplitDirection::Vertical => Orientation::Vertical,
                SplitDirection::Toggle => {
                    let c = self.get(con);
                    let layout =
                        if c.kind == ConKind::Workspace { c.layout } else { self.get(c.parent.unwrap()).layout };
                    if layout == Layout::SplitH { Orientation::Vertical } else { Orientation::Horizontal }
                }
            };
            self.tree_split(con, orientation);
        }
        out.ok();
    }

    /// i3's `tree_split`: wraps `con` in a new split container, or just changes the orientation of a split
    /// parent that has `con` as its only child (or of a workspace with fewer than two children).
    pub(crate) fn tree_split(&mut self, con: ConId, orientation: Orientation) {
        let mut con = con;
        let c = self.get(con);
        if c.floating.is_on() || matches!(c.kind, ConKind::FloatingCon | ConKind::Output | ConKind::Root) {
            return;
        }
        if c.kind == ConKind::Workspace {
            if c.nodes.len() < 2 {
                let ws = self.get_mut(con);
                if ws.nodes.is_empty() {
                    ws.workspace_layout = Layout::Default;
                }
                ws.layout = Layout::split(orientation);
                return;
            }
            con = self.workspace_encapsulate(con).unwrap();
        }
        let parent = self.get(con).parent.unwrap();
        let p = self.get(parent);
        if p.nodes.len() == 1 && p.layout.is_split() {
            self.get_mut(parent).layout = Layout::split(orientation);
            return;
        }
        let new = self.new_con(ConKind::Con);
        let owner = self.get(con).owner.clone();
        let percent = self.get(con).percent;
        {
            let n = self.get_mut(new);
            n.parent = Some(parent);
            n.layout = Layout::split(orientation);
            n.percent = percent;
            n.owner = owner;
        }
        let p = self.get_mut(parent);
        for list in [&mut p.nodes, &mut p.focus] {
            if let Some(slot) = list.iter_mut().find(|c| **c == con) {
                *slot = new;
            }
        }
        {
            let c = self.get_mut(con);
            c.parent = None;
            c.percent = 0.0;
        }
        self.attach(con, new, false);
    }

    /// `layout default|stacked|tabbed|splitv|splith`.
    pub(super) fn cmd_layout(&mut self, ctx: &Ctx, layout: cmd::Layout, out: &mut CommandOutcome) {
        let layout = match layout {
            cmd::Layout::Default => Layout::Default,
            cmd::Layout::Stacked => Layout::Stacked,
            cmd::Layout::Tabbed => Layout::Tabbed,
            cmd::Layout::SplitV => Layout::SplitV,
            cmd::Layout::SplitH => Layout::SplitH,
        };
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if self.exists(con) {
                self.set_layout(con, layout);
            }
        }
        out.ok();
    }

    /// i3's `con_set_layout`: changes the layout of `con`'s parent (of `con` itself for workspaces). A
    /// workspace with children gets a new container with the layout around them; a single child of a single
    /// child is unwrapped first so toggling between layouts does not nest containers. `Default` means the
    /// last split layout.
    pub(crate) fn set_layout(&mut self, con: ConId, layout: Layout) {
        let mut con = if self.get(con).kind == ConKind::Workspace { con } else { self.get(con).parent.unwrap() };
        if matches!(self.get(con).kind, ConKind::Output | ConKind::Root | ConKind::Dockarea) {
            return;
        }
        let current = self.get(con).layout;
        if current.is_split() {
            self.get_mut(con).last_split_layout = current;
        }

        if self.get(con).kind == ConKind::Workspace {
            if self.get(con).nodes.is_empty() {
                let ws = self.get_mut(con);
                ws.workspace_layout =
                    if matches!(layout, Layout::Stacked | Layout::Tabbed) { layout } else { Layout::Default };
                ws.layout = layout;
            } else if layout != Layout::Default {
                let last_split = self.get(con).last_split_layout;
                let new = self.wrap_children(con, layout);
                self.get_mut(new).last_split_layout = last_split;
                self.attach(new, con, false);
                let owner = self.get(con).owner.clone();
                self.flatten(self.root, &owner);
                return;
            }
        }

        let parent = self.get(con).parent.unwrap();
        if self.get(con).kind != ConKind::Workspace
            && self.get(parent).kind != ConKind::Workspace
            && self.get(con).nodes.len() == 1
            && self.get(parent).nodes.len() == 1
        {
            // Avoid S[V[w]] → S[S[w]] → … chains: drop the redundant middle container.
            let child = self.get(con).nodes[0];
            self.detach(child);
            self.attach(child, parent, true);
            self.get_mut(parent).last_split_layout = self.get(con).last_split_layout;
            self.close_recursive(con);
            self.fix_percent(parent);
            con = parent;
        }

        let c = self.get_mut(con);
        c.layout = if layout == Layout::Default {
            if c.last_split_layout == Layout::Default { Layout::SplitH } else { c.last_split_layout }
        } else {
            layout
        };
    }

    /// `layout toggle [split|all|<layouts…>]`.
    pub(super) fn cmd_layout_toggle(&mut self, ctx: &Ctx, toggle: &LayoutToggle, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if self.exists(con) {
                self.toggle_layout(con, toggle);
            }
        }
        out.ok();
    }

    /// i3's `con_toggle_layout`.
    fn toggle_layout(&mut self, con: ConId, toggle: &LayoutToggle) {
        let parent = if self.get(con).kind == ConKind::Workspace { con } else { self.get(con).parent.unwrap() };
        let p = self.get(parent);
        let (current, last_split) = (p.layout, p.last_split_layout);
        let next = match toggle {
            LayoutToggle::Cycle(layouts) => {
                let mut new_layout = None;
                let mut found_current = false;
                for &entry in layouts {
                    let layout = match entry {
                        ToggleLayout::Split if current.is_split() => {
                            if current == Layout::SplitH {
                                Layout::SplitV
                            } else {
                                Layout::SplitH
                            }
                        }
                        ToggleLayout::Split => {
                            if last_split == Layout::Default {
                                Layout::SplitH
                            } else {
                                last_split
                            }
                        }
                        ToggleLayout::Stacked => Layout::Stacked,
                        ToggleLayout::Tabbed => Layout::Tabbed,
                        ToggleLayout::SplitV => Layout::SplitV,
                        ToggleLayout::SplitH => Layout::SplitH,
                    };
                    if new_layout.is_none() {
                        new_layout = Some(layout);
                    }
                    if found_current {
                        new_layout = Some(layout);
                        break;
                    }
                    if current == layout {
                        found_current = true;
                    }
                }
                new_layout
            }
            LayoutToggle::Default | LayoutToggle::All => {
                let all = matches!(toggle, LayoutToggle::All);
                match current {
                    Layout::Stacked => Some(Layout::Tabbed),
                    Layout::Tabbed if all => Some(Layout::SplitH),
                    Layout::Tabbed => Some(last_split),
                    Layout::SplitH if all => Some(Layout::SplitV),
                    Layout::SplitH | Layout::SplitV => Some(Layout::Stacked),
                    _ => None,
                }
            }
        };
        if let Some(layout) = next {
            self.set_layout(con, layout);
        }
    }

    /// `border normal|pixel|none|toggle [<width>]`.
    pub(super) fn cmd_border(&mut self, ctx: &Ctx, action: BorderAction, width: Option<i32>, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            let style = match action {
                BorderAction::Toggle => self.get(con).border_style.toggled(),
                BorderAction::Set(ConfigBorderStyle::Normal) => BorderStyle::Normal,
                BorderAction::Set(ConfigBorderStyle::Pixel) => BorderStyle::Pixel,
                BorderAction::Set(ConfigBorderStyle::None) => BorderStyle::None,
            };
            let width = self.border_width_for(con, style, width);
            self.set_border_style(con, style, width);
        }
        out.ok();
    }

    /// i3's `border_width_from_style`: 0 for no border, the given width, the configured default for the
    /// container's default style, else 2 for normal and 1 for pixel borders.
    fn border_width_for(&self, con: ConId, style: BorderStyle, width: Option<i32>) -> i32 {
        if style == BorderStyle::None {
            return 0;
        }
        if let Some(w) = width {
            return w;
        }
        let s = &self.settings;
        let floating = self.floating_con_of(con).is_some();
        if floating && style == s.default_floating_border {
            s.default_floating_border_width
        } else if !floating && style == s.default_border {
            s.default_border_width
        } else if style == BorderStyle::Normal {
            2
        } else {
            1
        }
    }

    /// i3's `con_set_border_style`: floating windows keep their position and size, their floating
    /// container grows or shrinks around them.
    pub(crate) fn set_border_style(&mut self, con: ConId, style: BorderStyle, width: i32) {
        if !self.get(con).floating.is_on() {
            let c = self.get_mut(con);
            c.border_style = style;
            c.border_width = width;
            return;
        }
        let parent = self.get(con).parent.unwrap();
        let before = self.border_rect(con);
        {
            let c = self.get_mut(con);
            c.border_style = style;
            c.border_width = width;
        }
        let after = self.border_rect(con);
        for id in [con, parent] {
            let c = self.get_mut(id);
            c.rect = c.rect + before - after;
        }
    }

    /// `title_format <format>`; `%title` alone restores the plain title.
    pub(super) fn cmd_title_format(&mut self, ctx: &Ctx, format: Option<&str>, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            self.get_mut(con).title_format = format.map(str::to_string);
        }
        out.ok();
    }

    /// `title_window_icon yes|no|toggle [<padding>]` / `title_window_icon padding <px>`. A negative
    /// padding means "off" and remembers the padding to restore (`-(padding + 1)`), like i3.
    pub(super) fn cmd_title_window_icon(&mut self, ctx: &Ctx, icon: TitleWindowIcon, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            let current = self.get(con).window_icon_padding;
            self.get_mut(con).window_icon_padding = match icon {
                TitleWindowIcon::On { padding } => padding,
                TitleWindowIcon::Off => -1,
                TitleWindowIcon::Toggle { padding } if padding > 0 => {
                    if current < 0 {
                        padding
                    } else {
                        -(padding + 1)
                    }
                }
                TitleWindowIcon::Toggle { .. } => -(current + 1),
            };
        }
        out.ok();
    }
}
