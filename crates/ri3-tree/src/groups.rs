//! Containers as screen-cast sources ("groups"): which containers can be shared, what a shared container
//! shows and how it is described. The compositor renders what these functions select.

use crate::con::{ConId, ConKind, Layout, Owner, WindowId};
use crate::rect::Rect;
use crate::tree::Tree;

/// What a captured container shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub con: ConId,
    /// The bounding box of the windows, in absolute coordinates.
    pub rect: Rect,
    /// The windows front to back, with their content areas in absolute coordinates.
    pub windows: Vec<(WindowId, Rect)>,
}

impl Tree {
    /// i3's summary of a container's layout, as its titlebar shows it: `T[firefox foot]`,
    /// `H[foot V[foot foot]]`. Windows are named by their class (the Wayland app id).
    pub fn layout_summary(&self, con: ConId) -> String {
        let c = self.get(con);
        if let Some(w) = &c.window {
            return w.class.clone().or_else(|| w.title.clone()).unwrap_or_default();
        }
        let prefix = match c.layout {
            Layout::SplitH => "H",
            Layout::SplitV => "V",
            Layout::Stacked => "S",
            Layout::Tabbed => "T",
            _ => "",
        };
        let inner: Vec<String> = c.nodes.iter().map(|&child| self.layout_summary(child)).collect();
        format!("{prefix}[{}]", inner.join(" "))
    }

    /// The containers `owner` can share as a group, in tree order: workspaces and containers (not windows
    /// themselves) with at least one window. The scratchpad is left out.
    pub fn shareable_groups(&self, owner: &Owner) -> Vec<ConId> {
        let mut out = Vec::new();
        for output in self.outputs_of(owner) {
            for ws in self.get(self.output_content(output)).nodes.clone() {
                let mut stack = vec![ws];
                while let Some(con) = stack.pop() {
                    let c = self.get(con);
                    if c.window.is_some() || c.kind == ConKind::FloatingCon {
                        continue;
                    }
                    if !self.windows_below(con).is_empty() {
                        out.push(con);
                    }
                    stack.extend(c.nodes.iter().rev());
                }
            }
        }
        out
    }

    /// What a captured container shows: the content of its windows, without borders and titlebars. For a
    /// workspace that is its floating windows (topmost first), then the tiling windows that are the selected tab
    /// of every tabbed or stacked container between them and `con`. A window shows itself. This does not depend
    /// on whether `con` is visible, so a container on a hidden workspace or in a background tab is captured as
    /// it would look. `None` when there is no window with a size.
    pub fn group(&self, con: ConId) -> Option<Group> {
        let windows: Vec<(WindowId, Rect)> = self
            .group_shown_windows(con)
            .into_iter()
            .filter_map(|c| Some((self.get(c).window.as_ref()?.id?, self.content_rect(c))))
            .filter(|(_, r)| r.width > 0 && r.height > 0)
            .collect();
        let rect = windows.iter().map(|(_, r)| *r).reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            let (right, bottom) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
            Rect::new(x, y, right - x, bottom - y)
        })?;
        Some(Group { con, rect, windows })
    }

    fn group_shown_windows(&self, group: ConId) -> Vec<ConId> {
        let c = self.get(group);
        if c.window.is_some() {
            return vec![group];
        }
        let mut out = Vec::new();
        for &f in c.floating_nodes.iter().rev() {
            out.extend(self.windows_below(f));
        }
        let mut stack = vec![group];
        while let Some(con) = stack.pop() {
            let c = self.get(con);
            if c.window.is_some() {
                out.push(con);
                continue;
            }
            if matches!(c.layout, Layout::Tabbed | Layout::Stacked) && c.kind != ConKind::Workspace {
                let selected = c.focus.iter().copied().find(|&child| self.get(child).kind != ConKind::FloatingCon);
                stack.extend(selected);
            } else {
                stack.extend(c.nodes.iter().rev());
            }
        }
        out
    }
}
