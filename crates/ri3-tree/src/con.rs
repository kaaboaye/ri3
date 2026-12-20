//! Containers: the nodes of the tree.

use ri3_config::criteria::Criteria;
use serde::{Deserialize, Serialize};

use crate::rect::Rect;

/// Stable container id; also the `id` field in IPC replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ConId(pub u64);

/// Identifies a window to the compositor (the tree never looks inside it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WindowId(pub u64);

/// Who a seat, output or window belongs to: the human user or an agent session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Owner {
    #[default]
    User,
    Agent(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConKind {
    Root,
    Output,
    /// A container: a split container or a window.
    Con,
    FloatingCon,
    Workspace,
    Dockarea,
}

impl ConKind {
    pub fn ipc_name(self) -> &'static str {
        match self {
            ConKind::Root => "root",
            ConKind::Output => "output",
            ConKind::Con => "con",
            ConKind::FloatingCon => "floating_con",
            ConKind::Workspace => "workspace",
            ConKind::Dockarea => "dockarea",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    /// Only as a `workspace_layout`: no wrapping container.
    Default,
    SplitH,
    SplitV,
    Stacked,
    Tabbed,
    Dockarea,
    Output,
}

impl Layout {
    pub fn ipc_name(self) -> &'static str {
        match self {
            Layout::Default => "default",
            Layout::SplitH => "splith",
            Layout::SplitV => "splitv",
            Layout::Stacked => "stacked",
            Layout::Tabbed => "tabbed",
            Layout::Dockarea => "dockarea",
            Layout::Output => "output",
        }
    }

    pub fn is_split(self) -> bool {
        matches!(self, Layout::SplitH | Layout::SplitV)
    }

    /// The split layout for an orientation (`None` gives splith, like i3's fallbacks).
    pub fn split(orientation: Orientation) -> Layout {
        if orientation == Orientation::Vertical { Layout::SplitV } else { Layout::SplitH }
    }

    /// The orientation reported over IPC: only split layouts have one.
    pub fn orientation(self) -> Orientation {
        match self {
            Layout::SplitH => Orientation::Horizontal,
            Layout::SplitV => Orientation::Vertical,
            _ => Orientation::None,
        }
    }

    /// The orientation children are navigated in (i3's `con_orientation`): stacked containers behave like
    /// vertical splits, tabbed containers like horizontal ones.
    pub fn navigation_orientation(self) -> Orientation {
        match self {
            Layout::SplitH | Layout::Tabbed => Orientation::Horizontal,
            Layout::SplitV | Layout::Stacked => Orientation::Vertical,
            Layout::Default | Layout::Dockarea | Layout::Output => Orientation::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    None,
    Horizontal,
    Vertical,
}

impl Orientation {
    pub fn ipc_name(self) -> &'static str {
        match self {
            Orientation::None => "none",
            Orientation::Horizontal => "horizontal",
            Orientation::Vertical => "vertical",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BorderStyle {
    Normal,
    Pixel,
    None,
}

impl BorderStyle {
    /// The style after this one for `border toggle`: none → pixel → normal → none (i3's enum order).
    pub fn toggled(self) -> BorderStyle {
        match self {
            BorderStyle::None => BorderStyle::Pixel,
            BorderStyle::Pixel => BorderStyle::Normal,
            BorderStyle::Normal => BorderStyle::None,
        }
    }

    pub fn ipc_name(self) -> &'static str {
        match self {
            BorderStyle::Normal => "normal",
            BorderStyle::Pixel => "pixel",
            BorderStyle::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FullscreenMode {
    None,
    /// Fullscreen on its output.
    Output,
    /// Fullscreen across all outputs.
    Global,
}

impl FullscreenMode {
    pub fn ipc_value(self) -> u8 {
        match self {
            FullscreenMode::None => 0,
            FullscreenMode::Output => 1,
            FullscreenMode::Global => 2,
        }
    }
}

/// Whether the window of a fullscreen container asked for it, and so is told that it is fullscreen (the state of a
/// Wayland `xdg_toplevel`). The `fullscreen` command gives the container the whole output and leaves the window as
/// it is, so apps keep their tabs and toolbars, as X11 apps did under i3 (Chromium). Only a window that asks itself
/// (F11, a video's fullscreen button) goes into its own fullscreen. X11 windows are told either way, as in i3.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppFullscreen {
    /// It did not ask: its container is not fullscreen, or by a command.
    #[default]
    No,
    /// It asked for fullscreen: leaving it ends the container's.
    Asked,
    /// It asked while a command had made its container fullscreen: leaving it gets back to that.
    AskedInCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FloatingState {
    AutoOff,
    UserOff,
    AutoOn,
    UserOn,
}

impl FloatingState {
    pub fn ipc_name(self) -> &'static str {
        match self {
            FloatingState::AutoOff => "auto_off",
            FloatingState::UserOff => "user_off",
            FloatingState::AutoOn => "auto_on",
            FloatingState::UserOn => "user_on",
        }
    }

    pub fn is_on(self) -> bool {
        matches!(self, FloatingState::AutoOn | FloatingState::UserOn)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScratchpadState {
    None,
    Fresh,
    Changed,
}

impl ScratchpadState {
    pub fn ipc_name(self) -> &'static str {
        match self {
            ScratchpadState::None => "none",
            ScratchpadState::Fresh => "fresh",
            ScratchpadState::Changed => "changed",
        }
    }
}

/// Which dock area an X11 dock window (`_NET_WM_WINDOW_TYPE_DOCK`) sits in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dock {
    #[default]
    None,
    Top,
    Bottom,
}

/// Reserved screen edges from an X11 window's `_NET_WM_STRUT_PARTIAL`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedEdges {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

/// What the tree knows about a window. The compositor keeps it up to date.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowInfo {
    pub id: Option<WindowId>,
    /// Wayland `app_id` or X11 `WM_CLASS` class.
    pub class: Option<String>,
    /// X11 `WM_CLASS` instance; the `app_id` for Wayland windows.
    pub instance: Option<String>,
    pub title: Option<String>,
    pub window_role: Option<String>,
    /// `normal`, `dialog`, `utility`, `toolbar`, `splash`, `menu`, `dropdown_menu`, `popup_menu`, `tooltip`,
    /// `notification`, or `unknown`.
    pub window_type: Option<String>,
    pub machine: Option<String>,
    pub transient_for: Option<WindowId>,
    /// It says it belongs to another window (X11 `WM_TRANSIENT_FOR`), also one that is not managed, so
    /// `transient_for` has none: it floats all the same, as in i3. Only matters for [`Tree::manage`].
    ///
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub transient: bool,
    pub urgent: bool,
    /// Fixed-size windows (min == max) float by default, like dialogs.
    pub min_size: Option<(i32, i32)>,
    pub max_size: Option<(i32, i32)>,
    /// The size the window asked for, used when it floats or docks.
    pub requested_size: Option<(i32, i32)>,
    /// The initial position the window asked for (X11 geometry), used to place docks on an output.
    pub requested_pos: Option<(i32, i32)>,
    /// Whether this window asks to be managed as a dock (`_NET_WM_WINDOW_TYPE_DOCK`). Only matters for [`Tree::manage`].
    pub is_dock: bool,
    /// Whether this window is an X11 dock and which edge it docks to.
    pub dock: Dock,
    /// Reserved edges from `_NET_WM_STRUT_PARTIAL` (for X11 dock placement).
    pub reserved: ReservedEdges,
    /// It wants to open fullscreen, on the output with this name if it says so. Only matters for [`Tree::manage`].
    ///
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub fullscreen: bool,
    pub fullscreen_output: Option<String>,
    /// It never gets the focus by opening, not even as the first window of a workspace. Only matters for
    /// [`Tree::manage`].
    ///
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub opens_unfocused: bool,
    /// The EWMH desktop it asks to open on (X11's `_NET_WM_DESKTOP`), or [`ALL_DESKTOPS`]. Only matters for
    /// [`Tree::manage`].
    ///
    /// [`ALL_DESKTOPS`]: crate::ewmh::ALL_DESKTOPS
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub desktop: Option<u32>,
    /// It asks to be sticky (`_NET_WM_STATE_STICKY`). Only matters for [`Tree::manage`].
    ///
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub sticky: bool,
    /// A modal dialog (`_NET_WM_STATE_MODAL`, `xdg-dialog`): it floats, like other dialogs. Only matters for
    /// [`Tree::manage`].
    ///
    /// [`Tree::manage`]: crate::tree::Tree::manage
    pub modal: bool,
    pub pid: Option<u32>,
    pub owner: Owner,
    /// Whether this is an X11 window (shows up as `window` in IPC replies).
    pub x11_id: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gaps {
    pub inner: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

/// Where a workspace was before its output went away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Displaced {
    /// The output's name.
    pub output: String,
    /// It was the workspace the output showed.
    pub visible: bool,
}

// Saved for the next ri3 (see `crate::saved`), which may be older or newer: fields it misses get their defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Con {
    pub id: ConId,
    pub kind: ConKind,
    pub parent: Option<ConId>,
    /// Tiling children in order.
    pub nodes: Vec<ConId>,
    /// Floating children (only on workspaces), in stacking order.
    pub floating_nodes: Vec<ConId>,
    /// Children, most recently focused first.
    pub focus: Vec<ConId>,
    pub name: Option<String>,
    /// Workspace number, -1 if the name does not start with one.
    pub num: i32,
    pub layout: Layout,
    pub last_split_layout: Layout,
    pub workspace_layout: Layout,
    /// Share of the parent's size along its split axis; 0 means "equal share".
    pub percent: f64,
    pub border_style: BorderStyle,
    /// -1 means the configured default.
    pub border_width: i32,
    pub fullscreen: FullscreenMode,
    /// Whether its window asked for that fullscreen; `No` whenever it is not fullscreen.
    pub app_fullscreen: AppFullscreen,
    pub floating: FloatingState,
    pub scratchpad: ScratchpadState,
    pub sticky: bool,
    pub urgent: bool,
    /// When the window became urgent, as a tree-wide sequence number (for `urgent=latest|oldest`).
    pub urgent_since: Option<u64>,
    pub marks: Vec<String>,
    pub title_format: Option<String>,
    pub window_icon: bool,
    pub window_icon_padding: i32,
    pub window: Option<WindowInfo>,
    /// Per-workspace gaps (added to the global ones).
    pub gaps: Gaps,
    /// A workspace whose output went away, until it returns (see [`crate::Tree::remove_output`]).
    pub displaced: Option<Displaced>,
    pub owner: Owner,
    /// The `for_window` rules that already ran for this window; i3 runs each rule at most once per window.
    #[serde(skip)]
    pub ran_for_window: Vec<(Criteria, String)>,

    /// Computed by layout: outer rectangle.
    pub rect: Rect,
    /// Computed by layout: the window's area (relative to `rect`).
    pub window_rect: Rect,
    /// Computed by layout: the decoration (titlebar/tab) relative to the parent.
    pub deco_rect: Rect,
    /// Floating geometry the window asked for (absolute).
    pub geometry: Rect,
    /// The window has drawn something (see [`crate::Tree::window_drew`]).
    pub drawn: bool,
    /// A new floating window chooses its own size: its first contents tell which, unless a command gave it one before.
    pub natural_size: bool,
    /// A new floating window is centered once its first contents came (see `natural_size`), unless a command placed it
    /// before.
    pub natural_place: bool,
    /// Whether layout placed this container on screen.
    pub mapped: bool,
    /// Whether the last layout that reached it showed it with a window (i3's `con->mapped` as x_push_node leaves it:
    /// containers without a window are not mapped). Kept while it is detached in the middle of a command; see
    /// [`crate::Tree::announce_focus`].
    #[serde(skip)]
    pub(crate) shown_with_window: bool,
}

impl Default for Con {
    fn default() -> Con {
        Con::new(ConId(0), ConKind::Con)
    }
}

impl Con {
    pub fn new(id: ConId, kind: ConKind) -> Con {
        Con {
            id,
            kind,
            parent: None,
            nodes: Vec::new(),
            floating_nodes: Vec::new(),
            focus: Vec::new(),
            name: None,
            num: -1,
            layout: Layout::SplitH,
            last_split_layout: Layout::SplitH,
            workspace_layout: Layout::Default,
            percent: 0.0,
            border_style: BorderStyle::Normal,
            border_width: -1,
            fullscreen: FullscreenMode::None,
            app_fullscreen: AppFullscreen::No,
            floating: FloatingState::AutoOff,
            scratchpad: ScratchpadState::None,
            sticky: false,
            urgent: false,
            urgent_since: None,
            marks: Vec::new(),
            title_format: None,
            window_icon: false,
            window_icon_padding: -1,
            window: None,
            gaps: Gaps::default(),
            displaced: None,
            owner: Owner::User,
            ran_for_window: Vec::new(),
            rect: Rect::default(),
            window_rect: Rect::default(),
            deco_rect: Rect::default(),
            geometry: Rect::default(),
            drawn: false,
            natural_size: false,
            natural_place: false,
            mapped: false,
            shown_with_window: false,
        }
    }

    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("")
    }

    /// Whether its window is told that it is fullscreen (see [`AppFullscreen`]).
    pub fn tells_fullscreen(&self) -> bool {
        self.fullscreen != FullscreenMode::None && self.app_fullscreen != AppFullscreen::No
    }

    /// A leaf: no tiling children (a window, or an empty container).
    pub fn is_leaf(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Has tiling or floating children (i3's `con_has_children`).
    pub fn has_children(&self) -> bool {
        !self.nodes.is_empty() || !self.floating_nodes.is_empty()
    }

    /// A container with children whose layout splits them (i3's `con_is_split`): not a leaf, not an output
    /// or dock area.
    pub fn is_split(&self) -> bool {
        !self.is_leaf() && !matches!(self.layout, Layout::Dockarea | Layout::Output)
    }

    /// Names starting with `__` are i3-internal (the `__i3` output and the `__i3_scratch` workspace).
    pub fn is_internal(&self) -> bool {
        self.name().starts_with("__")
    }
}

/// Number from the start of a workspace name, like i3's `ws_name_to_number` (`strtol`): "3: mail" → 3,
/// "mail" → -1, negative numbers → -1.
pub fn workspace_number(name: &str) -> i32 {
    let s = name.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (negative, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let digits = &s[..s.bytes().take_while(u8::is_ascii_digit).count()];
    if digits.is_empty() || negative && digits.bytes().any(|b| b != b'0') {
        return -1;
    }
    match digits.parse::<i64>() {
        Ok(n) if n <= i32::MAX as i64 => n as i32,
        _ => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_numbers() {
        assert_eq!(workspace_number("3"), 3);
        assert_eq!(workspace_number("3: mail"), 3);
        assert_eq!(workspace_number("10"), 10);
        assert_eq!(workspace_number("mail"), -1);
        assert_eq!(workspace_number(""), -1);
        assert_eq!(workspace_number("99999999999"), -1);
        assert_eq!(workspace_number(" 4"), 4);
        assert_eq!(workspace_number("+5"), 5);
        assert_eq!(workspace_number("-5"), -1);
    }
}
