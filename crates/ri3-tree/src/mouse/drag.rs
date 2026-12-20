//! Interactive moves and resizes: floating windows following the pointer (i3's `drag_window_callback` and
//! `resize_window_callback`) and the tiling resize bar (`resize_callback` and the end of
//! `resize_graphical_handler`).

use super::*;

impl Tree {
    /// Moves a floating container to `start` (its rectangle when the drag began) shifted by the pointer's
    /// travel (i3's `drag_window_callback`). Once its center is over another output it moves to that output's
    /// visible workspace, taking the focus along if it had it.
    pub fn floating_drag_to(&mut self, fc: ConId, start: Rect, dx: i32, dy: i32) {
        let Some(fc) = self.drag_floating_con(fc) else { return };
        {
            let r = &mut self.get_mut(fc).rect;
            r.x = start.x + dx;
            r.y = start.y + dy;
        }
        self.floating_maybe_reassign_ws(fc, &Owner::User);
        self.mark_scratchpad_changed(fc);
        self.announce_focus();
    }

    /// Resizes a floating container from `start` by the pointer's travel, moving `corner` with the pointer
    /// and keeping the opposite corner in place (i3's `resize_window_callback`). `proportional` keeps the
    /// aspect ratio of `start`, growing the other side as needed. The window's and the config's size limits
    /// apply.
    pub fn floating_resize_drag(
        &mut self,
        fc: ConId,
        start: Rect,
        corner: Corner,
        dx: i32,
        dy: i32,
        proportional: bool,
    ) {
        let Some(fc) = self.drag_floating_con(fc) else { return };
        let mut width = if corner.left() { start.width - dx } else { start.width + dx };
        let mut height = if corner.top() { start.height - dy } else { start.height + dy };
        if proportional && start.height > 0 {
            let ratio = start.width as f64 / start.height as f64;
            width = width.max((height as f64 * ratio) as i32);
            height = height.max((width as f64 / ratio) as i32);
        }
        let current = self.get(fc).rect;
        self.get_mut(fc).rect = Rect::new(current.x, current.y, width.max(1), height.max(1));
        self.floating_check_size(fc);
        let r = &mut self.get_mut(fc).rect;
        r.x = if corner.left() { start.x + start.width - r.width } else { current.x };
        r.y = if corner.top() { start.y + start.height - r.height } else { current.y };
        self.floating_decided(fc, true);
        self.floating_decided(fc, false);
        self.mark_scratchpad_changed(fc);
    }

    /// Puts a floating container back to `start` when a drag is cancelled (i3's `DRAG_REVERT`), moving it
    /// back to its workspace if the drag had moved it to another output.
    pub fn floating_revert(&mut self, fc: ConId, start: Rect) {
        let Some(fc) = self.drag_floating_con(fc) else { return };
        self.floating_reposition(fc, start, &Owner::User);
        self.mark_scratchpad_changed(fc);
        self.announce_focus();
    }

    /// The floating container being dragged, if it still exists (the window may close during a drag).
    fn drag_floating_con(&self, con: ConId) -> Option<ConId> {
        self.try_get(con)?;
        self.floating_con_of(con)
    }

    /// Where the tiling resize bar goes for the pointer at `position` (x for horizontal resizes, y for
    /// vertical ones), or `None` to leave it where it is: i3 keeps it 25px away from the edges of `first`'s
    /// output.
    pub fn tiling_resize_clamp(&self, first: ConId, orientation: Orientation, position: i32) -> Option<i32> {
        let output = self.output_of(first)?;
        let r = self.get(output).rect;
        let (start, size) = if orientation == Orientation::Horizontal { (r.x, r.width) } else { (r.y, r.height) };
        (position >= start + 25 && position <= start + size - 25).then_some(position)
    }

    /// Ends a tiling resize: `first` grows by `pixels` (the bar's travel) at the expense of `second` (i3's
    /// `resize_neighboring_cons` after `resize_graphical_handler`). Returns whether anything changed; resizes
    /// that would leave either smaller than a pixel do nothing.
    pub fn tiling_resize_finish(&mut self, first: ConId, second: ConId, pixels: i32) -> bool {
        if pixels == 0 || !self.exists(first) || !self.exists(second) {
            return false;
        }
        let parent = self.get(first).parent;
        if parent.is_none() || parent != self.get(second).parent {
            return false;
        }
        self.resize_neighboring_cons(first, second, pixels, 0)
    }
}
