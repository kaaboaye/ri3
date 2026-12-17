//! `bar { … }` blocks: the i3bar configuration served over IPC, ported from the `cfg_bar_*` functions in
//! `i3/src/config_directives.c` and `struct Barconfig`.

use super::{Color, Modifiers, Problem};
use crate::output_name::kernel_name;
use crate::parser::Call;
use crate::util::{atoi, boolstr, long_arg, str_arg, strip_prefix_ignore_case};

/// One `bar { … }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarConfig {
    /// `id`; defaults to `bar-N`, N counting the bars before this one.
    pub id: String,
    /// `i3bar_command`: the bar program; `None` means `i3bar`.
    pub i3bar_command: Option<String>,
    /// `status_command`, e.g. `i3status`; its output follows the i3bar protocol.
    pub status_command: Option<String>,
    /// `workspace_command`: replaces the workspace buttons with this program's output.
    pub workspace_command: Option<String>,
    /// `socket_path`: the IPC socket the bar connects to.
    pub socket_path: Option<String>,
    pub mode: BarMode,
    pub hidden_state: BarHiddenState,
    /// `modifier`: held to show a bar in `hide` mode; empty for `off`/`none`.
    pub modifier: Modifiers,
    /// `bindsym buttonN command` (and the deprecated `wheel_up_cmd`/`wheel_down_cmd`).
    pub bindings: Vec<BarBinding>,
    pub position: BarPosition,
    /// `output`: the outputs to show the bar on; empty means all.
    pub outputs: Vec<String>,
    /// `tray_output`: outputs to show the tray on, in order of preference (`primary` and `none` are special).
    pub tray_outputs: Vec<String>,
    /// `tray_padding` in pixels.
    pub tray_padding: u32,
    /// `font`; after loading, bars without one get the global `font`.
    pub font: Option<String>,
    /// `separator_symbol` between status blocks; `None` draws a line.
    pub separator_symbol: Option<String>,
    /// `workspace_buttons`.
    pub workspace_buttons: bool,
    /// `workspace_min_width` in pixels.
    pub workspace_min_width: u32,
    pub strip_workspace_numbers: bool,
    pub strip_workspace_name: bool,
    /// `binding_mode_indicator`: show the current binding mode.
    pub binding_mode_indicator: bool,
    pub verbose: bool,
    /// `height` in pixels; 0 derives it from the font.
    pub height: u32,
    pub padding: BarPadding,
    pub colors: BarColors,
}

impl Default for BarConfig {
    /// What `cfg_bar_start` sets up.
    fn default() -> BarConfig {
        BarConfig {
            id: String::new(),
            i3bar_command: None,
            status_command: None,
            workspace_command: None,
            socket_path: None,
            mode: BarMode::Dock,
            hidden_state: BarHiddenState::Hide,
            modifier: Modifiers::MOD4,
            bindings: Vec::new(),
            position: BarPosition::Bottom,
            outputs: Vec::new(),
            tray_outputs: Vec::new(),
            tray_padding: 2,
            font: None,
            separator_symbol: None,
            workspace_buttons: true,
            workspace_min_width: 0,
            strip_workspace_numbers: false,
            strip_workspace_name: false,
            binding_mode_indicator: true,
            verbose: false,
            height: 0,
            padding: BarPadding::default(),
            colors: BarColors::default(),
        }
    }
}

/// `mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarMode {
    /// Always visible, reserving space.
    Dock,
    /// Shown over windows while the modifier is held or a workspace is urgent.
    Hide,
    /// Never shown.
    Invisible,
}

/// `hidden_state`: in `hide` mode, whether the bar is currently forced visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarHiddenState {
    Hide,
    Show,
}

/// `position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarPosition {
    Bottom,
    Top,
}

/// `bindsym [--release] buttonN command` inside a bar block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarBinding {
    pub button: u32,
    pub release: bool,
    pub command: String,
}

/// `padding` around the bar contents in pixels, given like CSS (`padding 2 4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarPadding {
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub left: u32,
}

/// One `colors { <class> border background [text] }` entry. The old two-color syntax (`text background`) leaves
/// `border` unset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarColorClass {
    pub border: Option<Color>,
    pub background: Option<Color>,
    pub text: Option<Color>,
}

/// The `colors { … }` block. Unset colors are left to the bar program: i3bar falls back to its built-in colors,
/// the `focused_*` ones to their unfocused counterparts and `binding_mode` to `urgent_workspace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarColors {
    pub background: Option<Color>,
    pub statusline: Option<Color>,
    pub separator: Option<Color>,
    /// Used on the output that has focus.
    pub focused_background: Option<Color>,
    pub focused_statusline: Option<Color>,
    pub focused_separator: Option<Color>,
    /// The focused workspace.
    pub focused_workspace: BarColorClass,
    /// The visible but unfocused workspace of another output.
    pub active_workspace: BarColorClass,
    pub inactive_workspace: BarColorClass,
    pub urgent_workspace: BarColorClass,
    /// The binding mode indicator.
    pub binding_mode: BarColorClass,
}

/// Clamps a size from the config to the unsigned range i3 stores it in.
fn unsigned(n: i64) -> u32 {
    n.clamp(0, i64::from(u32::MAX)) as u32
}

impl BarConfig {
    /// Applies a `cfg_bar_*` call (other than `cfg_bar_start`/`cfg_bar_finish`) to this bar.
    pub(super) fn apply(&mut self, call: &Call, problems: &mut Vec<Problem>) {
        let text = |i: usize| str_arg(call, i).unwrap_or_default().to_string();
        let number = |i: usize| long_arg(call, i);
        match call.func {
            "cfg_bar_font" => self.font = Some(text(0)),
            "cfg_bar_separator_symbol" => self.separator_symbol = Some(text(0)),
            "cfg_bar_mode" => {
                self.mode = match str_arg(call, 0) {
                    Some("dock") => BarMode::Dock,
                    Some("hide") => BarMode::Hide,
                    _ => BarMode::Invisible,
                }
            }
            "cfg_bar_hidden_state" => {
                self.hidden_state =
                    if str_arg(call, 0) == Some("hide") { BarHiddenState::Hide } else { BarHiddenState::Show }
            }
            "cfg_bar_id" => self.id = text(0),
            "cfg_bar_output" => self.outputs.push(kernel_name(&text(0))),
            "cfg_bar_verbose" => self.verbose = boolstr(&text(0)),
            "cfg_bar_height" => self.height = unsigned(number(0)),
            "cfg_bar_padding_one" => {
                let all = unsigned(number(0));
                self.padding = BarPadding { top: all, right: all, bottom: all, left: all };
            }
            "cfg_bar_padding_two" => {
                let (vertical, horizontal) = (unsigned(number(0)), unsigned(number(1)));
                self.padding = BarPadding { top: vertical, right: horizontal, bottom: vertical, left: horizontal };
            }
            "cfg_bar_padding_three" => {
                let (top, horizontal, bottom) = (unsigned(number(0)), unsigned(number(1)), unsigned(number(2)));
                self.padding = BarPadding { top, right: horizontal, bottom, left: horizontal };
            }
            "cfg_bar_padding_four" => {
                let [top, right, bottom, left] = [0, 1, 2, 3].map(|i| unsigned(number(i)));
                self.padding = BarPadding { top, right, bottom, left };
            }
            "cfg_bar_modifier" => self.modifier = Modifiers::from_names(str_arg(call, 0).unwrap_or_default()),
            "cfg_bar_wheel_up_cmd" | "cfg_bar_wheel_down_cmd" => {
                let (button, name) = if call.func == "cfg_bar_wheel_up_cmd" { (4, "up") } else { (5, "down") };
                let command = text(0);
                problems.push(Problem::Warning(format!(
                    "'wheel_{name}_cmd' is deprecated, use 'bindsym button{button} {command}' instead"
                )));
                self.add_binding(&format!("button{button}"), false, command, problems);
            }
            "cfg_bar_bindsym" => self.add_binding(&text(0), str_arg(call, 1).is_some(), text(2), problems),
            "cfg_bar_position" => {
                self.position = if str_arg(call, 0) == Some("top") { BarPosition::Top } else { BarPosition::Bottom }
            }
            "cfg_bar_i3bar_command" => self.i3bar_command = Some(text(0)),
            "cfg_bar_color" => self.set_color_class(call, problems),
            "cfg_bar_socket_path" => self.socket_path = Some(text(0)),
            "cfg_bar_tray_output" => self.tray_outputs.push(kernel_name(&text(0))),
            "cfg_bar_tray_padding" => self.tray_padding = unsigned(number(0)),
            "cfg_bar_color_single" => {
                let color = Some(Color::from_config(&text(1), problems));
                let colors = &mut self.colors;
                match str_arg(call, 0) {
                    Some("background") => colors.background = color,
                    Some("separator") => colors.separator = color,
                    Some("statusline") => colors.statusline = color,
                    Some("focused_background") => colors.focused_background = color,
                    Some("focused_separator") => colors.focused_separator = color,
                    _ => colors.focused_statusline = color,
                }
            }
            "cfg_bar_status_command" => self.status_command = Some(text(0)),
            "cfg_bar_workspace_command" => self.workspace_command = Some(text(0)),
            "cfg_bar_binding_mode_indicator" => self.binding_mode_indicator = boolstr(&text(0)),
            "cfg_bar_workspace_buttons" => self.workspace_buttons = boolstr(&text(0)),
            "cfg_bar_workspace_min_width" => self.workspace_min_width = unsigned(number(0)),
            "cfg_bar_strip_workspace_numbers" => self.strip_workspace_numbers = boolstr(&text(0)),
            "cfg_bar_strip_workspace_name" => self.strip_workspace_name = boolstr(&text(0)),
            other => problems.push(Problem::Warning(format!("unsupported bar directive {other}, ignoring it"))),
        }
    }

    /// `bar_configure_binding`: only `buttonN` can be bound, once per button and press/release.
    fn add_binding(&mut self, button: &str, release: bool, command: String, problems: &mut Vec<Problem>) {
        let Some(number) = strip_prefix_ignore_case(button, "button").map(atoi) else {
            problems.push(Problem::Error(format!("bindings for a bar can only be mouse bindings, not \"{button}\"")));
            return;
        };
        if number < 1 {
            problems.push(Problem::Error(format!("button \"{button}\" is not in the format 'buttonX'")));
            return;
        }
        let button = unsigned(number);
        if self.bindings.iter().any(|b| b.button == button && b.release == release) {
            problems.push(Problem::Error(format!("command for button{button} was already specified, ignoring")));
            return;
        }
        self.bindings.push(BarBinding { button, release, command });
    }

    /// `cfg_bar_color`: `<class> border background text`, or the old `<class> text background`.
    fn set_color_class(&mut self, call: &Call, problems: &mut Vec<Problem>) {
        let mut color = |i: usize| str_arg(call, i).map(|value| Color::from_config(value, problems));
        let (first, second, third) = (color(1), color(2), color(3));
        let colors = &mut self.colors;
        let class = match str_arg(call, 0) {
            Some("focused_workspace") => &mut colors.focused_workspace,
            Some("active_workspace") => &mut colors.active_workspace,
            Some("inactive_workspace") => &mut colors.inactive_workspace,
            Some("urgent_workspace") => &mut colors.urgent_workspace,
            Some("binding_mode") => &mut colors.binding_mode,
            _ => return,
        };
        if third.is_some() {
            class.border = first;
            class.background = second;
            class.text = third;
        } else {
            class.background = second;
            class.text = first;
        }
    }
}
