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

impl Tree {
    /// Places a new window like i3's `manage_window`: on the workspace an `assign` rule names (marking it
    /// urgent if that workspace is hidden), on the EWMH desktop it asks for, on its transient parent's workspace, in
    /// the focused empty container left by `open`, or next to the owner's focused container. `assign … output`
    /// rules then move it, dialogs (modal ones too), transient and fixed-size windows float, so does one that asks
    /// to be on all desktops (and sticks), `for_window` rules run (their effects are queued for
    /// [`Tree::take_effects`]), and it is focused if it opened on the owner's focused output and neither a
    /// fullscreen window nor `no_focus` prevent it. One that wants to be fullscreen replaces another one that is.
    pub fn manage(&mut self, mut info: WindowInfo) -> ConId {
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
            self.get_mut(focused).window = Some(info.clone());
            focused
        } else {
            let parent = self.parent_for_new_con(focused);
            self.open_con_in(parent, Some(info.clone()))
        };
        if let Some((w, h)) = info.requested_size.filter(|_| self.get(nc).geometry.width == 0) {
            self.get_mut(nc).geometry = Rect::new(0, 0, w, h);
        }
        if let Some(output) = self.assigned_output(&info, nc) {
            self.move_con_to_output(nc, output, true, &owner);
        }

        let ws = self.workspace_of(nc).expect("new window outside a workspace");
        let mut fullscreen = self.fullscreen_covering(ws);
        if wants_fullscreen {
            let output = fullscreen_output.and_then(|name| self.output_named(&name, &owner));
            if let Some(output) = output.filter(|&o| self.output_of(nc) != Some(o)) {
                self.move_con_to_output(nc, output, false, &owner);
            }
            self.enable_fullscreen(nc, FullscreenMode::Output, &owner);
            self.set_app_fullscreen(nc, AppFullscreen::Asked);
            fullscreen = None;
        }
        let mut set_focus = false;
        match fullscreen {
            None => {
                set_focus = self.is_visible_workspace(ws) && self.output_of(focused) == self.output_of(ws);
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
        if info.transient_for.is_some() {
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
        }
        if self.get(nc).border_width == -1 {
            self.get_mut(nc).border_width = if want_floating {
                self.settings.default_floating_border_width
            } else {
                self.settings.default_border_width
            };
        }

        self.run_for_window(nc);

        // `for_window` may have moved it to a hidden workspace: never focus there.
        let ws = self.workspace_of(nc);
        if ws.is_none_or(|w| !self.is_visible_workspace(w)) {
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
        self.announce_focus();
        nc
    }

    /// The workspace of the window this one is transient for, if that belongs to the same owner and is not
    /// the focused workspace already (dialogs open next to their parent window).
    fn transient_parent_workspace(&self, info: &WindowInfo, focused: ConId) -> Option<ConId> {
        let ws = info
            .transient_for
            .and_then(|t| self.find_window(t))
            .and_then(|c| self.workspace_of(c))
            .filter(|&ws| self.get(ws).owner == info.owner)?;
        (Some(ws) != self.workspace_of(focused)).then_some(ws)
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
            c.window = window;
        }
        self.attach(nc, parent, false);
        let actual_parent = self.get(nc).parent.unwrap();
        self.fix_percent(actual_parent);
        nc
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
    /// urgency flags, and a class, instance or type change runs `for_window` rules again (like i3's
    /// re-management on `WM_CLASS` changes).
    pub fn update_window(&mut self, con: ConId, update: impl FnOnce(&mut WindowInfo)) {
        let Some(window) = self.get_mut(con).window.as_mut() else { return };
        let old = window.clone();
        update(window);
        let new = window.clone();
        if new.title != old.title {
            self.push_event(Event::window("title", con));
        }
        if new.urgent != old.urgent {
            self.set_urgent(con, new.urgent);
        }
        if (new.class, new.instance, new.window_type) != (old.class, old.instance, old.window_type) {
            self.run_for_window(con);
        }
    }
}
