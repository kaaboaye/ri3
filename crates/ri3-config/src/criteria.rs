//! Criteria: the `[class="Firefox" title="…"]` part of commands, `for_window`, `assign` and `no_focus`.
//!
//! Ported from `i3/src/match.c` (`match_init`, `match_parse_property`, `match_is_empty`) and `struct Match` in
//! `i3/include/data.h`. Only the parsing lives here: patterns stay uncompiled strings and matching windows is
//! done by the crate that owns the windows.

use std::fmt;

use crate::util::parse_long;

/// A window property pattern such as `class="^Firefox$"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    /// A PCRE2 regular expression as written. i3 matches it case-sensitively (unless it starts with `(?i)`)
    /// against the property, with an unset property matching as the empty string. An invalid regex makes i3
    /// drop this criterion, so the matcher should ignore it rather than fail.
    Regex(String),
    /// The special value `__focused__`: matches windows whose property equals the focused window's.
    Focused,
}

impl Pattern {
    fn from_value(value: &str) -> Pattern {
        if value == "__focused__" { Pattern::Focused } else { Pattern::Regex(value.to_string()) }
    }
}

/// The `con_id` criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConId {
    /// A container id as reported by IPC.
    Id(u64),
    /// `con_id=__focused__`: the container focused when the criteria are evaluated.
    Focused,
}

/// The `window_type` criterion: an EWMH `_NET_WM_WINDOW_TYPE`. Values are matched case-insensitively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowType {
    Normal,
    Dialog,
    Utility,
    Toolbar,
    Splash,
    Menu,
    DropdownMenu,
    PopupMenu,
    Tooltip,
    Notification,
}

impl WindowType {
    fn parse(value: &str) -> Option<WindowType> {
        const TYPES: [(&str, WindowType); 10] = [
            ("normal", WindowType::Normal),
            ("dialog", WindowType::Dialog),
            ("utility", WindowType::Utility),
            ("toolbar", WindowType::Toolbar),
            ("splash", WindowType::Splash),
            ("menu", WindowType::Menu),
            ("dropdown_menu", WindowType::DropdownMenu),
            ("popup_menu", WindowType::PopupMenu),
            ("tooltip", WindowType::Tooltip),
            ("notification", WindowType::Notification),
        ];
        TYPES.iter().find(|(name, _)| value.eq_ignore_ascii_case(name)).map(|&(_, t)| t)
    }
}

/// The `urgent` criterion: only the most recently (or least recently) urgent window matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// `urgent=latest` (also `newest`, `recent`, `last`).
    Latest,
    /// `urgent=oldest` (also `first`).
    Oldest,
}

/// Which dock clients (panels like i3bar) criteria accept. `[…]` criteria always get [`DockMatch::NotDock`]:
/// i3 never lets commands, `for_window`, `assign` or `no_focus` match dock clients. The other values only come
/// from the swallow criteria of `append_layout` layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DockMatch {
    /// Only windows that are not docks.
    #[default]
    NotDock,
    /// Docks in either dock area.
    Any,
    /// Docks in the top dock area.
    Top,
    /// Docks in the bottom dock area.
    Bottom,
    /// Docks and normal windows alike.
    DontCheck,
}

/// The `tiling`, `floating`, `tiling_from` and `floating_from` criteria.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowMode {
    /// `tiling`: windows not inside a floating container.
    Tiling,
    /// `tiling_from="auto"`: tiling because i3 decided so (never floated, or floated automatically and back).
    TilingAuto,
    /// `tiling_from="user"`: tiling because the user made it tiling.
    TilingUser,
    /// `floating`: windows inside a floating container.
    Floating,
    /// `floating_from="auto"`: floating because i3 decided so (dialogs, fixed size, …).
    FloatingAuto,
    /// `floating_from="user"`: floating because the user made it floating.
    FloatingUser,
}

/// A parsed `[…]` criteria list. Every set field must match. A criterion given twice keeps the last value.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Criteria {
    /// `class`: the X11 `WM_CLASS` class, or the Wayland app id.
    pub class: Option<Pattern>,
    /// `instance`: the X11 `WM_CLASS` instance.
    pub instance: Option<Pattern>,
    /// `window_role`: the X11 `WM_WINDOW_ROLE`.
    pub window_role: Option<Pattern>,
    /// `title`: the window title.
    pub title: Option<Pattern>,
    /// `machine`: the X11 `WM_CLIENT_MACHINE`.
    pub machine: Option<Pattern>,
    /// `workspace`: the name of the window's workspace.
    pub workspace: Option<Pattern>,
    /// `con_mark`: a regex that any of the container's marks must match (`__focused__` is not special here).
    pub con_mark: Option<String>,
    /// `con_id`. i3 treats `con_id=0` as not set.
    pub con_id: Option<ConId>,
    /// `id`: an X11 window id. i3 treats `id=0` as not set.
    pub id: Option<u64>,
    pub window_type: Option<WindowType>,
    pub urgent: Option<Urgency>,
    pub dock: DockMatch,
    pub window_mode: Option<WindowMode>,
    /// `all`: matches every window. It only makes the criteria non-empty, e.g. `for_window [all] …`.
    pub all: bool,
    /// Set when a value was invalid (`con_id=abc`, `window_type=foo`). i3 then refuses to run the command
    /// (`Invalid match: <error>`) and ignores `for_window`/`assign`/`no_focus`.
    pub error: Option<String>,
}

impl Criteria {
    /// Adds a `ctype=cvalue` pair, as i3's `match_parse_property`. `cvalue` is `None` for the valueless
    /// criteria `tiling`, `floating` and `all`. Unknown values for `urgent` are ignored like in i3; unknown
    /// criteria names are ignored too (the parser never produces them).
    pub fn add(&mut self, ctype: &str, cvalue: Option<&str>) {
        let value = cvalue.unwrap_or("");
        match ctype {
            "class" => self.class = Some(Pattern::from_value(value)),
            "instance" => self.instance = Some(Pattern::from_value(value)),
            "window_role" => self.window_role = Some(Pattern::from_value(value)),
            "title" => self.title = Some(Pattern::from_value(value)),
            "machine" => self.machine = Some(Pattern::from_value(value)),
            "workspace" => self.workspace = Some(Pattern::from_value(value)),
            "con_mark" => self.con_mark = Some(value.to_string()),
            "con_id" if value == "__focused__" => self.con_id = Some(ConId::Focused),
            "con_id" => match parse_long(value, 0) {
                Some(id) => self.con_id = (id != 0).then_some(ConId::Id(id as u64)),
                None => self.error = Some("invalid con_id".to_string()),
            },
            "id" => match parse_long(value, 0) {
                Some(id) => self.id = (id != 0).then_some(id as u64),
                None => self.error = Some("invalid id".to_string()),
            },
            "window_type" => match WindowType::parse(value) {
                Some(window_type) => self.window_type = Some(window_type),
                None => self.error = Some("unknown window_type value".to_string()),
            },
            "urgent" => {
                let is = |names: &[&str]| names.iter().any(|n| value.eq_ignore_ascii_case(n));
                if is(&["latest", "newest", "recent", "last"]) {
                    self.urgent = Some(Urgency::Latest);
                } else if is(&["oldest", "first"]) {
                    self.urgent = Some(Urgency::Oldest);
                }
            }
            "tiling" => self.window_mode = Some(WindowMode::Tiling),
            "floating" => self.window_mode = Some(WindowMode::Floating),
            "tiling_from" | "floating_from" => {
                let tiling = ctype == "tiling_from";
                self.window_mode = match (tiling, value) {
                    (true, "auto") => Some(WindowMode::TilingAuto),
                    (true, "user") => Some(WindowMode::TilingUser),
                    (false, "auto") => Some(WindowMode::FloatingAuto),
                    (false, "user") => Some(WindowMode::FloatingUser),
                    _ => self.window_mode,
                };
            }
            "all" => self.all = true,
            _ => {}
        }
    }

    /// i3's `match_is_empty`: no criterion is set, so the command applies to the focused container. `error` is
    /// not considered.
    pub fn is_empty(&self) -> bool {
        *self == Criteria { error: self.error.clone(), ..Criteria::default() }
    }
}

/// Prints only the criteria that are set, e.g. `Criteria { class: Regex("^Firefox$") }`.
impl fmt::Debug for Criteria {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("Criteria");
        let patterns = [
            ("class", &self.class),
            ("instance", &self.instance),
            ("window_role", &self.window_role),
            ("title", &self.title),
            ("machine", &self.machine),
            ("workspace", &self.workspace),
        ];
        for (name, pattern) in patterns {
            if let Some(pattern) = pattern {
                s.field(name, pattern);
            }
        }
        if let Some(mark) = &self.con_mark {
            s.field("con_mark", mark);
        }
        if let Some(con_id) = &self.con_id {
            s.field("con_id", con_id);
        }
        if let Some(id) = &self.id {
            s.field("id", id);
        }
        if let Some(window_type) = &self.window_type {
            s.field("window_type", window_type);
        }
        if let Some(urgent) = &self.urgent {
            s.field("urgent", urgent);
        }
        if self.dock != DockMatch::NotDock {
            s.field("dock", &self.dock);
        }
        if let Some(window_mode) = &self.window_mode {
            s.field("window_mode", window_mode);
        }
        if self.all {
            s.field("all", &true);
        }
        if let Some(error) = &self.error {
            s.field("error", error);
        }
        s.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn criteria(pairs: &[(&str, Option<&str>)]) -> Criteria {
        let mut c = Criteria::default();
        for (ctype, cvalue) in pairs {
            c.add(ctype, *cvalue);
        }
        c
    }

    #[test]
    fn string_patterns_and_focused() {
        let c = criteria(&[
            ("class", Some("^Firefox$")),
            ("title", Some("__focused__")),
            ("con_mark", Some("__focused__")),
        ]);
        assert_eq!(c.class, Some(Pattern::Regex("^Firefox$".into())));
        assert_eq!(c.title, Some(Pattern::Focused));
        assert_eq!(c.con_mark.as_deref(), Some("__focused__"));
        assert!(!c.is_empty());
        assert_eq!(c.error, None);
    }

    #[test]
    fn later_value_replaces_earlier() {
        let c = criteria(&[("class", Some("a")), ("class", Some("b")), ("tiling", None), ("floating", None)]);
        assert_eq!(c.class, Some(Pattern::Regex("b".into())));
        assert_eq!(c.window_mode, Some(WindowMode::Floating));
    }

    #[test]
    fn ids() {
        let c = criteria(&[("con_id", Some("0x10")), ("id", Some("1234"))]);
        assert_eq!(c.con_id, Some(ConId::Id(16)));
        assert_eq!(c.id, Some(1234));
        assert_eq!(criteria(&[("con_id", Some("__focused__"))]).con_id, Some(ConId::Focused));
        assert!(criteria(&[("con_id", Some("0"))]).is_empty());

        let bad = criteria(&[("con_id", Some("abc"))]);
        assert_eq!(bad.error.as_deref(), Some("invalid con_id"));
        assert!(bad.is_empty());
        assert_eq!(criteria(&[("id", Some("-3"))]).error.as_deref(), Some("invalid id"));
    }

    #[test]
    fn window_types() {
        assert_eq!(criteria(&[("window_type", Some("Dropdown_Menu"))]).window_type, Some(WindowType::DropdownMenu));
        assert_eq!(criteria(&[("window_type", Some("desktop"))]).error.as_deref(), Some("unknown window_type value"));
    }

    #[test]
    fn urgency() {
        assert_eq!(criteria(&[("urgent", Some("Recent"))]).urgent, Some(Urgency::Latest));
        assert_eq!(criteria(&[("urgent", Some("first"))]).urgent, Some(Urgency::Oldest));
        let ignored = criteria(&[("urgent", Some("sometimes"))]);
        assert_eq!(ignored.urgent, None);
        assert_eq!(ignored.error, None);
    }

    #[test]
    fn window_modes() {
        assert_eq!(criteria(&[("tiling_from", Some("auto"))]).window_mode, Some(WindowMode::TilingAuto));
        assert_eq!(criteria(&[("tiling_from", Some("user"))]).window_mode, Some(WindowMode::TilingUser));
        assert_eq!(criteria(&[("floating_from", Some("auto"))]).window_mode, Some(WindowMode::FloatingAuto));
        assert_eq!(criteria(&[("floating_from", Some("user"))]).window_mode, Some(WindowMode::FloatingUser));
    }

    #[test]
    fn all_is_not_empty() {
        assert!(Criteria::default().is_empty());
        let all = criteria(&[("all", None)]);
        assert!(!all.is_empty());
        assert_eq!(format!("{all:?}"), "Criteria { all: true }");
    }
}
