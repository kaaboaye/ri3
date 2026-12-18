//! The pointer: what a click, a drag or hovering does to the user's part of the tree.
//!
//! Ported from i3 4.25 (© 2009 Michael Stapelberg and contributors, BSD-3-Clause): `click.c`, `tiling_drag.c`,
//! the interactive parts of `resize.c` and `floating.c`, `drag.c`, and the pointer handlers of `handlers.c`.
//!
//! The compositor finds what is under the pointer with [`Tree::click_at`], asks [`Tree::route_click`] what a
//! button does there and carries out the [`ClickOutcome`]: it delivers or swallows the event, runs bindings,
//! and runs interactive drags (grabbing the pointer, drawing the resize bar or the drop indicator) while the
//! tree computes the geometry and applies the result. While a drag holds the pointer, focus does not follow
//! the mouse (X11 sends no EnterNotify during a grab). Coordinates are absolute logical pixels. Only the
//! user's outputs are ever hit: agent sessions have their own seat.
//!
//! i3 decides where a click landed from its X11 frames: a window's frame covers its whole rectangle (window,
//! titlebar and borders), a tabbed or stacked container's frame covers its tab bar, and split containers have
//! no frame, so gaps and empty workspaces are the root window. The same areas are used here, matching what
//! the compositor draws.

mod click;
mod drag;
mod drop;
mod hover;

pub use drop::{DropKind, DropTarget};

use crate::con::*;
use crate::rect::Rect;
use crate::tree::Tree;

/// Mouse buttons in i3's (X11) numbering, as used in `bindsym buttonN`.
pub const BUTTON_LEFT: u32 = 1;
pub const BUTTON_MIDDLE: u32 = 2;
pub const BUTTON_RIGHT: u32 = 3;
pub const BUTTON_SCROLL_UP: u32 = 4;
pub const BUTTON_SCROLL_DOWN: u32 = 5;
pub const BUTTON_SCROLL_LEFT: u32 = 6;
pub const BUTTON_SCROLL_RIGHT: u32 = 7;

/// How far the pointer has to move before a drag with `use_threshold` starts (i3's `drag.c`: about the
/// height of a titlebar).
pub const DRAG_THRESHOLD: i32 = 15;

/// Whether the pointer moved past [`DRAG_THRESHOLD`] since the button press.
pub fn threshold_exceeded(press: (i32, i32), now: (i32, i32)) -> bool {
    let (dx, dy) = ((now.0 - press.0) as i64, (now.1 - press.1) as i64);
    dx * dx + dy * dy > (DRAG_THRESHOLD as i64).pow(2)
}

/// Which part of a container a click hit (i3's `click_destination_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickDest {
    /// The window's frame outside its titlebar and window area.
    Border,
    /// A titlebar, or a tab or stack title of a tabbed/stacked container.
    Decoration,
    /// The window area (the client's surface).
    Inside,
}

/// The container under the pointer and the part of it that was hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Click {
    pub con: ConId,
    pub dest: ClickDest,
}

/// A button event as [`Tree::route_click`] needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClickInput {
    /// i3/X11 numbering: 1 left, 2 middle, 3 right, 4/5 wheel up/down, 6/7 wheel left/right, 8/9 back/forward.
    pub button: u32,
    pub release: bool,
    /// The `floating_modifier` is held.
    pub mod_pressed: bool,
    /// Shift is held: floating resizes keep the window's proportions.
    pub shift: bool,
}

/// Where a mouse binding applies (`bindsym --border`, `--whole-window`, `--exclude-titlebar`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BindingScope {
    pub border: bool,
    pub whole_window: bool,
    pub exclude_titlebar: bool,
}

impl BindingScope {
    /// i3's rule: titlebars unless `--exclude-titlebar`, the window area with `--whole-window`, the border
    /// with `--border`.
    pub fn applies_to(self, dest: ClickDest) -> bool {
        match dest {
            ClickDest::Decoration => !self.exclude_titlebar,
            ClickDest::Inside => self.whole_window,
            ClickDest::Border => self.border,
        }
    }
}

impl From<&ri3_config::config::Binding> for BindingScope {
    fn from(b: &ri3_config::config::Binding) -> BindingScope {
        BindingScope { border: b.border, whole_window: b.whole_window, exclude_titlebar: b.exclude_titlebar }
    }
}

/// The corner of a floating window that follows the pointer while resizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub fn left(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::BottomLeft)
    }

    pub fn top(self) -> bool {
        matches!(self, Corner::TopLeft | Corner::TopRight)
    }
}

/// What the compositor does with a button event after [`Tree::route_click`] (which already changed focus).
/// The drag outcomes swallow the event: the client never sees the press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickOutcome {
    /// Run the matching mouse binding as `[con_id=<clicked con>] <command>` and swallow the event.
    RunBinding,
    /// Deliver the event to the client under the pointer, if any (i3's `XCB_ALLOW_REPLAY_POINTER`; on a
    /// titlebar or border there is none).
    PassThrough,
    /// Swallow the event (i3's `XCB_ALLOW_ASYNC_POINTER` without an action).
    Consume,
    /// Move a floating window with the pointer: [`Tree::floating_drag_to`] on every motion,
    /// [`Tree::floating_revert`] if a key is pressed during the drag (i3's `DRAG_REVERT`).
    FloatingMove { floating_con: ConId, use_threshold: bool },
    /// Resize a floating window by `corner`: [`Tree::floating_resize_drag`] on every motion,
    /// [`Tree::floating_revert`] on a key press. Never uses a threshold.
    FloatingResize { floating_con: ConId, corner: Corner, proportional: bool },
    /// Move the border between two neighbouring tiling containers (`first` is left of or above `second`).
    /// The compositor shows a 2px bar along `second` at `initial_position` (an x for horizontal, a y for
    /// vertical resizes), warps the pointer there unless `use_threshold` (then it warps once the threshold is
    /// passed, keeping the distance travelled), moves the bar to every position [`Tree::tiling_resize_clamp`]
    /// accepts, and calls [`Tree::tiling_resize_finish`] with `bar - initial_position` on release (nothing on a
    /// key press).
    TilingResize { first: ConId, second: ConId, orientation: Orientation, initial_position: i32, use_threshold: bool },
    /// Drag a tiling container: show the indicator of [`Tree::drop_target`] while moving and call
    /// [`Tree::apply_drop`] on release (nothing on a key press). Focus must not follow the mouse meanwhile.
    TilingDrag { con: ConId, use_threshold: bool },
}

impl Tree {
    /// The container under (x, y) and the part of it that was hit (the target of i3's `handle_button_press`),
    /// on the visible workspace of the user's output there: floating windows first (topmost first; while a
    /// container is fullscreen only those drawn above it), then the fullscreen container covering the
    /// workspace, then the tiling containers. Tab and stack titles hit the tab's child (which may be a split
    /// container) with [`ClickDest::Decoration`]; on a window, its own titlebar is `Decoration`, its window
    /// area `Inside` and the rest of its frame `Border`. `None` over gaps and empty space (i3's root window,
    /// see [`Tree::click_on_root`]). Needs a [`Tree::render`] since the last tree change.
    pub fn click_at(&self, x: i32, y: i32) -> Option<Click> {
        let output = self.output_containing(x, y, &Owner::User)?;
        let ws = self.visible_workspace(output)?;
        let fullscreen = self.fullscreen_covering(ws);
        // Layout marks the floating containers it draws as mapped (with fullscreen, only popups for it).
        let floating = self.get(ws).floating_nodes.iter().rev().filter(|&&f| self.get(f).mapped);
        let docks = self
            .get(output)
            .nodes
            .iter()
            .filter(|&&c| fullscreen.is_none() && self.get(c).kind == ConKind::Dockarea && self.get(c).mapped);
        floating.chain(&[fullscreen.unwrap_or(ws)]).chain(docks).find_map(|&con| self.hit(con, x, y))
    }

    /// The window container whose window area contains (x, y), with the stacking of [`Tree::click_at`]: the
    /// client that gets pointer events there.
    pub fn window_at(&self, x: i32, y: i32) -> Option<ConId> {
        self.click_at(x, y).filter(|c| c.dest == ClickDest::Inside).map(|c| c.con)
    }

    /// Hit-tests the subtree of `con`: windows by their frame, tabbed/stacked containers by their tab bar and
    /// their visible child, split containers by their children.
    fn hit(&self, con: ConId, x: i32, y: i32) -> Option<Click> {
        let c = self.get(con);
        if !c.mapped || !c.rect.contains(x, y) {
            return None;
        }
        let r = c.rect;
        if c.window.is_some() {
            let w = c.window_rect;
            let dest = if Rect::new(r.x + w.x, r.y + w.y, w.width, w.height).contains(x, y) {
                ClickDest::Inside
            } else if self.draws_deco_into_frame(con)
                && Rect::new(r.x, r.y, r.width, self.settings.deco_height).contains(x, y)
            {
                ClickDest::Decoration
            } else {
                ClickDest::Border
            };
            return Some(Click { con, dest });
        }
        if matches!(c.layout, Layout::Tabbed | Layout::Stacked) {
            // Like i3, the last title containing the point wins. 1px "titles" (a lone child with a pixel
            // border) are not drawn: that row is the child's border.
            for &child in c.nodes.iter().rev() {
                let d = self.get(child).deco_rect;
                if d.height > 1 && Rect::new(r.x + d.x, r.y + d.y, d.width, d.height).contains(x, y) {
                    return Some(Click { con: child, dest: ClickDest::Decoration });
                }
            }
            let selected = c.focus.iter().copied().find(|&f| self.get(f).kind != ConKind::FloatingCon);
            return selected.and_then(|s| self.hit(s, x, y));
        }
        c.nodes.iter().find_map(|&child| self.hit(child, x, y))
    }
}
