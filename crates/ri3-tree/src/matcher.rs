//! Matching `[…]` criteria against windows and containers, like i3's `match_matches_window` (window
//! properties) and `cmd_criteria_match_windows` (which containers a command applies to).
//!
//! Patterns are compiled with the `regex` crate. i3 uses PCRE2; the common syntax is the same, but PCRE-only
//! features (look-around, backreferences, possessive quantifiers) do not compile. i3 silently drops a
//! criterion whose regex is invalid, which would widen the match; ri3 refuses such criteria instead: commands
//! fail with an `Invalid match` error and `for_window`/`assign`/`no_focus` rules never match.

use regex::Regex;
use ri3_config::criteria::{self, Criteria, DockMatch, Pattern, Urgency, WindowMode, WindowType};

use crate::con::*;
use crate::tree::Tree;

/// A compiled regex with zero-allocation fast paths for plain literal patterns (and anchored literals),
/// which cover almost all criteria such as `[con_mark=it]` or `[class="^foot$"]`.
enum CompiledRegex<'a> {
    Contains(&'a str),
    Exact(&'a str),
    Prefix(&'a str),
    Suffix(&'a str),
    Regex(Regex),
}

fn is_plain_literal(s: &str) -> bool {
    !s.bytes().any(|b| matches!(b, b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{' | b'}' | b'^' | b'$'))
}

impl<'a> CompiledRegex<'a> {
    fn compile(source: &'a str) -> Result<CompiledRegex<'a>, String> {
        if is_plain_literal(source) {
            return Ok(CompiledRegex::Contains(source));
        }
        if let Some(inner) = source.strip_prefix('^').and_then(|s| s.strip_suffix('$'))
            && is_plain_literal(inner)
        {
            return Ok(CompiledRegex::Exact(inner));
        }
        if let Some(inner) = source.strip_prefix('^')
            && is_plain_literal(inner)
        {
            return Ok(CompiledRegex::Prefix(inner));
        }
        if let Some(inner) = source.strip_suffix('$')
            && is_plain_literal(inner)
        {
            return Ok(CompiledRegex::Suffix(inner));
        }
        compile_regex(source).map(CompiledRegex::Regex)
    }

    fn is_match(&self, value: &str) -> bool {
        match self {
            CompiledRegex::Contains(s) => value.contains(s),
            CompiledRegex::Exact(s) => value == *s,
            CompiledRegex::Prefix(s) => value.starts_with(s),
            CompiledRegex::Suffix(s) => value.ends_with(s),
            CompiledRegex::Regex(regex) => regex.is_match(value),
        }
    }
}

/// A property pattern ready for matching.
enum CompiledPattern<'a> {
    Regex(CompiledRegex<'a>),
    /// `__focused__`: the property equals the focused window's. If it does not, i3 still tries the literal
    /// text `__focused__` as a regex.
    Focused,
}

fn compile_regex(source: &str) -> Result<Regex, String> {
    Regex::new(source).map_err(|e| {
        let reason = e.to_string().lines().last().unwrap_or_default().trim().to_string();
        format!("regular expression \"{source}\" is not supported: {reason}")
    })
}

impl<'a> CompiledPattern<'a> {
    fn compile(pattern: &'a Pattern) -> Result<CompiledPattern<'a>, String> {
        Ok(match pattern {
            Pattern::Regex(source) => CompiledPattern::Regex(CompiledRegex::compile(source)?),
            Pattern::Focused => CompiledPattern::Focused,
        })
    }

    /// Matches `value` (an unset property counts as empty). `focused` is the same property of the focused
    /// window, if the focused container has a window with that property set.
    fn matches(&self, value: Option<&str>, focused: Option<&str>) -> bool {
        let value = value.unwrap_or("");
        match self {
            CompiledPattern::Regex(regex) => regex.is_match(value),
            CompiledPattern::Focused => focused == Some(value) || value.contains("__focused__"),
        }
    }
}

/// Compiled criteria (i3's `Match`).
pub(crate) struct Matcher<'a> {
    class: Option<CompiledPattern<'a>>,
    instance: Option<CompiledPattern<'a>>,
    window_role: Option<CompiledPattern<'a>>,
    title: Option<CompiledPattern<'a>>,
    machine: Option<CompiledPattern<'a>>,
    workspace: Option<CompiledPattern<'a>>,
    con_mark: Option<CompiledRegex<'a>>,
    con_id: Option<criteria::ConId>,
    id: Option<u64>,
    window_type: Option<WindowType>,
    urgent: Option<Urgency>,
    dock: DockMatch,
    window_mode: Option<WindowMode>,
}

impl<'a> Matcher<'a> {
    /// Compiles criteria. Errors are the text after i3's `Invalid match: ` prefix: the criteria's own parse
    /// error, or a regex the `regex` crate cannot compile.
    pub(crate) fn compile(criteria: &'a Criteria) -> Result<Matcher<'a>, String> {
        if let Some(error) = &criteria.error {
            return Err(error.clone());
        }
        let pattern = |p: &'a Option<Pattern>| p.as_ref().map(CompiledPattern::compile).transpose();
        Ok(Matcher {
            class: pattern(&criteria.class)?,
            instance: pattern(&criteria.instance)?,
            window_role: pattern(&criteria.window_role)?,
            title: pattern(&criteria.title)?,
            machine: pattern(&criteria.machine)?,
            workspace: pattern(&criteria.workspace)?,
            con_mark: criteria.con_mark.as_deref().map(CompiledRegex::compile).transpose()?,
            con_id: criteria.con_id,
            id: criteria.id,
            window_type: criteria.window_type,
            urgent: criteria.urgent,
            dock: criteria.dock,
            window_mode: criteria.window_mode,
        })
    }
}

fn window_type_name(window_type: WindowType) -> &'static str {
    match window_type {
        WindowType::Normal => "normal",
        WindowType::Dialog => "dialog",
        WindowType::Utility => "utility",
        WindowType::Toolbar => "toolbar",
        WindowType::Splash => "splash",
        WindowType::Menu => "menu",
        WindowType::DropdownMenu => "dropdown_menu",
        WindowType::PopupMenu => "popup_menu",
        WindowType::Tooltip => "tooltip",
        WindowType::Notification => "notification",
    }
}

impl Tree {
    /// i3's `match_matches_window`: whether a window's properties match. `con` is the window's container
    /// once it is managed; criteria about the container (`workspace`, `con_mark`, `tiling`/`floating`) never
    /// match before that. `__focused__` refers to `owner`'s focused container.
    pub(crate) fn window_matches(&self, m: &Matcher, window: &WindowInfo, con: Option<ConId>, owner: &Owner) -> bool {
        let focused = self.focused(owner);
        let focused_window = focused.and_then(|f| self.get(f).window.as_ref());
        let field = |p: &Option<CompiledPattern>, get: fn(&WindowInfo) -> Option<&str>| {
            p.as_ref().is_none_or(|p| p.matches(get(window), focused_window.and_then(get)))
        };
        if !field(&m.class, |w| w.class.as_deref())
            || !field(&m.instance, |w| w.instance.as_deref())
            || m.id.is_some_and(|id| window.x11_id.map(u64::from) != Some(id))
            || !field(&m.title, |w| w.title.as_deref())
            || !field(&m.window_role, |w| w.window_role.as_deref())
            || m.window_type.is_some_and(|t| window.window_type.as_deref().unwrap_or("normal") != window_type_name(t))
            || !field(&m.machine, |w| w.machine.as_deref())
        {
            return false;
        }

        if let Some(urgency) = m.urgent {
            let Some(since) = con.and_then(|c| self.get(c).urgent_since) else { return false };
            let others = self.cons_of(owner).into_iter().filter_map(|c| self.get(c).urgent_since);
            let beaten = match urgency {
                Urgency::Latest => others.into_iter().any(|t| t > since),
                Urgency::Oldest => others.into_iter().any(|t| t < since),
            };
            if beaten {
                return false;
            }
        }

        if let Some(pattern) = &m.workspace {
            let Some(ws) = con.and_then(|c| self.workspace_of(c)) else { return false };
            let focused_ws = focused.and_then(|f| self.workspace_of(f)).map(|w| self.get(w).name());
            if !pattern.matches(Some(self.get(ws).name()), focused_ws) {
                return false;
            }
        }

        let dock_ok = match m.dock {
            DockMatch::DontCheck => true,
            DockMatch::NotDock => window.dock == Dock::None,
            DockMatch::Any => window.dock != Dock::None,
            DockMatch::Top => window.dock == Dock::Top,
            DockMatch::Bottom => window.dock == Dock::Bottom,
        };
        if !dock_ok {
            return false;
        }

        if let Some(regex) = &m.con_mark {
            let Some(c) = con else { return false };
            if !self.get(c).marks.iter().any(|mark| regex.is_match(mark)) {
                return false;
            }
        }

        if let Some(mode) = m.window_mode {
            let Some(c) = con else { return false };
            let state = self.get(c).floating;
            let ok = match mode {
                WindowMode::Tiling => self.floating_con_of(c).is_none(),
                WindowMode::TilingAuto => state == FloatingState::AutoOff,
                WindowMode::TilingUser => state == FloatingState::UserOff,
                WindowMode::Floating => self.floating_con_of(c).is_some(),
                WindowMode::FloatingAuto => state == FloatingState::AutoOn,
                WindowMode::FloatingUser => state == FloatingState::UserOn,
            };
            if !ok {
                return false;
            }
        }
        true
    }

    /// Whether a managed container matches (i3's per-container check in `cmd_criteria_match_windows`).
    /// Containers without a window only match through `con_id` or `con_mark`; window criteria are not checked
    /// for them.
    pub(crate) fn container_matches(&self, m: &Matcher, con: ConId, owner: &Owner) -> bool {
        let c = self.get(con);
        let mut accept = false;
        if let Some(wanted) = m.con_id {
            let wanted = match wanted {
                criteria::ConId::Id(id) => Some(ConId(id)),
                criteria::ConId::Focused => self.focused(owner),
            };
            if wanted != Some(con) {
                return false;
            }
            accept = true;
        }
        if let Some(regex) = m.con_mark.as_ref().filter(|_| !c.marks.is_empty()) {
            if !c.marks.iter().any(|mark| regex.is_match(mark)) {
                return false;
            }
            accept = true;
        }
        if let Some(window) = &c.window {
            if !self.window_matches(m, window, Some(con), owner) {
                return false;
            }
            accept = true;
        }
        accept
    }

    /// The containers of `owner` that match the criteria, in creation order (i3's `owindows` list). Other
    /// owners' containers never match, and neither does the tree's structure above the workspaces (root,
    /// outputs, their content and dock containers) or the shared scratchpad workspace.
    pub(crate) fn matching_containers(&self, criteria: &Criteria, owner: &Owner) -> Result<Vec<ConId>, String> {
        let m = Matcher::compile(criteria)?;
        let targetable = |c: ConId| {
            let con = self.get(c);
            let below_output = con.parent.is_some_and(|p| self.get(p).kind == ConKind::Output);
            !matches!(con.kind, ConKind::Root | ConKind::Output | ConKind::Dockarea)
                && !below_output
                && !con.is_internal()
        };
        Ok(self.cons_of(owner).into_iter().filter(|&c| targetable(c) && self.container_matches(&m, c, owner)).collect())
    }

    /// Whether a rule's criteria (`for_window`, `assign`, `no_focus`) match a window. Rules with invalid
    /// criteria never match.
    pub(crate) fn rule_matches(
        &self,
        criteria: &Criteria,
        window: &WindowInfo,
        con: Option<ConId>,
        owner: &Owner,
    ) -> bool {
        Matcher::compile(criteria).is_ok_and(|m| self.window_matches(&m, window, con, owner))
    }
}
