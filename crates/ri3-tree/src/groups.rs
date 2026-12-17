//! Containers as screen-cast sources ("groups"): which containers can be shared, what a shared container
//! shows and how it is described. The compositor renders what these functions select.

use crate::con::{ConId, ConKind, Layout, Owner};
use crate::rect::Rect;
use crate::tree::Tree;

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

    /// The windows a captured container shows, front to back: for a workspace its floating windows (topmost
    /// first), then the tiling windows that are the selected tab of every tabbed or stacked container between
    /// them and `group`. A window shows itself. This does not depend on whether `group` is visible, so a
    /// container on a hidden workspace or in a background tab is captured as it would look.
    pub fn group_shown_windows(&self, group: ConId) -> Vec<ConId> {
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

    /// The area a captured container covers, in absolute coordinates: the bounding box of the content (the
    /// window rectangles, without borders and titlebars) of the windows it shows. `None` when it shows no
    /// window with a size.
    pub fn group_content_rect(&self, group: ConId) -> Option<Rect> {
        let mut bounds: Option<(i32, i32, i32, i32)> = None;
        for con in self.group_shown_windows(group) {
            let c = self.get(con);
            let w = c.window_rect;
            if w.width <= 0 || w.height <= 0 {
                continue;
            }
            let (x0, y0) = (c.rect.x + w.x, c.rect.y + w.y);
            let (x1, y1) = (x0 + w.width, y0 + w.height);
            bounds = Some(match bounds {
                None => (x0, y0, x1, y1),
                Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
            });
        }
        bounds.map(|(x0, y0, x1, y1)| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}
