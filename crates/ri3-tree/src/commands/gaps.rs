//! `gaps inner|outer|horizontal|vertical|top|right|bottom|left current|all set|plus|minus|toggle <px>`
//! (i3's `cmd_gaps` and `gaps_update`). Workspace gaps are stored relative to the global ones.
//!
//! For the user, `all` changes the global value (which all workspaces add to) and resets the user's
//! workspaces, like i3. Agents must not change the user's gaps, so their `all` sets (or shifts) each of
//! their own workspaces instead.

use ri3_config::command::{GapsMode, GapsScope};
use ri3_config::config::GapsKind;

use super::{CommandOutcome, Ctx};
use crate::con::*;
use crate::tree::Tree;

/// One side of [`Gaps`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Inner,
    Top,
    Right,
    Bottom,
    Left,
}

impl Side {
    fn of(self, gaps: &mut Gaps) -> &mut i32 {
        match self {
            Side::Inner => &mut gaps.inner,
            Side::Top => &mut gaps.top,
            Side::Right => &mut gaps.right,
            Side::Bottom => &mut gaps.bottom,
            Side::Left => &mut gaps.left,
        }
    }
}

const OUTER: [Side; 4] = [Side::Top, Side::Bottom, Side::Right, Side::Left];

impl Tree {
    pub(super) fn cmd_gaps(
        &mut self,
        ctx: &Ctx,
        kind: GapsKind,
        scope: GapsScope,
        mode: GapsMode,
        pixels: i32,
        out: &mut CommandOutcome,
    ) {
        let Some(focused) = self.focused_or_error(ctx, out) else { return };
        let Some(ws) = self.workspace_of(focused) else { return out.error("Not on a workspace") };
        let sides: &[Side] = match kind {
            GapsKind::Inner => &[Side::Inner],
            GapsKind::Outer => &OUTER,
            GapsKind::Vertical => &[Side::Top, Side::Bottom],
            GapsKind::Horizontal => &[Side::Right, Side::Left],
            GapsKind::Top => &[Side::Top],
            GapsKind::Right => &[Side::Right],
            GapsKind::Bottom => &[Side::Bottom],
            GapsKind::Left => &[Side::Left],
        };
        for &side in sides {
            self.gaps_update(side, ws, scope, mode, pixels, ctx.owner);
        }
        if kind == GapsKind::Inner {
            // Re-apply the outer minimums, which depend on the inner gaps.
            for side in OUTER {
                self.gaps_update(side, ws, GapsScope::All, GapsMode::Plus, 0, ctx.owner);
            }
        }
        out.ok();
    }

    /// i3's `gaps_update` for one side. Outer gaps may be negative down to minus the inner gaps (they can
    /// compensate them).
    fn gaps_update(&mut self, side: Side, ws: ConId, scope: GapsScope, mode: GapsMode, pixels: i32, owner: &Owner) {
        let global = *side.of(&mut self.settings.gaps);
        let ws_value = *side.of(&mut self.get_mut(ws).gaps);
        let mut value = global + if scope == GapsScope::Current { ws_value } else { 0 };
        let reset = matches!(mode, GapsMode::Set | GapsMode::Toggle);
        value = match mode {
            GapsMode::Plus => value + pixels,
            GapsMode::Minus => value - pixels,
            GapsMode::Set => pixels,
            GapsMode::Toggle => {
                if value == 0 {
                    pixels
                } else {
                    0
                }
            }
        };
        let is_outer = side != Side::Inner;
        let global_inner = self.settings.gaps.inner;
        let min = match (is_outer, scope) {
            (false, _) => 0,
            (true, GapsScope::All) => -global_inner,
            (true, GapsScope::Current) => -global_inner - self.get(ws).gaps.inner,
        };
        let value = value.max(min);

        match scope {
            GapsScope::Current => *side.of(&mut self.get_mut(ws).gaps) = value - global,
            GapsScope::All if owner == &Owner::User => {
                let max_compensate = if is_outer { global_inner } else { 0 };
                for w in self.user_workspaces_with_scratch() {
                    let g = side.of(&mut self.get_mut(w).gaps);
                    if reset {
                        *g = 0;
                    } else if *g + value + max_compensate < 0 {
                        *g = -value - max_compensate;
                    }
                }
                *side.of(&mut self.settings.gaps) = value;
                self.layout_dirty = true;
            }
            GapsScope::All => {
                // Like a change of the global value: set or shift every workspace of the agent.
                let workspaces: Vec<ConId> =
                    self.workspaces().into_iter().filter(|&w| &self.get(w).owner == owner).collect();
                for w in workspaces {
                    let ws_min = if is_outer { -global_inner - self.get(w).gaps.inner } else { 0 };
                    let g = side.of(&mut self.get_mut(w).gaps);
                    let shifted = if reset { value - global } else { *g + value - global };
                    *g = shifted.max(ws_min - global);
                }
            }
        }
    }

    fn user_workspaces_with_scratch(&self) -> Vec<ConId> {
        let mut workspaces: Vec<ConId> =
            self.workspaces().into_iter().filter(|&w| self.get(w).owner == Owner::User).collect();
        workspaces.push(self.scratch_workspace);
        workspaces
    }
}
