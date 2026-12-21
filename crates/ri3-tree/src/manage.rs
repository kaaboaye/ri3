//! New windows (i3's `manage_window`): placement, assignments, `for_window` rules, `no_focus`, and window
//! property changes.

use ri3_config::command::CommandList;
use ri3_config::config::AssignTarget;
use ri3_config::criteria::{self, Criteria};

use crate::commands::CommandOutcome;
use crate::con::*;
use crate::event::Event;
use crate::rect::Rect;
use crate::settings::PopupDuringFullscreen;
use crate::tree::Tree;

/// Window types that float by default, like in i3 (`_NET_WM_WINDOW_TYPE_DIALOG` etc.), plus the menu types
/// Xwayland may hand us as managed windows.
const FLOATING_TYPES: &[&str] =
    &["dialog", "utility", "toolbar", "splash", "notification", "menu", "dropdown_menu", "popup_menu"];

/// Decides whether a dock window goes in the top or bottom dock area (i3's `manage_window` / `handle_strut_partial_change`).
fn dock_side(reserved: ReservedEdges, y: i32, reference_rect: Rect) -> Dock {
    if reserved.top > 0 && reserved.bottom == 0 {
        Dock::Top
    } else if reserved.top == 0 && reserved.bottom > 0 {
        Dock::Bottom
    } else if y < reference_rect.y + reference_rect.height / 2 {
        Dock::Top
    } else {
        Dock::Bottom
    }
}

impl Tree {
    /// Places a new window like i3's `manage_window`: dock windows go into their output's top or bottom dock
    /// area (never focused, never floating, never matched by rules); normal windows go on the workspace an
    /// `assign` rule names (marking it urgent if that workspace is hidden), on the EWMH desktop it asks for, on
    /// its transient parent's workspace, in the focused empty container left by `open`, or next to the owner's
    /// focused container. `assign … output` rules then move it, dialogs (modal ones too), transient and
    /// fixed-size windows float, so does one that asks to be on all desktops (and sticks), `for_window` rules
    /// run (their effects are queued for [`Tree::take_effects`]), and it is focused if it opened on the owner's
    /// focused output and neither a fullscreen window nor `no_focus` prevent it. One that wants to be fullscreen
    /// replaces another one that is.
    pub fn manage(&mut self, mut info: WindowInfo) -> ConId {
        if info.is_dock || info.window_type.as_deref() == Some("dock") || info.dock != Dock::None {
            return self.manage_dock(info);
        }
        let wants_fullscreen = std::mem::take(&mut info.fullscreen);
        let fullscreen_output = info.fullscreen_output.take();
        let opens_unfocused = std::mem::take(&mut info.opens_unfocused);
        let (desktop, sticky, modal) = (info.desktop.take(), std::mem::take(&mut info.sticky), std::mem::take(&mut info.modal));
        let owner = info.owner.clone();
        let desktop_ws = desktop
            .filter(|&d| d != crate::ewmh::ALL_DESKTOPS && owner == Owner::User)
            .and_then(|d| self.ewmh_desktop(d));
        let focused = self.focused(&owner).or_else(|| {
            let o = self.outputs_of(&owner).first().copied()?;
            self.visible_workspace(o)
        });
        let Some(focused) = focused else { panic!("manage() without an output for {owner:?}") };

        let mut urgency_hint = info.urgent;
        let nc = if let Some(ws) = self.assigned_workspace(&info) {
            if !self.is_visible_workspace(ws) {
                urgency_hint = true;
            }
            let at = self.descend_tiling_focused(ws);
            let parent = if self.get(at).kind == ConKind::Workspace { at } else { self.get(at).parent.unwrap() };
            self.open_con_in(parent, Some(info.clone()))
        } else if let Some(ws) = desktop_ws {
            let at = self.descend_tiling_focused(ws);
            let parent = if self.get(at).kind == ConKind::Workspace { at } else { self.get(at).parent.unwrap() };
            self.open_con_in(parent, Some(info.clone()))
        } else if let Some(ws) = self.transient_parent_workspace(&info, focused) {
            let at = self.descend_tiling_focused(ws);
            let parent = self.parent_for_new_con(at);
            self.open_con_in(parent, Some(info.clone()))
        } else if self.get(focused).kind == ConKind::Con && self.accepts_window(focused) && !opens_unfocused {
            self.set_window_info(focused, Some(info.clone()));
            focused
        } else {
            let parent = self.parent_for_new_con(focused);
            self.open_con_in(parent, Some(info.clone()))
        };
        if let Some((w, h)) = info.requested_size.filter(|_| self.get(nc).geometry.width == 0) {
            let (x, y) = info.requested_pos.unwrap_or_default();
            self.get_mut(nc).geometry = Rect::new(x, y, w, h);
        }
        if let Some(output) = self.assigned_output(&info, nc) {
            self.move_con_to_output(nc, output, true, &owner);
        }

        let ws = self.workspace_of(nc).expect("new window outside a workspace");
        let mut fullscreen = self.fullscreen_covering(ws);
        if wants_fullscreen {
            // Not when it took the place of the fullscreen container itself (an empty one made fullscreen, also
            // globally): i3 keeps that as it is (`if (fs != nc)`, i3/src/manage.c:409).
            if fullscreen != Some(nc) {
                let output = fullscreen_output.and_then(|name| self.output_named(&name, &owner));
                if let Some(output) = output.filter(|&o| self.output_of(nc) != Some(o)) {
                    self.move_con_to_output(nc, output, false, &owner);
                }
                self.enable_fullscreen(nc, FullscreenMode::Output, &owner);
            }
            self.set_app_fullscreen(nc, AppFullscreen::Asked);
            fullscreen = None;
        }
        let mut set_focus = false;
        match fullscreen {
            None => {
                // Re-read the live focused output: if `nc` swallowed `focused` (an empty `open` container) and
                // `assigned_output` moved it to another output, `self.focused(&owner)` stayed on the old output.
                let focused_output = self.focused(&owner).and_then(|f| self.output_of(f));
                set_focus = self.is_visible_workspace(ws) && focused_output == self.output_of(ws);
            }
            Some(_) if opens_unfocused => {}
            Some(_) => {
                // Behind the fullscreen container in the focus stack, so it gets focus when that one leaves
                // fullscreen.
                let parent = self.get(nc).parent.unwrap();
                let focus = &mut self.get_mut(parent).focus;
                if focus.first() != Some(&nc) {
                    focus.retain(|&c| c != nc);
                    focus.insert(1.min(focus.len()), nc);
                }
            }
        }

        let fixed_size =
            matches!((info.min_size, info.max_size), (Some(min), Some(max)) if min == max && min.0 > 0 && min.1 > 0);
        let mut want_floating =
            info.window_type.as_deref().is_some_and(|t| FLOATING_TYPES.contains(&t)) || fixed_size || modal;
        self.get_mut(nc).sticky |= sticky;
        // Not after a restart, when windows in the scratchpad say so too.
        if desktop == Some(crate::ewmh::ALL_DESKTOPS) && !self.get(ws).is_internal() {
            self.get_mut(nc).sticky = true;
            want_floating = true;
        }
        // i3 floats every window with WM_TRANSIENT_FOR, whether it knows the other one or not (i3/src/manage.c:492).
        if info.transient_for.is_some() || info.transient {
            want_floating = true;
            match (self.settings.popup_during_fullscreen, fullscreen) {
                (PopupDuringFullscreen::LeaveFullscreen, Some(fs)) => self.disable_fullscreen(fs),
                (PopupDuringFullscreen::Smart, Some(fs)) => {
                    if let Some(fs_window) = self.get(fs).window.as_ref().and_then(|w| w.id) {
                        set_focus = self.is_transient_for(nc, fs_window);
                    }
                }
                _ => {}
            }
        }
        if self.settings.popup_during_fullscreen == PopupDuringFullscreen::All && want_floating && fullscreen.is_some()
        {
            set_focus = true;
        }
        if want_floating && self.floating_enable(nc, true, &owner) {
            self.get_mut(nc).floating = FloatingState::AutoOn;
            if let Some(fc) = self.floating_con_of(nc) {
                self.floating_fit_output(fc, ws);
            }
        }
        if self.get(nc).border_width == -1 {
            self.get_mut(nc).border_width = if want_floating {
                self.settings.default_floating_border_width
            } else {
                self.settings.default_border_width
            };
        }

        self.run_for_window(nc);

        // `for_window` may have moved it to a hidden workspace, the scratchpad, or behind a fullscreen
        // window (in i3, `render_con` then leaves `nc->mapped = false` so `manage_window` skips `con_activate`).
        let ws = self.workspace_of(nc);
        let covered = |w| {
            self.fullscreen_covering(w).is_some_and(|fs| {
                fs != nc
                    && !self.has_ancestor(nc, fs)
                    && self.floating_con_of(nc).is_none_or(|fc| self.fullscreen_blocks_floating(Some(fs), fc))
            })
        };
        if ws.is_none_or(|w| !self.is_visible_workspace(w) || self.get(w).is_internal() || covered(w)) {
            set_focus = false;
        }
        set_focus &= !opens_unfocused;
        self.push_event(Event::window("new", nc));
        if set_focus && self.no_focus_matches(nc) && ws.is_some_and(|w| self.windows_below(w).len() != 1) {
            set_focus = false;
        }
        if set_focus {
            self.activate(nc, &owner);
        }
        self.set_urgent(nc, urgency_hint);
        let focused = self.focused(&owner);
        self.push_sticky_windows(focused, &owner);
        self.announce_focus();
        nc
    }

    /// Applies saved placement from `xdg-session-management-v1` to a newly managed window before its initial configure.
    /// `workspace` and `output` are provided when restoring a recovered or session-restored app; newly launched apps
    /// stay on the active workspace while still restoring floating geometry and fullscreen state.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_session_placement(
        &mut self,
        con: ConId,
        workspace: Option<&str>,
        output: Option<&str>,
        floating: bool,
        floating_rect: Option<Rect>,
        sticky: bool,
        fullscreen: bool,
        owner: &Owner,
    ) {
        if !self.exists(con) {
            return;
        }
        if let Some(ws_name) = workspace {
            // Only honor the saved output when creating the workspace anew; never relocate an existing
            // workspace (which may already hold other user windows on another output).
            let target_ws = if let Some(existing) = self.workspace_named(owner, ws_name) {
                existing
            } else if let Some(out_name) = output
                && let Some(out_con) = self.output_named(out_name, owner)
            {
                self.create_workspace(ws_name, out_con)
            } else {
                self.get_or_create_workspace(ws_name, owner)
            };
            if self.workspace_of(con) != Some(target_ws) {
                self.move_con_to_workspace(con, target_ws, false, false, owner);
            }
        }
        if floating {
            if !self.is_floating(con) {
                self.floating_enable(con, false, owner);
            }
            if let Some(rect) = floating_rect
                && let Some(fc) = self.floating_con_of(con)
            {
                self.floating_resize(fc, rect.width, rect.height);
                if self.output_containing_rect(rect, owner).is_some() {
                    let r = &mut self.get_mut(fc).rect;
                    r.x = rect.x;
                    r.y = rect.y;
                    self.floating_decided(fc, false);
                }
            }
            if sticky {
                self.get_mut(con).sticky = true;
            }
        }
        if fullscreen {
            self.enable_fullscreen(con, FullscreenMode::Output, owner);
            self.set_app_fullscreen(con, AppFullscreen::Asked);
        }
        self.announce_focus();
    }

    /// The workspace of the window this one is transient for, if that belongs to the same owner and is not
    /// the focused workspace already (dialogs open next to their parent window).
    fn transient_parent_workspace(&self, info: &WindowInfo, focused: ConId) -> Option<ConId> {
        let ws = info
            .transient_for
            .and_then(|t| self.find_window(t))
            .and_then(|c| self.workspace_of(c))
            .filter(|&ws| self.get(ws).owner == info.owner)?;
        // A dialog of a window in the scratchpad opens where the user is, as in i3: there nobody would see it.
        (Some(ws) != self.workspace_of(focused) && !self.get(ws).is_internal()).then_some(ws)
    }

    /// The workspace of the first matching `assign` rule that names a workspace (i3 checks name assignments
    /// before number assignments), created if needed.
    fn assigned_workspace(&mut self, info: &WindowInfo) -> Option<ConId> {
        let owner = &info.owner;
        let rules = &self.settings.assign;
        let by_name = rules.iter().find(|a| {
            matches!(a.target, AssignTarget::Workspace(_)) && self.rule_matches(&a.criteria, info, None, owner)
        });
        let rule = by_name.or_else(|| {
            rules.iter().find(|a| {
                matches!(a.target, AssignTarget::WorkspaceNumber { .. })
                    && self.rule_matches(&a.criteria, info, None, owner)
            })
        })?;
        Some(match rule.target.clone() {
            AssignTarget::Workspace(name) => self.get_or_create_workspace(&name, owner),
            AssignTarget::WorkspaceNumber { number, name } => match self.workspace_numbered(owner, number as i32) {
                Some(ws) => ws,
                None => self.get_or_create_workspace(&name, owner),
            },
            AssignTarget::Output(_) => unreachable!("filtered above"),
        })
    }

    /// The output of the first matching `assign … output` rule, resolved relative to the window's output.
    fn assigned_output(&self, info: &WindowInfo, con: ConId) -> Option<ConId> {
        let name = self.settings.assign.iter().find_map(|a| match &a.target {
            AssignTarget::Output(name) if self.rule_matches(&a.criteria, info, None, &info.owner) => Some(name),
            _ => None,
        })?;
        self.output_from_string(self.output_of(con)?, name, &info.owner)
    }

    fn no_focus_matches(&self, con: ConId) -> bool {
        let c = self.get(con);
        let Some(window) = &c.window else { return false };
        self.settings.no_focus.iter().any(|criteria| self.rule_matches(criteria, window, Some(con), &c.owner))
    }

    /// Runs the `for_window` rules matching the window in `con` that did not run for it yet (i3's
    /// `run_assignments`), as its owner, with the first command of each rule applying to the window
    /// (`[con_id=…] <command>`). Effects stay queued: for [`Tree::take_effects`], or for the command that
    /// triggered the rules.
    pub(crate) fn run_for_window(&mut self, con: ConId) {
        let rules = self.settings.for_window.clone();
        for (criteria, command) in rules {
            if !self.exists(con) {
                return;
            }
            let c = self.get(con);
            let Some(window) = &c.window else { return };
            let owner = c.owner.clone();
            let rule = (criteria, command);
            if c.ran_for_window.contains(&rule) || !self.rule_matches(&rule.0, window, Some(con), &owner) {
                continue;
            }
            let mut list = CommandList::parse(&rule.1);
            if let Some(first) = list.groups.first_mut() {
                first.criteria = Some(Criteria { con_id: Some(criteria::ConId::Id(con.0)), ..Criteria::default() });
            }
            self.get_mut(con).ran_for_window.push(rule);
            self.execute(&list, &owner, &mut CommandOutcome::default());
        }
    }

    /// Counts the `for_window` rules that match a window now as done: it went through them before ri3 restarted.
    pub(crate) fn skip_matching_rules(&mut self, con: ConId) {
        let Some(window) = self.get(con).window.clone() else { return };
        let owner = self.get(con).owner.clone();
        let rules = self.settings.for_window.clone();
        let matching = rules.into_iter().filter(|rule| self.rule_matches(&rule.0, &window, Some(con), &owner)).collect();
        self.get_mut(con).ran_for_window = matching;
    }

    /// The parent a new container goes into when opened at `focused` (i3's `tree_open_con` without a
    /// parent): the workspace if `focused` is one, else `focused`'s parent; for floating containers the
    /// workspace's focused tiling spot.
    pub(crate) fn parent_for_new_con(&self, focused: ConId) -> ConId {
        let mut parent = if self.get(focused).kind == ConKind::Workspace {
            focused
        } else {
            self.get(focused).parent.expect("focused container without parent")
        };
        if self.get(parent).kind == ConKind::FloatingCon {
            let ws = self.workspace_of(parent).unwrap();
            parent = self.descend_tiling_focused(ws);
            if self.get(parent).kind != ConKind::Workspace {
                parent = self.get(parent).parent.unwrap();
            }
        }
        parent
    }

    /// A new split-h container in `parent`, holding `window` if given (i3's `tree_open_con` with a parent).
    /// Windows attached to a workspace with a `workspace_layout` get a stacked/tabbed container around them.
    pub(crate) fn open_con_in(&mut self, parent: ConId, window: Option<WindowInfo>) -> ConId {
        let nc = self.new_con(ConKind::Con);
        let owner = window.as_ref().map_or_else(|| self.get(parent).owner.clone(), |w| w.owner.clone());
        {
            let c = self.get_mut(nc);
            c.layout = Layout::SplitH;
            c.owner = owner;
        }
        self.set_window_info(nc, window);
        self.attach(nc, parent, false);
        let actual_parent = self.get(nc).parent.unwrap();
        if self.get(actual_parent).kind != ConKind::Dockarea {
            self.fix_percent(actual_parent);
        }
        nc
    }

    /// Places an X11 dock window (`_NET_WM_WINDOW_TYPE_DOCK`) into its output's top or bottom dock area,
    /// matching i3's `manage_window`: never focused, never floating, never matched by criteria or rules.
    fn manage_dock(&mut self, mut info: WindowInfo) -> ConId {
        let owner = info.owner.clone();
        let urgency_hint = info.urgent;
        let (gx, gy) = info.requested_pos.unwrap_or((0, 0));
        let (gw, gh) = info.requested_size.unwrap_or((0, 0));
        let containing = self.output_containing(gx, gy, &owner);
        let Some(output) = containing.or_else(|| self.outputs_of(&owner).first().copied()) else {
            panic!("manage() without an output for {owner:?}");
        };
        let root_rect = self.get(self.root).rect;
        let reference_rect = if containing.is_some() || root_rect.height == 0 {
            self.get(output).rect
        } else {
            root_rect
        };
        let dock = dock_side(info.reserved, gy, reference_rect);
        info.dock = dock;
        info.fullscreen = false;
        info.fullscreen_output = None;
        info.opens_unfocused = false;
        info.desktop = None;
        info.sticky = false;
        info.modal = false;

        let dockarea = self.output_dockarea(output, dock).expect("output without dockarea");
        let nc = self.open_con_in(dockarea, Some(info));
        self.get_mut(nc).geometry = Rect::new(gx, gy, gw, gh);
        if self.get(nc).border_width == -1 {
            self.get_mut(nc).border_width = self.settings.default_border_width;
        }
        self.push_event(Event::window("new", nc));
        self.set_urgent(nc, urgency_hint);
        self.announce_focus();
        nc
    }

    /// Updates a dock client's `_NET_WM_STRUT_PARTIAL` reserved edges and moves it between its output's top and bottom
    /// dock areas if its side changed (i3's `handle_strut_partial_change`). Returns whether anything changed.
    pub fn update_dock_strut(&mut self, con: ConId, reserved: ReservedEdges) -> bool {
        if !self.is_dock(con) {
            return false;
        }
        let mut changed = false;
        if let Some(window) = self.get_mut(con).window.as_mut()
            && window.reserved != reserved
        {
            window.reserved = reserved;
            changed = true;
        }
        let Some(output) = self.output_of(con) else { return changed };
        let y = self.get(con).geometry.y;
        let side = dock_side(reserved, y, self.get(output).rect);
        if let Some(window) = self.get_mut(con).window.as_mut()
            && window.dock != side
        {
            window.dock = side;
            changed = true;
        }
        if let Some(dockarea) = self.output_dockarea(output, side)
            && self.get(con).parent != Some(dockarea)
        {
            self.detach(con);
            self.attach(con, dockarea, true);
            changed = true;
        }
        changed
    }

    /// Handles a dock client's ConfigureRequest: may change its height and move it to another output's matching
    /// dock area (i3's `handle_configure_request`). Returns whether anything changed.
    pub fn reconfigure_dock(&mut self, con: ConId, x: Option<i32>, y: Option<i32>, height: Option<i32>) -> bool {
        if !self.is_dock(con) {
            return false;
        }
        let mut changed = false;
        if let Some(h) = height
            && h > 0
            && self.get(con).geometry.height != h
        {
            self.get_mut(con).geometry.height = h;
            changed = true;
        }
        if x.is_some() || y.is_some() {
            let geom = self.get(con).geometry;
            let (nx, ny) = (x.unwrap_or(geom.x), y.unwrap_or(geom.y));
            let owner = self.get(con).owner.clone();
            let current_output = self.output_of(con);
            if let Some(target) = self.output_containing(nx, ny, &owner)
                && Some(target) != current_output
            {
                let side = self.get(con).window.as_ref().map_or(Dock::Top, |w| w.dock);
                let side = if side == Dock::None { Dock::Top } else { side };
                if let Some(dockarea) = self.output_dockarea(target, side) {
                    self.detach(con);
                    self.attach(con, dockarea, true);
                    self.get_mut(con).displaced = None;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Creates an empty container next to `focused` (i3's `tree_open_con` with no explicit parent).
    pub fn open_con(&mut self, focused: ConId) -> ConId {
        let parent = self.parent_for_new_con(focused);
        self.open_con_in(parent, None)
    }

    /// Whether a window can go into `con` (i3's `con_accepts_window`): an empty, non-split container.
    fn accepts_window(&self, con: ConId) -> bool {
        let c = self.get(con);
        c.kind != ConKind::Workspace && !c.is_split() && c.window.is_none()
    }

    /// Updates a window's properties. A title change emits a `title` event, an urgency change updates the
    /// urgency flags, and `for_window` rules that did not match before may do so now (i3's `remanage_window`):
    /// apps often set their title only after the window opened.
    pub fn update_window(&mut self, con: ConId, update: impl FnOnce(&mut WindowInfo)) {
        let Some(window) = self.get_mut(con).window.as_mut() else { return };
        let old = window.clone();
        update(window);
        let new = window.clone();
        if old.id != new.id {
            if let Some(old_id) = old.id {
                self.window_index.remove(&old_id);
            }
            if let Some(new_id) = new.id {
                self.window_index.insert(new_id, con);
            }
        }
        if new.urgent != old.urgent {
            self.set_urgent(con, new.urgent);
        }
        let changed = new.title != old.title
            || new.class != old.class
            || new.instance != old.instance
            || new.window_role != old.window_role
            || new.window_type != old.window_type
            || new.machine != old.machine
            || new.urgent != old.urgent;
        if changed {
            self.run_for_window(con);
        }
        if new.title != old.title && self.exists(con) {
            self.push_event(Event::window("title", con));
        }
    }

    /// Re-runs any newly matching `for_window` rules for `con` (i3's `remanage_window`), e.g. when an X11
    /// window updates `WM_HINTS` or another property after a config reload even if the value did not change.
    pub fn remanage_window(&mut self, con: ConId) {
        self.run_for_window(con);
    }
}
