//! The i3 config file as typed values.
//!
//! [`Config::load`] reads a config file like i3 4.25 does (`load_configuration` in `i3/src/config.c` and
//! `parse_file` in `i3/src/config_parser.c`): `set` variables and line continuations are preprocessed, the text
//! is parsed with i3's own grammar, and every `cfg_*` call is applied like the functions in
//! `i3/src/config_directives.c`, starting from i3's defaults. `include` pulls in more files on the way.
//!
//! Problems never abort loading: syntax errors and invalid values are collected as [`LoadError`]s (the cases
//! where i3 shows its error bar or drops a directive), harmless oddities as warnings.

mod bar;
mod binding;
mod color;
mod directives;
mod include;
mod input;
mod output;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use bar::{BarBinding, BarColorClass, BarColors, BarConfig, BarHiddenState, BarMode, BarPadding, BarPosition};
pub use binding::{Binding, BindingInput, DEFAULT_MODE, Mode, Modifiers};
pub use color::{ClientColors, Color, ColorClass};
pub use input::{
    AccelProfile, ClickMethod, DEVICE_TYPES, InputConfig, InputSettings, PointerAccel, ScrollFactor, ScrollMethod,
    TapButtonMap, input_identifier, resolve_input,
};
pub use output::{
    AvailableMode, OutputConfig, OutputMode, OutputScale, OutputTransform, Placement, arrange_outputs, logical_size,
    resolve_output_config, select_mode,
};

use crate::criteria::Criteria;
use crate::parser::ConfigError;

/// What `sandbox_allow` can allow: layer-shell surfaces (panels, launchers), screen capture without the portal, the
/// clipboard without a focused window (data control), the list of windows and workspaces, the monitors (layout, power,
/// gamma), making input (virtual keyboard and pointer, input methods), locking the screen.
pub const SANDBOX_CAPABILITIES: [&str; 8] = [
    "layer_shell",
    "screen_capture",
    "clipboard",
    "windows",
    "outputs",
    "input",
    "lock",
    "session_management",
];

/// Everything an i3 config can set. [`Config::default`] holds i3's defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Binding modes. The first one is always [`DEFAULT_MODE`] (top-level `bindsym`/`bindcode`); the others come
    /// from `mode "name" { … }` blocks in the order they got their first binding. Like i3, a mode without
    /// bindings does not exist.
    pub modes: Vec<Mode>,
    /// `exec`: commands started once, when the compositor starts.
    pub exec: Vec<Exec>,
    /// `exec_always`: commands started at startup and on every reload.
    pub exec_always: Vec<Exec>,
    /// `font`, as written (e.g. `pango:monospace 8`). `None` if the config sets none; i3 then uses `fixed`.
    pub font: Option<String>,
    /// `client.*` colors.
    pub colors: ClientColors,
    /// `default_border` (alias `new_window`): border of new tiling windows.
    pub default_border: Border,
    /// `default_floating_border` (alias `new_float`): border of new floating windows.
    pub default_floating_border: Border,
    /// `hide_edge_borders`, also set by the deprecated `smart_borders`.
    pub hide_edge_borders: HideEdgeBorders,
    pub smart_gaps: SmartGaps,
    /// Global `gaps`, in logical pixels.
    pub gaps: Gaps,
    /// `workspace <name> output <outputs…>` and `workspace <name> gaps …`, one entry per workspace name.
    pub workspaces: Vec<WorkspaceConfig>,
    /// `floating_modifier`: held to drag/resize floating windows with the mouse. Empty by default.
    pub floating_modifier: Modifiers,
    /// `floating_minimum_size`. 0 means i3's default (75×50), -1 means no limit.
    pub floating_minimum_size: Size,
    /// `floating_maximum_size`. 0 means i3's default (the output size), -1 means no limit.
    pub floating_maximum_size: Size,
    pub default_orientation: DefaultOrientation,
    pub workspace_layout: WorkspaceLayout,
    /// `for_window [criteria] command`, in config order.
    pub for_window: Vec<ForWindow>,
    /// `assign [criteria] target`, in config order.
    pub assign: Vec<Assignment>,
    /// `no_focus [criteria]`: matching windows do not get focus when they appear.
    pub no_focus: Vec<Criteria>,
    pub focus_follows_mouse: bool,
    pub mouse_warping: MouseWarping,
    /// `focus_wrapping`, also set by the legacy `force_focus_wrapping`.
    pub focus_wrapping: FocusWrapping,
    pub workspace_auto_back_and_forth: bool,
    /// `force_display_urgency_hint`: how long a window stays urgent after its workspace is shown.
    pub force_display_urgency_hint: Duration,
    pub focus_on_window_activation: FocusOnWindowActivation,
    pub title_align: TitleAlign,
    /// `show_marks`: draw marks in window titles (marks starting with `_` never are).
    pub show_marks: bool,
    pub popup_during_fullscreen: PopupDuringFullscreen,
    pub tiling_drag: TilingDrag,
    /// `tiling_drag swap_modifier`: held while dragging to swap containers instead of moving.
    pub tiling_drag_swap_modifier: Modifiers,
    /// `ipc_socket`: where to create the IPC socket, as written (`~` not expanded).
    pub ipc_socket: Option<String>,
    /// `ipc_kill_timeout`: how long an IPC client may lag behind before it is disconnected.
    pub ipc_kill_timeout: Duration,
    /// `bar { … }` blocks, in config order.
    pub bars: Vec<BarConfig>,
    /// `primary_selection` (ri3 extension, sway's syntax): selected text can be pasted with a middle click.
    pub primary_selection: bool,
    pub tearing_on_input: bool,
    /// `immediate_resize` (ri3 extension): show a new layout immediately without waiting for existing windows to draw
    /// their new size (their old contents cut off at their place, the rest filled with each window's background color
    /// until they commit), as on X11. Disabled (the default), the layout waits for them (at most 30 ms).
    pub immediate_resize: bool,
    /// `system_controls` (ri3 extension): bars have ri3's own controls (sound, network, Bluetooth, …) at their right end.
    pub system_controls: bool,
    /// `sandbox_allow APP_ID WHAT` (ri3 extension): what apps in a sandbox may use beyond their own windows, by
    /// their app id. One of [`SANDBOX_CAPABILITIES`].
    pub sandbox_allow: Vec<(String, String)>,
    /// `output <name> …` (ri3 extension, sway's syntax), one entry per name in the order first seen.
    pub outputs: Vec<OutputConfig>,
    /// `input <identifier> …` (ri3 extension, sway's syntax), one entry per identifier in the order first seen.
    pub inputs: Vec<InputConfig>,
}

impl Default for Config {
    /// i3's defaults, from `load_configuration` and the zero-initialised `struct Config`.
    fn default() -> Config {
        Config {
            modes: vec![Mode { name: DEFAULT_MODE.to_string(), pango_markup: false, bindings: Vec::new() }],
            exec: Vec::new(),
            exec_always: Vec::new(),
            font: None,
            colors: ClientColors::default(),
            default_border: Border { style: BorderStyle::Normal, width: 2 },
            default_floating_border: Border { style: BorderStyle::Normal, width: 2 },
            hide_edge_borders: HideEdgeBorders::None,
            smart_gaps: SmartGaps::Off,
            gaps: Gaps::default(),
            workspaces: Vec::new(),
            floating_modifier: Modifiers::NONE,
            floating_minimum_size: Size::default(),
            floating_maximum_size: Size::default(),
            default_orientation: DefaultOrientation::Auto,
            workspace_layout: WorkspaceLayout::Default,
            for_window: Vec::new(),
            assign: Vec::new(),
            no_focus: Vec::new(),
            focus_follows_mouse: true,
            mouse_warping: MouseWarping::Output,
            focus_wrapping: FocusWrapping::On,
            workspace_auto_back_and_forth: false,
            force_display_urgency_hint: Duration::from_millis(500),
            focus_on_window_activation: FocusOnWindowActivation::Smart,
            title_align: TitleAlign::Left,
            show_marks: true,
            popup_during_fullscreen: PopupDuringFullscreen::Smart,
            tiling_drag: TilingDrag::Modifier,
            tiling_drag_swap_modifier: Modifiers::SHIFT,
            ipc_socket: None,
            ipc_kill_timeout: Duration::from_secs(10),
            bars: Vec::new(),
            primary_selection: true,
            tearing_on_input: true,
            immediate_resize: false,
            system_controls: true,
            sandbox_allow: Vec::new(),
            outputs: Vec::new(),
            inputs: Vec::new(),
        }
    }
}

impl Config {
    /// Loads config text. `filename` names it in diagnostics; relative `include` paths are resolved against
    /// its directory (the current directory if it has none, e.g. `<stdin>`).
    pub fn from_str(text: &str, filename: &str) -> LoadResult {
        let dir = Path::new(filename).parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut loader = directives::Loader::default();
        loader.load_text(text, filename, dir);
        loader.finish()
    }

    /// Loads a config file and everything it includes.
    pub fn load(path: impl AsRef<Path>) -> LoadResult {
        let path = path.as_ref();
        let mut loader = directives::Loader::default();
        if let Err(message) = std::fs::canonicalize(path).and_then(|real| loader.load_file(&real)) {
            let file = path.display().to_string();
            loader.error(LoadError::Semantic(Diagnostic { file, line: None, message: message.to_string() }));
        }
        loader.finish()
    }

    /// The binding mode called `name`, if it has bindings.
    pub fn mode(&self, name: &str) -> Option<&Mode> {
        self.modes.iter().find(|mode| mode.name == name)
    }
}

/// The outcome of loading a config: the config itself (defaults where something was wrong) and what was wrong.
#[derive(Debug, Clone)]
pub struct LoadResult {
    pub config: Config,
    /// Problems i3 would report (with its error bar) or that make it ignore a directive.
    pub errors: Vec<LoadError>,
    /// Things that work but deserve attention: X11-only directives, deprecated syntax, duplicates outside the
    /// default mode.
    pub warnings: Vec<Diagnostic>,
    /// Every file read, canonicalized, in the order they were read: the config file itself (unless it came from
    /// [`Config::from_str`]) and the files it includes.
    pub files: Vec<PathBuf>,
}

/// A problem at a place in a config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    /// 1-based line in the preprocessed text (continuation lines joined), like i3 counts; `None` when the
    /// problem concerns the whole file.
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{}: {}", self.file, line, self.message),
            None => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

/// A config error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// The text does not follow i3's grammar. The rest of the line is skipped.
    Syntax { file: String, error: ConfigError },
    /// The syntax is fine but a value is not (invalid color, duplicate binding, unreadable include, …).
    Semantic(Diagnostic),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Syntax { file, error } => write!(f, "{}:{}: {}", file, error.line, error.message),
            LoadError::Semantic(diagnostic) => diagnostic.fmt(f),
        }
    }
}

/// A problem found while applying one directive; the loader adds file and line.
enum Problem {
    Error(String),
    Warning(String),
}

/// `exec` / `exec_always`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    /// Passed to `sh -c`.
    pub command: String,
    /// `--no-startup-id`: do not track startup notification for it.
    pub no_startup_id: bool,
}

impl Exec {
    /// Whether this only starts programs that do nothing without a real X server; ri3 skips it then.
    pub fn only_x11(&self) -> bool {
        crate::x11_tools::only_x11(&self.command)
    }
}

/// `for_window [criteria] command`: runs `command` on every new window matching `criteria` (and on windows that
/// start matching later, e.g. after a title change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForWindow {
    pub criteria: Criteria,
    pub command: String,
}

/// `assign [criteria] target`: where new windows matching `criteria` are opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub criteria: Criteria,
    pub target: AssignTarget,
}

/// The target of an `assign`. i3 checks workspace assignments before workspace number assignments, and both
/// before output assignments, whatever their order in the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignTarget {
    /// `assign [...] [→] [workspace] <name>`.
    Workspace(String),
    /// `assign [...] [→] workspace number <name>`: the workspace with that number, or a new one called `name`.
    WorkspaceNumber { number: u32, name: String },
    /// `assign [...] [→] output <output>`: the visible workspace of that output.
    Output(String),
}

/// A window border: `normal` has a title bar, `pixel` only a border, `none` neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    Normal,
    Pixel,
    None,
}

/// A border style with its width in logical pixels (`default_border pixel 3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Border {
    pub style: BorderStyle,
    pub width: i32,
}

/// `hide_edge_borders`: which borders to hide where a window touches the screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HideEdgeBorders {
    None,
    Vertical,
    Horizontal,
    Both,
    /// Hide all borders when the workspace has a single window.
    Smart,
    /// Like `Smart`, but only when there are no gaps.
    SmartNoGaps,
}

/// `smart_gaps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartGaps {
    Off,
    /// No gaps on workspaces with a single window.
    On,
    /// Only outer gaps, and only when there is more than one window.
    InverseOuter,
}

/// Which gaps a `gaps` directive or command sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapsKind {
    Inner,
    /// All four outer sides.
    Outer,
    /// Left and right.
    Horizontal,
    /// Top and bottom.
    Vertical,
    Top,
    Right,
    Bottom,
    Left,
}

impl GapsKind {
    pub(crate) fn parse(name: &str) -> Option<GapsKind> {
        Some(match name {
            "inner" => GapsKind::Inner,
            "outer" => GapsKind::Outer,
            "horizontal" => GapsKind::Horizontal,
            "vertical" => GapsKind::Vertical,
            "top" => GapsKind::Top,
            "right" => GapsKind::Right,
            "bottom" => GapsKind::Bottom,
            "left" => GapsKind::Left,
            _ => return None,
        })
    }

    /// Which of (inner, top, right, bottom, left) this kind covers.
    fn sides(self) -> [bool; 5] {
        match self {
            GapsKind::Inner => [true, false, false, false, false],
            GapsKind::Outer => [false, true, true, true, true],
            GapsKind::Horizontal => [false, false, true, false, true],
            GapsKind::Vertical => [false, true, false, true, false],
            GapsKind::Top => [false, true, false, false, false],
            GapsKind::Right => [false, false, true, false, false],
            GapsKind::Bottom => [false, false, false, true, false],
            GapsKind::Left => [false, false, false, false, true],
        }
    }
}

/// Gap sizes in logical pixels. Outer gaps add to the inner gap at the screen edge and may be negative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gaps {
    pub inner: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl Gaps {
    fn set(&mut self, kind: GapsKind, pixels: i32) {
        let fields = [&mut self.inner, &mut self.top, &mut self.right, &mut self.bottom, &mut self.left];
        for (field, covered) in fields.into_iter().zip(kind.sides()) {
            if covered {
                *field = pixels;
            }
        }
    }
}

/// Gaps of one workspace (`workspace 1 gaps inner 10`); `None` sides use the global [`Config::gaps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkspaceGaps {
    pub inner: Option<i32>,
    pub top: Option<i32>,
    pub right: Option<i32>,
    pub bottom: Option<i32>,
    pub left: Option<i32>,
}

impl WorkspaceGaps {
    fn set(&mut self, kind: GapsKind, pixels: i32) {
        let fields = [&mut self.inner, &mut self.top, &mut self.right, &mut self.bottom, &mut self.left];
        for (field, covered) in fields.into_iter().zip(kind.sides()) {
            if covered {
                *field = Some(pixels);
            }
        }
    }
}

/// Settings for one workspace name. A workspace whose name is only digits also applies to workspaces with that
/// number (`workspace 1 output DP-1` covers `1: www`), unless one matches the name exactly.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceConfig {
    /// The name as first written; names compare case-insensitively when entries are merged, like i3's checks.
    pub name: String,
    /// `workspace <name> output <outputs…>`: where the workspace is created, first existing output wins.
    pub outputs: Vec<String>,
    /// `workspace <name> gaps …`.
    pub gaps: WorkspaceGaps,
}

/// A width × height in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

/// `default_orientation`: the split direction of new workspaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultOrientation {
    Horizontal,
    Vertical,
    /// Horizontal on landscape outputs, vertical on portrait ones.
    Auto,
}

/// `workspace_layout`: the layout of new workspaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceLayout {
    /// Split according to `default_orientation`.
    Default,
    Stacked,
    Tabbed,
}

/// `mouse_warping`: whether focusing a window on another output moves the pointer there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseWarping {
    None,
    Output,
}

/// `focus_wrapping`: what `focus left|right|up|down` does at the edge of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusWrapping {
    /// Stop at the edge.
    Off,
    /// Wrap to the other side when there is nothing more in that direction.
    On,
    /// Always wrap within the parent container.
    Force,
    /// Wrap within the workspace only, never to another output.
    Workspace,
}

/// `focus_on_window_activation`: what happens when a window asks to be activated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusOnWindowActivation {
    /// Focus it if its workspace is visible, mark it urgent otherwise.
    Smart,
    Urgent,
    Focus,
    None,
}

/// `title_align`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleAlign {
    Left,
    Center,
    Right,
}

/// `popup_during_fullscreen`: what happens to new windows while a window is fullscreen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupDuringFullscreen {
    /// Show popups (transient windows) of the fullscreen window, ignore the rest.
    Smart,
    /// Leave fullscreen.
    LeaveFullscreen,
    /// Do not show the new window.
    Ignore,
    /// Show all new floating windows.
    All,
}

/// `tiling_drag`: how tiling windows can be dragged with the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TilingDrag {
    Off,
    /// While holding the `floating_modifier`.
    Modifier,
    /// By their title bar.
    Titlebar,
    ModifierOrTitlebar,
}
