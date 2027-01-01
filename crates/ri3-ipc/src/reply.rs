//! JSON payloads of replies and events, field for field as i3 sends them.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// One entry of a `RUN_COMMAND` reply (one per command; `;`-separated commands give several).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    pub success: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parse_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errorposition: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: u64,
    /// -1 for workspaces whose name does not start with a number.
    pub num: i32,
    pub name: String,
    pub visible: bool,
    pub focused: bool,
    pub urgent: bool,
    pub rect: Rect,
    pub output: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    pub name: String,
    pub active: bool,
    pub primary: bool,
    pub rect: Rect,
    pub current_workspace: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub human_readable: String,
    pub loaded_config_file_name: String,
    /// ri3 extension: the guide for AI agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Success {
    pub success: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingState {
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncludedConfig {
    pub path: String,
    pub raw_contents: String,
    pub variable_replaced_contents: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReply {
    pub config: String,
    pub included_configs: Vec<IncludedConfig>,
}

/// `bar { mode … }`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarMode {
    #[default]
    Dock,
    Hide,
    Invisible,
}

/// `bar { hidden_state … }`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarHiddenState {
    #[default]
    Hide,
    Show,
}

/// `bar { position … }`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BarPosition {
    #[default]
    Bottom,
    Top,
}

/// `bindsym [--release] buttonN command` of a bar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarBinding {
    pub input_code: u32,
    pub command: String,
    pub release: bool,
}

/// A bar's `colors { … }`: only the colors the config sets, as `#rrggbb[aa]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarColors {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statusline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_statusline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_separator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_workspace_border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_workspace_bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_workspace_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_workspace_border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_workspace_bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_workspace_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_workspace_border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_workspace_bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inactive_workspace_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent_workspace_border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent_workspace_bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent_workspace_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_mode_border: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_mode_bg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding_mode_text: Option<String>,
}

/// One bar's configuration: the `GET_BAR_CONFIG` reply for a bar id and the `barconfig_update` event, with
/// the keys in the order of i3's `dump_bar_config`. Keys i3 leaves out when unset are optional; missing keys
/// read as i3bar's defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarConfig {
    pub id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tray_outputs: Vec<String>,
    pub tray_padding: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    pub mode: BarMode,
    pub hidden_state: BarHiddenState,
    /// X11 modifier mask (`Mod4` is 64), as i3 sends it.
    pub modifier: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<BarBinding>,
    pub position: BarPosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// `height`; 0 (left out) derives it from the font.
    #[serde(skip_serializing_if = "is_zero")]
    pub bar_height: u32,
    /// `x` is the left padding, `y` the top, `width` the right and `height` the bottom one.
    pub padding: Rect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub separator_symbol: Option<String>,
    pub workspace_buttons: bool,
    pub workspace_min_width: u32,
    pub strip_workspace_numbers: bool,
    pub strip_workspace_name: bool,
    pub binding_mode_indicator: bool,
    pub verbose: bool,
    pub colors: BarColors,
    /// ri3 extension (`system_controls`): the bar has ri3's controls at its right end.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ri3_controls: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Default for BarConfig {
    fn default() -> BarConfig {
        BarConfig {
            id: String::new(),
            outputs: Vec::new(),
            tray_outputs: Vec::new(),
            tray_padding: 2,
            socket_path: None,
            mode: BarMode::Dock,
            hidden_state: BarHiddenState::Hide,
            modifier: 1 << 6,
            bindings: Vec::new(),
            position: BarPosition::Bottom,
            status_command: None,
            workspace_command: None,
            font: None,
            bar_height: 0,
            padding: Rect::default(),
            separator_symbol: None,
            workspace_buttons: true,
            workspace_min_width: 0,
            strip_workspace_numbers: false,
            strip_workspace_name: false,
            binding_mode_indicator: true,
            verbose: false,
            colors: BarColors::default(),
            ri3_controls: false,
        }
    }
}

/// The `bar_state_update` event (a sway extension ri3 also sends): a bar in `hide` mode is shown while its
/// modifier is held.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarStateUpdate {
    pub id: String,
    pub visible_by_modifier: bool,
    /// ri3 extension (`bar controls …`): open or close the panel of the bar's controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controls: Option<PanelAction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelAction {
    Open,
    Close,
    Toggle,
}

/// What the bar's controls show of the desktop (ri3 extension): the reply to `RI3_DESKTOP` and the `ri3_desktop` event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopState {
    /// The night light's color temperature in kelvin while it is on.
    pub night_light: Option<u32>,
    /// A monitor here can show other colors.
    pub has_night_light: bool,
    pub stay_awake: bool,
    pub locked: bool,
    /// The running screen casts.
    pub casts: Vec<DesktopCast>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopCast {
    /// To stop it with `{"action": "stop", "cast": ID}` in a screen cast message.
    pub id: u64,
    /// What is shared, as the share picker calls it.
    pub what: String,
}
