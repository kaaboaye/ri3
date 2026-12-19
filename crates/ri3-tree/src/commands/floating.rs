//! Window state commands: `floating`, `sticky`, `fullscreen`, and positioning floating windows with
//! `move position|center|mouse` (i3's `cmd_floating`, `cmd_sticky`, `cmd_fullscreen`,
//! `cmd_move_window_to_*`, `con_enable_fullscreen`, `con_disable_fullscreen`).

use ri3_config::command::{ToggleAction, Unit};

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::event::Event;
use crate::rect::Rect;
use crate::tree::Tree;

impl Tree {
    /// `floating enable|disable|toggle`; `for_window` rules run again afterwards (`[floating]` may match now).
    pub(super) fn cmd_floating(&mut self, ctx: &Ctx, action: ToggleAction, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            match action {
                ToggleAction::Toggle => self.toggle_floating(con, false, ctx.owner),
                ToggleAction::Enable => {
                    self.floating_enable(con, false, ctx.owner);
                }
                ToggleAction::Disable => {
                    self.floating_disable(con, ctx.owner);
                }
            }
            if self.exists(con) {
                self.run_for_window(con);
            }
        }
        out.ok();
    }

    /// `sticky enable|disable|toggle`: sticky floating windows follow the visible workspace of their output.
    pub(super) fn cmd_sticky(&mut self, ctx: &Ctx, action: ToggleAction, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) || self.get(con).window.is_none() {
                continue;
            }
            let c = self.get_mut(con);
            c.sticky = match action {
                ToggleAction::Enable => true,
                ToggleAction::Disable => false,
                ToggleAction::Toggle => !c.sticky,
            };
        }
        // A window made sticky on a hidden workspace comes to the visible one right away.
        let focused = self.focused(ctx.owner);
        self.push_sticky_windows(focused, ctx.owner);
        out.ok();
    }

    /// `fullscreen [enable|disable|toggle] [global]`. Agents cannot cover the user's outputs, so their
    /// `global` fullscreen is per output.
    pub(super) fn cmd_fullscreen(&mut self, ctx: &Ctx, action: ToggleAction, global: bool, out: &mut CommandOutcome) {
        let mode = if global && ctx.owner == &Owner::User { FullscreenMode::Global } else { FullscreenMode::Output };
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            if !self.exists(con) || self.get(con).kind == ConKind::Workspace {
                continue;
            }
            match action {
                ToggleAction::Toggle if self.get(con).fullscreen == FullscreenMode::None => {
                    self.enable_fullscreen(con, mode, ctx.owner)
                }
                ToggleAction::Toggle | ToggleAction::Disable => self.disable_fullscreen(con),
                ToggleAction::Enable => self.enable_fullscreen(con, mode, ctx.owner),
            }
        }
        out.ok();
    }

    /// i3's `con_enable_fullscreen`: ends any fullscreen container it would conflict with, focuses `con`
    /// (switching to its workspace for global fullscreen only) and sets the mode.
    pub(crate) fn enable_fullscreen(&mut self, con: ConId, mode: FullscreenMode, owner: &Owner) {
        if self.get(con).kind == ConKind::Workspace || self.get(con).fullscreen == mode {
            return;
        }
        let Some(con_ws) = self.workspace_of(con) else { return };
        let conflicting = self
            .fullscreen_con(self.root, FullscreenMode::Global)
            .or_else(|| self.fullscreen_con(con_ws, FullscreenMode::Output));
        if let Some(fs) = conflicting {
            self.disable_fullscreen(fs);
        }
        let old_focused = self.focused(owner);
        let current_ws = old_focused.and_then(|f| self.workspace_of(f));
        if mode == FullscreenMode::Global && current_ws != Some(con_ws) {
            self.show_workspace(con_ws, owner);
        }
        self.activate(con, owner);
        self.show_workspace_next(con_ws);
        if let Some(old) = old_focused.filter(|_| mode != FullscreenMode::Global && current_ws != Some(con_ws)) {
            self.activate(old, owner);
        }
        self.set_fullscreen_mode(con, mode);
    }

    /// i3's `con_disable_fullscreen`.
    pub(crate) fn disable_fullscreen(&mut self, con: ConId) {
        if self.get(con).kind == ConKind::Workspace || self.get(con).fullscreen == FullscreenMode::None {
            return;
        }
        self.set_fullscreen_mode(con, FullscreenMode::None);
    }

    /// Its window has not asked for the new mode (see [`AppFullscreen`]).
    fn set_fullscreen_mode(&mut self, con: ConId, mode: FullscreenMode) {
        let c = self.get_mut(con);
        c.fullscreen = mode;
        c.app_fullscreen = AppFullscreen::No;
        self.push_event(Event::window("fullscreen_mode", con));
    }

    /// What [`Con::app_fullscreen`] of `con` becomes when its window asks for fullscreen, asked before the
    /// container is made fullscreen for it: whether a command had made it fullscreen before.
    ///
    /// [`Con::app_fullscreen`]: crate::con::Con::app_fullscreen
    pub fn app_fullscreen_asked(&self, con: ConId) -> AppFullscreen {
        match (self.get(con).fullscreen, self.get(con).app_fullscreen) {
            (FullscreenMode::None, _) => AppFullscreen::Asked,
            (_, AppFullscreen::No) => AppFullscreen::AskedInCommand,
            (_, asked) => asked,
        }
    }

    /// Remembers whether the window of `con` asked for the fullscreen it is in. Nothing if it is not fullscreen.
    pub fn set_app_fullscreen(&mut self, con: ConId, app: AppFullscreen) {
        if self.get(con).fullscreen != FullscreenMode::None {
            self.get_mut(con).app_fullscreen = app;
        }
    }

    /// `move [absolute] position <x> [px|ppt] <y> [px|ppt]`: ppt are relative to the window's output.
    pub(super) fn cmd_move_window_to_position(
        &mut self,
        ctx: &Ctx,
        (x, x_unit): (i64, Unit),
        (y, y_unit): (i64, Unit),
        out: &mut CommandOutcome,
    ) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let mut has_error = false;
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            if !self.get(con).floating.is_on() {
                if !has_error {
                    out.error("Cannot change position of a window/container because it is not floating.");
                    has_error = true;
                }
                continue;
            }
            let fc = self.get(con).parent.unwrap();
            let output = self.output_of(con).map(|o| self.output_rect(o)).unwrap_or_default();
            let position = |value: i64, unit: Unit, size: i32| match unit {
                Unit::Ppt => (size as f64 * (value as f64 / 100.0)) as i32,
                Unit::Px => value as i32,
            };
            let mut rect = self.get(fc).rect;
            rect.x = position(x, x_unit, output.width);
            rect.y = position(y, y_unit, output.height);
            if !self.floating_reposition_now(fc, rect, ctx.owner) {
                out.error("Cannot move window/container out of bounds.");
                has_error = true;
            }
        }
        if !has_error {
            out.ok();
        }
    }

    /// `move [absolute] position center`: centers on the workspace, or across all of the owner's outputs
    /// with `absolute`.
    pub(super) fn cmd_move_window_to_center(&mut self, ctx: &Ctx, absolute: bool, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        let mut has_error = false;
        for con in targets {
            if !self.exists(con) {
                continue;
            }
            let Some(fc) = self.floating_con_of(con) else {
                if !has_error {
                    out.error("Cannot change position of a window/container because it is not floating.");
                    has_error = true;
                }
                continue;
            };
            if absolute {
                let all = self.outputs_of(ctx.owner).into_iter().map(|o| self.get(o).rect).reduce(bounding_box);
                self.floating_center(fc, all.unwrap_or_default());
                self.floating_maybe_reassign_ws(fc, ctx.owner);
            } else if let Some(ws) = self.workspace_of(fc) {
                let area = self.workspace_area(ws);
                self.floating_center(fc, area);
            }
        }
        if !has_error {
            out.ok();
        }
    }

    /// `move position mouse`: centers floating windows on the owner's pointer, kept inside its output.
    pub(super) fn cmd_move_window_to_mouse(&mut self, ctx: &Ctx, out: &mut CommandOutcome) {
        let Some(targets) = self.targets(ctx, out) else { return };
        for con in targets {
            let Some(fc) = self.exists(con).then(|| self.floating_con_of(con)).flatten() else { continue };
            let Some((px, py)) = self.pointer_position(ctx.owner) else { continue };
            let Some(output) = self.output_containing(px, py, ctx.owner) else { continue };
            let o = self.get(output).rect;
            let r = self.get(fc).rect;
            let mut x = (px - r.width / 2).max(o.x);
            let mut y = (py - r.height / 2).max(o.y);
            if x + r.width > o.x + o.width {
                x = o.x + o.width - r.width;
            }
            if y + r.height > o.y + o.height {
                y = o.y + o.height - r.height;
            }
            self.floating_reposition_now(fc, Rect::new(x, y, r.width, r.height), ctx.owner);
        }
        out.ok();
    }
}

/// The smallest rectangle containing both.
fn bounding_box(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(x, y, (a.x + a.width).max(b.x + b.width) - x, (a.y + a.height).max(b.y + b.height) - y)
}
