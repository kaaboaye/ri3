//! The scratchpad (i3's `scratchpad.c`): `move scratchpad` hides a window as a floating window on the
//! internal `__i3_scratch` workspace, `scratchpad show` cycles through hidden windows. The scratchpad
//! workspace is shared, but each owner only ever sees its own scratchpad windows.

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::tree::Tree;

impl Tree {
    /// `move scratchpad`.
    pub(super) fn cmd_move_scratchpad(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if self.exists(con) {
                self.scratchpad_move(con, ctx.owner);
            }
        }
        out.ok();
    }

    /// `scratchpad show` (or `[criteria] scratchpad show`): shows, hides or cycles scratchpad windows.
    pub(super) fn cmd_scratchpad_show(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        if !ctx.has_criteria() {
            let shown = self.scratchpad_show(None, ctx.owner);
            return out.result(shown);
        }
        let Some(targets) = self.targets(ctx, out) else { return };
        let mut shown = false;
        for con in targets {
            if self.exists(con) {
                shown |= self.scratchpad_show(Some(con), ctx.owner);
            }
        }
        out.result(shown);
    }

    /// i3's `scratchpad_move`: makes `con` float (as a user choice), moves its floating container to the
    /// scratchpad and remembers whether it was tiling before (`fresh`: resized and centered when first shown)
    /// or floating (`changed`). For a workspace, every child goes to the scratchpad.
    pub(crate) fn scratchpad_move(&mut self, con: ConId, owner: &Owner) {
        if self.get(con).kind == ConKind::Workspace {
            for child in self.get(con).focus.clone() {
                if self.exists(child) {
                    self.scratchpad_move(child, owner);
                }
            }
            return;
        }
        let scratch = self.scratch_workspace;
        if self.workspace_of(con) == Some(scratch) {
            return;
        }
        self.disable_fullscreen(con);
        let was_floating = self.floating_con_of(con);
        let fc = match was_floating {
            Some(fc) => fc,
            None => {
                if !self.floating_enable(con, false, owner) {
                    return;
                }
                self.get(con).parent.unwrap()
            }
        };
        self.move_con_to_workspace(fc, scratch, true, false, owner);
        if self.get(fc).scratchpad == ScratchpadState::None {
            self.get_mut(fc).scratchpad =
                if was_floating == Some(fc) { ScratchpadState::Changed } else { ScratchpadState::Fresh };
        }
    }

    /// i3's `scratchpad_show`. Without `con`: hides the focused scratchpad window, else focuses an unfocused
    /// scratchpad window on the focused workspace, else brings one shown on another workspace over, else
    /// shows the longest-hidden one. With `con`: hides it if it is shown on the focused workspace, else shows
    /// it there. A fresh scratchpad window is sized to half the output width and three quarters of its height
    /// and centered.
    pub(crate) fn scratchpad_show(&mut self, con: Option<ConId>, owner: &Owner) -> bool {
        let scratch = self.scratch_workspace;
        let Some(focused) = self.focused(owner) else { return false };
        let is_scratch_window = |tree: &Tree, c: ConId| {
            tree.floating_con_of(c).filter(|&fc| tree.get(fc).scratchpad != ScratchpadState::None)
        };

        if con.is_none() && is_scratch_window(self, focused).is_some() {
            self.scratchpad_move(focused, owner);
            return true;
        }

        // Leave fullscreen first.
        let fullscreen = self.ancestors(focused).find(|&c| self.fullscreen_mode(c) != FullscreenMode::None);
        if let Some(fs) = fullscreen.filter(|&fs| self.get(fs).kind != ConKind::Workspace) {
            self.disable_fullscreen(fs);
        }

        let Some(focused_ws) = self.workspace_of(focused) else { return false };
        if con.is_none() {
            // An unfocused scratchpad window on this workspace gets the focus.
            let focused_fc = self.floating_con_of(focused);
            let on_ws = self.get(focused_ws).floating_nodes.iter().copied().find(|&f| {
                is_scratch_window(self, f).is_some_and(|fc| Some(fc) != focused_fc) && &self.get(f).owner == owner
            });
            if let Some(walk) = on_ws {
                let leaf = self.descend_tiling_focused(walk);
                self.activate(leaf, owner);
                return true;
            }
            // A scratchpad window shown on another workspace comes over.
            let elsewhere = self.cons_of(owner).into_iter().find_map(|c| {
                let ws = self.workspace_of(c)?;
                let fc = is_scratch_window(self, c)?;
                (!self.get(ws).is_internal() && ws != focused_ws).then_some((c, fc))
            });
            if let Some((c, fc)) = elsewhere {
                self.move_con_to_workspace(fc, focused_ws, true, false, owner);
                let leaf = self.descend_focused(c);
                self.activate(leaf, owner);
                return true;
            }
        }

        if let Some(c) = con {
            if self.get(c).parent.is_none_or(|p| self.get(p).scratchpad == ScratchpadState::None) {
                return false;
            }
            if self.workspace_of(c) == Some(focused_ws) && is_scratch_window(self, c).is_some() {
                self.scratchpad_move(c, owner);
                return true;
            }
        }

        let fc = match con {
            Some(c) => match self.floating_con_of(c) {
                Some(fc) => fc,
                None => return false,
            },
            None => {
                let hidden = self.get(scratch).floating_nodes.iter().copied().find(|&f| &self.get(f).owner == owner);
                match hidden {
                    Some(fc) => fc,
                    None => return false,
                }
            }
        };
        let current = self.workspace_of(fc);
        self.move_con_to_workspace(fc, focused_ws, true, false, owner);
        if self.get(fc).scratchpad == ScratchpadState::Fresh {
            let output = self.output_of(fc).map(|o| self.output_rect(o)).unwrap_or_default();
            {
                let r = &mut self.get_mut(fc).rect;
                r.width = (output.width as f64 * 0.5) as i32;
                r.height = (output.height as f64 * 0.75) as i32;
            }
            self.floating_check_size(fc);
            let area = self.workspace_area(focused_ws);
            self.floating_center(fc, area);
        }
        if current != Some(focused_ws) {
            self.show_workspace(focused_ws, owner);
        }
        let leaf = self.descend_focused(fc);
        self.activate(leaf, owner);
        true
    }
}
