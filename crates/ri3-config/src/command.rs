//! Commands as typed values: what `i3-msg`, `bindsym … <command>` and `for_window … <command>` run.
//!
//! A command string is a `;`-separated list of commands. Each may start with criteria (`[class="x"]`) and chain
//! several operations on them with `,`: `[class="x"] focus, move left; workspace 2`. [`CommandList::parse`]
//! groups the parser's `cmd_*` calls accordingly and gives every `cmd_*` function of `specs/commands.spec` its
//! own [`Command`] variant. Arguments are normalised the way `i3/src/commands.c` does before touching the tree
//! (defaults of `resize`, workspace numbers, `mark` flags, …); everything that needs the tree is left to the
//! crate that executes commands.

#[cfg(test)]
mod tests;

use crate::config::{BarHiddenState, BarMode, BorderStyle, GapsKind};
use crate::criteria::Criteria;
use crate::output_name::kernel_name;
use crate::parser::{Call, CommandError, parse_command};
use crate::util::{atoi, boolstr, clamp_i32, long_arg, parse_long, str_arg, ws_name_to_number};

/// A parsed command string.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandList {
    /// The `;`-separated commands, in order.
    pub groups: Vec<CommandGroup>,
    /// A syntax error, if any. The groups before it are still valid and i3 runs them; the rest of the string
    /// is not run.
    pub error: Option<CommandError>,
}

/// Operations sharing the same criteria: `[criteria] op, op, …`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandGroup {
    /// The criteria selecting the containers to operate on. `None` (also for an empty `[]`) means the focused
    /// container, except for the few commands that act globally without criteria (e.g. `unmark` removes the
    /// mark everywhere). Criteria with an `error` make i3 fail the operations with "Invalid match".
    pub criteria: Option<Criteria>,
    /// Never empty.
    pub ops: Vec<Command>,
}

impl CommandList {
    /// Parses a command string with i3's grammar.
    pub fn parse(input: &str) -> CommandList {
        let parse = parse_command(input);
        let mut list = CommandList { groups: Vec::new(), error: parse.error };
        let mut group = CommandGroup::default();
        // `move … to output a b c` and `focus output a b` call their function once per output name, then once
        // with none to run.
        let mut outputs = Vec::new();
        for call in &parse.calls {
            match call.func {
                "cmd_criteria_init" => {
                    list.push(std::mem::take(&mut group));
                    outputs.clear();
                }
                "cmd_criteria_add" => {
                    group.criteria.get_or_insert_default().add(str_arg(call, 0).unwrap_or_default(), str_arg(call, 1));
                }
                "cmd_criteria_match_windows" => {
                    if group.criteria.as_ref().is_some_and(|c| c.is_empty() && c.error.is_none()) {
                        group.criteria = None;
                    }
                }
                "cmd_move_con_to_output" | "cmd_focus_output" if str_arg(call, 0).is_some() => {
                    outputs.push(kernel_name(str_arg(call, 0).unwrap_or_default()));
                }
                func => match Command::from_call(call, &mut outputs) {
                    Some(command) => group.ops.push(command),
                    None => {
                        list.error.get_or_insert_with(|| CommandError {
                            message: format!("Unsupported command {func}"),
                            input: input.to_string(),
                            position: "^".repeat(input.len()),
                        });
                        break;
                    }
                },
            }
        }
        list.push(group);
        list
    }

    fn push(&mut self, group: CommandGroup) {
        if !group.ops.is_empty() {
            self.groups.push(group);
        }
    }
}

/// One operation. Variants are named after the i3 function implementing them (`cmd_move_con_to_workspace_name` →
/// [`Command::MoveConToWorkspaceName`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `append_layout <path>`: loads a saved layout (JSON) into the focused workspace. `~` is not expanded yet.
    AppendLayout { path: String },
    /// `bar hidden_state hide|show|toggle [<bar_id>]`; no id means all bars.
    BarHiddenState { state: BarHiddenStateChange, bar_id: Option<String> },
    /// `bar mode dock|hide|invisible|toggle [<bar_id>]`; no id means all bars. `toggle` switches between dock and
    /// hide.
    BarMode { mode: BarModeChange, bar_id: Option<String> },
    /// `bar controls open|close|toggle [<bar_id>]` (ri3 extension): the panel of the bar's controls; no id means the bar
    /// on the focused output.
    BarControls { action: PanelAction, bar_id: Option<String> },
    /// `border normal|pixel|toggle [<width>]`, `border none`, `border 1pixel`. `width: None` uses the configured
    /// default width for the style (or 2 for normal, 1 for pixel); `toggle` cycles normal → pixel → none.
    Border { action: BorderAction, width: Option<i32> },
    /// `debuglog on|off|toggle`.
    Debuglog { action: ToggleAction },
    /// `exec [--no-startup-id] <command>`: runs the command once per matched container.
    Exec { command: String, no_startup_id: bool },
    /// `exit`.
    Exit,
    /// `floating enable|disable|toggle`.
    Floating { action: ToggleAction },
    /// `focus` (needs criteria): focuses the matched container; `focus workspace` shows its workspace instead.
    Focus { workspace: bool },
    /// `focus left|right|up|down|prev|next`. `prev`/`next` move along the parent's orientation.
    FocusDirection { direction: FocusDirection },
    /// `focus parent|child`.
    FocusLevel { level: FocusLevel },
    /// `focus output <output>…`: the first listed output after the current one, cycling (names may also be
    /// `left`, `right`, `up`, `down`, `primary`, `next`, `prev`).
    FocusOutput { outputs: Vec<String> },
    /// `focus prev|next sibling`.
    FocusSibling { direction: SiblingDirection },
    /// `focus tiling|floating|mode_toggle`.
    FocusWindowMode { mode: FocusWindowMode },
    /// `fullscreen [enable|disable|toggle] [global]`; plain `fullscreen` toggles.
    Fullscreen { action: ToggleAction, global: bool },
    /// `gaps inner|outer|horizontal|vertical|top|right|bottom|left current|all set|plus|minus|toggle <px>`.
    Gaps { kind: GapsKind, scope: GapsScope, mode: GapsMode, pixels: i32 },
    /// `global <app_id> <shortcut_id>` (ri3 extension): presses a shortcut the app registered with the GlobalShortcuts
    /// portal. From a key or button binding it stays pressed until that is released.
    Global { app_id: String, shortcut: String },
    /// `kill [window|client]`: `window` closes the window politely, `client` kills its client connection.
    Kill { mode: KillMode },
    /// `layout default|stacked|stacking|tabbed|splitv|splith`.
    Layout { layout: Layout },
    /// `layout toggle [split|all|<layouts…>]`.
    LayoutToggle { toggle: LayoutToggle },
    /// `mark [--add|--replace] [--toggle] <mark>`: needs exactly one matched container.
    Mark { mark: String, mode: MarkMode, toggle: bool },
    /// `mode <name>`: switches the binding mode.
    Mode { name: String },
    /// `move [window|container] [to] mark <mark>`.
    MoveConToMark { mark: String },
    /// `move [window|container] [to] output <output>…` (`workspace: false`) or `move workspace to [output]
    /// <output>…` (`workspace: true`). Outputs are tried like [`Command::FocusOutput`].
    MoveConToOutput { outputs: Vec<String>, workspace: bool },
    /// `move [window|container] [to] workspace next|prev|next_on_output|prev_on_output|current`.
    MoveConToWorkspace { workspace: RelativeWorkspace },
    /// `move [window|container] [to] workspace back_and_forth`.
    MoveConToWorkspaceBackAndForth,
    /// `move [--no-auto-back-and-forth] [window|container] [to] workspace <name>`. Names starting with `__` are
    /// refused by i3.
    MoveConToWorkspaceName { name: String, no_auto_back_and_forth: bool },
    /// `move [--no-auto-back-and-forth] [window|container] [to] workspace number <name>`: the workspace with the
    /// number `name` starts with, or a new one called `name`. `number: None` makes i3 fail the command.
    MoveConToWorkspaceNumber { number: Option<u32>, name: String, no_auto_back_and_forth: bool },
    /// `move left|right|up|down [<amount> [px|ppt]]` (default 10 px; the amount only matters for floating
    /// windows).
    MoveDirection { direction: Direction, amount: i64, unit: Unit },
    /// `move scratchpad`.
    MoveScratchpad,
    /// `move [window|container] [to] [absolute] position center`: centers a floating window on its output, or on
    /// all outputs with `absolute`.
    MoveWindowToCenter { absolute: bool },
    /// `move [window|container] [to] position mouse|cursor|pointer`.
    MoveWindowToMouse,
    /// `move [window|container] [to] [absolute] position <x> [px|ppt] <y> [px|ppt]`: ppt is relative to the
    /// output size.
    MoveWindowToPosition { x: i64, x_unit: Unit, y: i64, y_unit: Unit },
    /// `night_light enable|disable|toggle [<kelvin>]` (ri3 extension): warmer colors on all monitors.
    NightLight { action: ToggleAction, kelvin: Option<u32> },
    /// `nop [<comment>]`: does nothing.
    Nop { comment: Option<String> },
    /// `output <name|*> power on|off|toggle` (ri3 extension, sway's syntax; `dpms` is accepted for `power`):
    /// turns monitors off or on without changing the layout.
    OutputPower { output: String, power: ToggleAction },
    /// `shortcuts_inhibitor enable|disable` (ri3 extension, sway's syntax): whether the window gets the keys of key
    /// bindings when it asks for them, like a remote desktop does.
    ShortcutsInhibitor { enable: bool },
    /// `open`: opens an empty placeholder container.
    Open,
    /// `reload`: reloads the config.
    Reload,
    /// `rename workspace [<old_name>] to <new_name>`; no old name renames the focused workspace.
    RenameWorkspace { old_name: Option<String>, new_name: String },
    /// `resize grow|shrink <direction> [<px> [px]] [or <ppt> [ppt]]`. Without amounts i3 uses 10 px or 10 ppt;
    /// with only px, ppt is 0. Tiling containers use `ppt` unless it is 0, floating windows use `px`.
    Resize { way: ResizeWay, direction: ResizeDirection, px: i64, ppt: i64 },
    /// `resize set [width] <width> [px|ppt] [height] <height> [px|ppt]`; a size of 0 keeps that dimension and
    /// negative sizes make i3 fail the command.
    ResizeSet { width: i64, width_unit: Unit, height: i64, height_unit: Unit },
    /// `restart`: in i3 an in-place restart; there is no such thing for a compositor.
    Restart,
    /// `scratchpad show`.
    ScratchpadShow,
    /// `shmlog <size>|toggle|on|off`: i3's shared memory debug log.
    Shmlog { argument: ShmlogArgument },
    /// `split h|v|t|horizontal|vertical|toggle`.
    Split { direction: SplitDirection },
    /// `stay_awake enable|disable|toggle` (ri3 extension): idle timeouts do not pass while it is on.
    StayAwake { action: ToggleAction },
    /// `sticky enable|disable|toggle`.
    Sticky { action: ToggleAction },
    /// `swap [container] [with] id|con_id|mark <arg>`.
    Swap { target: SwapTarget },
    /// `title_format <format>`; `None` for `%title`, which restores the plain title.
    TitleFormat { format: Option<String> },
    /// `title_window_icon yes|no|toggle [<padding>]`, `title_window_icon padding <px>`.
    TitleWindowIcon { icon: TitleWindowIcon },
    /// `unmark [<mark>]`; no mark removes all marks. Without criteria it applies to all containers.
    Unmark { mark: Option<String> },
    /// `workspace next|prev|next_on_output|prev_on_output`.
    Workspace { workspace: RelativeWorkspace },
    /// `workspace back_and_forth`.
    WorkspaceBackAndForth,
    /// `workspace [--no-auto-back-and-forth] <name>`. Names starting with `__` are refused by i3.
    WorkspaceName { name: String, no_auto_back_and_forth: bool },
    /// `workspace [--no-auto-back-and-forth] number <name>`: like
    /// [`Command::MoveConToWorkspaceNumber`].
    WorkspaceNumber { number: Option<u32>, name: String, no_auto_back_and_forth: bool },
}

/// `enable`/`disable`/`toggle` (`on`/`off`/`toggle` for `debuglog`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleAction {
    Enable,
    Disable,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// A length unit: pixels, or percentage points of the parent (or output).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Px,
    Ppt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarHiddenStateChange {
    Set(BarHiddenState),
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    Open,
    Close,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarModeChange {
    Set(BarMode),
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderAction {
    Set(BorderStyle),
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDirection {
    Left,
    Right,
    Up,
    Down,
    Prev,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusLevel {
    Parent,
    Child,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiblingDirection {
    Prev,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusWindowMode {
    Tiling,
    Floating,
    ModeToggle,
}

/// Whether `gaps` changes the focused workspace or the global value (resetting all workspaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapsScope {
    Current,
    All,
}

/// How `gaps` changes the value: `toggle` switches between 0 and the given size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapsMode {
    Set,
    Plus,
    Minus,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillMode {
    Window,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// The last split layout of the container.
    Default,
    Stacked,
    Tabbed,
    SplitV,
    SplitH,
}

/// What `layout toggle` cycles through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutToggle {
    /// `layout toggle` / `layout toggle default`: stacked → tabbed → last split layout → stacked.
    Default,
    /// `layout toggle all`: stacked → tabbed → splith → splitv → stacked.
    All,
    /// `layout toggle split` or a space-separated list like `layout toggle tabbed splith`: the next layout of
    /// the list after the current one (the first if the current is not listed). Unknown names are skipped; a
    /// single word that is none of `split`/`all`/`default` gives an empty list, which does nothing.
    Cycle(Vec<ToggleLayout>),
}

/// An entry of a `layout toggle` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleLayout {
    /// The other split orientation, or the last split layout if the container is not split.
    Split,
    Stacked,
    Tabbed,
    SplitV,
    SplitH,
}

/// `mark --add` keeps the container's other marks, `--replace` (the default) removes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkMode {
    Replace,
    Add,
}

/// A workspace relative to the focused one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelativeWorkspace {
    Next,
    Prev,
    NextOnOutput,
    PrevOnOutput,
    /// Only for `move … workspace current`.
    Current,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeWay {
    Grow,
    Shrink,
}

/// Which edge `resize` moves. `width` and `height` resize symmetrically for tiling containers; for floating
/// windows they move the right and bottom edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeDirection {
    Up,
    Down,
    Left,
    Right,
    Width,
    Height,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmlogArgument {
    Toggle,
    On,
    Off,
    /// A new log size in bytes; `None` if it does not parse, which makes i3 fail the command.
    Size(Option<i64>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
    /// The opposite of the parent's orientation.
    Toggle,
}

/// What `swap` swaps the matched container with. Ids that do not parse are `None` and make i3 fail the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwapTarget {
    /// `swap with id <window>`: an X11 window id.
    WindowId(Option<u64>),
    /// `swap with con_id <id>`.
    ConId(Option<u64>),
    /// `swap with mark <mark>`.
    Mark(String),
}

/// `title_window_icon`: whether to show the window icon in the title bar, and its padding in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleWindowIcon {
    /// `yes` (padding 0) or `padding <px>`.
    On {
        padding: i32,
    },
    Off,
    /// `toggle [<px>]`: turns it off, or on with the given padding (or the padding it had before when 0).
    Toggle {
        padding: i32,
    },
}

impl Command {
    /// Converts one `cmd_*` call. `outputs` holds the output names collected for `cmd_move_con_to_output` and
    /// `cmd_focus_output`. `None` for functions the spec does not have.
    fn from_call(call: &Call, outputs: &mut Vec<String>) -> Option<Command> {
        let text = |i: usize| str_arg(call, i).unwrap_or_default().to_string();
        let optional = |i: usize| str_arg(call, i).map(str::to_string);
        let is = |i: usize, value: &str| str_arg(call, i) == Some(value);
        let unit = |i: usize| if is(i, "ppt") { Unit::Ppt } else { Unit::Px };
        let toggle_action = |i: usize| match str_arg(call, i) {
            Some("enable" | "on") => ToggleAction::Enable,
            Some("disable" | "off") => ToggleAction::Disable,
            _ => ToggleAction::Toggle,
        };
        let direction = |i: usize| match str_arg(call, i) {
            Some("left") => Direction::Left,
            Some("right") => Direction::Right,
            Some("up") => Direction::Up,
            _ => Direction::Down,
        };
        let relative_workspace = |i: usize| match str_arg(call, i) {
            Some("next") => RelativeWorkspace::Next,
            Some("prev") => RelativeWorkspace::Prev,
            Some("next_on_output") => RelativeWorkspace::NextOnOutput,
            Some("prev_on_output") => RelativeWorkspace::PrevOnOutput,
            _ => RelativeWorkspace::Current,
        };
        let no_auto_back_and_forth = str_arg(call, 1).is_some();

        Some(match call.func {
            "cmd_append_layout" => Command::AppendLayout { path: text(0) },
            "cmd_bar_hidden_state" => Command::BarHiddenState {
                state: match str_arg(call, 0) {
                    Some("hide") => BarHiddenStateChange::Set(BarHiddenState::Hide),
                    Some("show") => BarHiddenStateChange::Set(BarHiddenState::Show),
                    _ => BarHiddenStateChange::Toggle,
                },
                bar_id: optional(1),
            },
            "cmd_bar_controls" => Command::BarControls {
                action: match str_arg(call, 0) {
                    Some("open") => PanelAction::Open,
                    Some("close") => PanelAction::Close,
                    _ => PanelAction::Toggle,
                },
                bar_id: optional(1),
            },
            "cmd_bar_mode" => Command::BarMode {
                mode: match str_arg(call, 0) {
                    Some("dock") => BarModeChange::Set(BarMode::Dock),
                    Some("hide") => BarModeChange::Set(BarMode::Hide),
                    Some("invisible") => BarModeChange::Set(BarMode::Invisible),
                    _ => BarModeChange::Toggle,
                },
                bar_id: optional(1),
            },
            "cmd_border" => {
                let action = match str_arg(call, 0) {
                    Some("normal") => BorderAction::Set(BorderStyle::Normal),
                    Some("pixel") => BorderAction::Set(BorderStyle::Pixel),
                    Some("none") => BorderAction::Set(BorderStyle::None),
                    _ => BorderAction::Toggle,
                };
                let width = long_arg(call, 1);
                Command::Border { action, width: (width >= 0).then(|| clamp_i32(width)) }
            }
            "cmd_debuglog" => Command::Debuglog { action: toggle_action(0) },
            "cmd_exec" => Command::Exec { command: text(1), no_startup_id: str_arg(call, 0).is_some() },
            "cmd_exit" => Command::Exit,
            "cmd_floating" => Command::Floating { action: toggle_action(0) },
            "cmd_focus" => Command::Focus { workspace: long_arg(call, 0) != 0 },
            "cmd_focus_direction" => Command::FocusDirection {
                direction: match str_arg(call, 0) {
                    Some("left") => FocusDirection::Left,
                    Some("right") => FocusDirection::Right,
                    Some("up") => FocusDirection::Up,
                    Some("down") => FocusDirection::Down,
                    Some("prev") => FocusDirection::Prev,
                    _ => FocusDirection::Next,
                },
            },
            "cmd_focus_level" => {
                Command::FocusLevel { level: if is(0, "parent") { FocusLevel::Parent } else { FocusLevel::Child } }
            }
            "cmd_focus_output" => Command::FocusOutput { outputs: std::mem::take(outputs) },
            "cmd_focus_sibling" => Command::FocusSibling {
                direction: if is(0, "prev") { SiblingDirection::Prev } else { SiblingDirection::Next },
            },
            "cmd_focus_window_mode" => Command::FocusWindowMode {
                mode: match str_arg(call, 0) {
                    Some("tiling") => FocusWindowMode::Tiling,
                    Some("floating") => FocusWindowMode::Floating,
                    _ => FocusWindowMode::ModeToggle,
                },
            },
            "cmd_fullscreen" => Command::Fullscreen { action: toggle_action(0), global: is(1, "global") },
            "cmd_gaps" => Command::Gaps {
                kind: GapsKind::parse(str_arg(call, 0).unwrap_or_default()).unwrap_or(GapsKind::Inner),
                scope: if is(1, "all") { GapsScope::All } else { GapsScope::Current },
                mode: match str_arg(call, 2) {
                    Some("plus") => GapsMode::Plus,
                    Some("minus") => GapsMode::Minus,
                    Some("toggle") => GapsMode::Toggle,
                    _ => GapsMode::Set,
                },
                pixels: clamp_i32(atoi(str_arg(call, 3).unwrap_or_default())),
            },
            "cmd_global" => Command::Global { app_id: text(0), shortcut: text(1) },
            "cmd_kill" => Command::Kill { mode: if is(0, "client") { KillMode::Client } else { KillMode::Window } },
            "cmd_layout" => Command::Layout {
                layout: match str_arg(call, 0) {
                    Some("stacked" | "stacking") => Layout::Stacked,
                    Some("tabbed") => Layout::Tabbed,
                    Some("splitv") => Layout::SplitV,
                    Some("splith") => Layout::SplitH,
                    _ => Layout::Default,
                },
            },
            "cmd_layout_toggle" => Command::LayoutToggle { toggle: LayoutToggle::parse(str_arg(call, 0)) },
            "cmd_mark" => Command::Mark {
                mark: text(0),
                mode: if str_arg(call, 1).is_none_or(|mode| mode == "--replace") {
                    MarkMode::Replace
                } else {
                    MarkMode::Add
                },
                toggle: str_arg(call, 2).is_some(),
            },
            "cmd_mode" => Command::Mode { name: text(0) },
            "cmd_move_con_to_mark" => Command::MoveConToMark { mark: text(0) },
            "cmd_move_con_to_output" => {
                Command::MoveConToOutput { outputs: std::mem::take(outputs), workspace: long_arg(call, 1) != 0 }
            }
            "cmd_move_con_to_workspace" => Command::MoveConToWorkspace { workspace: relative_workspace(0) },
            "cmd_move_con_to_workspace_back_and_forth" => Command::MoveConToWorkspaceBackAndForth,
            "cmd_move_con_to_workspace_name" => {
                Command::MoveConToWorkspaceName { name: text(0), no_auto_back_and_forth }
            }
            "cmd_move_con_to_workspace_number" => Command::MoveConToWorkspaceNumber {
                number: ws_name_to_number(&text(0)),
                name: text(0),
                no_auto_back_and_forth,
            },
            "cmd_move_direction" => {
                Command::MoveDirection { direction: direction(0), amount: long_arg(call, 1), unit: unit(2) }
            }
            "cmd_move_scratchpad" => Command::MoveScratchpad,
            "cmd_move_window_to_center" => Command::MoveWindowToCenter { absolute: is(0, "absolute") },
            "cmd_move_window_to_mouse" => Command::MoveWindowToMouse,
            "cmd_move_window_to_position" => Command::MoveWindowToPosition {
                x: long_arg(call, 0),
                x_unit: unit(1),
                y: long_arg(call, 2),
                y_unit: unit(3),
            },
            "cmd_night_light" => {
                let kelvin = u32::try_from(long_arg(call, 1)).ok().filter(|&k| k > 0);
                Command::NightLight { action: toggle_action(0), kelvin }
            }
            "cmd_stay_awake" => Command::StayAwake { action: toggle_action(0) },
            "cmd_nop" => Command::Nop { comment: optional(0) },
            "cmd_open" => Command::Open,
            "cmd_output_power" => Command::OutputPower { output: kernel_name(&text(0)), power: toggle_action(1) },
            "cmd_reload" => Command::Reload,
            "cmd_shortcuts_inhibitor" => Command::ShortcutsInhibitor { enable: is(0, "enable") },
            "cmd_rename_workspace" => Command::RenameWorkspace { old_name: optional(0), new_name: text(1) },
            "cmd_resize" => Command::Resize {
                way: if is(0, "shrink") { ResizeWay::Shrink } else { ResizeWay::Grow },
                direction: match str_arg(call, 1) {
                    Some("up") => ResizeDirection::Up,
                    Some("down") => ResizeDirection::Down,
                    Some("left") => ResizeDirection::Left,
                    Some("right") => ResizeDirection::Right,
                    Some("width") => ResizeDirection::Width,
                    _ => ResizeDirection::Height,
                },
                px: long_arg(call, 2),
                ppt: long_arg(call, 3),
            },
            "cmd_resize_set" => Command::ResizeSet {
                width: long_arg(call, 0),
                width_unit: unit(1),
                height: long_arg(call, 2),
                height_unit: unit(3),
            },
            "cmd_restart" => Command::Restart,
            "cmd_scratchpad_show" => Command::ScratchpadShow,
            "cmd_shmlog" => Command::Shmlog {
                argument: match str_arg(call, 0).unwrap_or_default() {
                    "toggle" => ShmlogArgument::Toggle,
                    "on" => ShmlogArgument::On,
                    "off" => ShmlogArgument::Off,
                    size => ShmlogArgument::Size(parse_long(size, 0)),
                },
            },
            "cmd_split" => Command::Split {
                direction: match str_arg(call, 0).and_then(|d| d.chars().next()) {
                    Some('v') => SplitDirection::Vertical,
                    Some('t') => SplitDirection::Toggle,
                    _ => SplitDirection::Horizontal,
                },
            },
            "cmd_sticky" => Command::Sticky { action: toggle_action(0) },
            "cmd_swap" => {
                let id = || parse_long(&text(1), 0).map(|id| id as u64);
                let target = match str_arg(call, 0) {
                    Some("id") => SwapTarget::WindowId(id()),
                    Some("con_id") => SwapTarget::ConId(id()),
                    _ => SwapTarget::Mark(text(1)),
                };
                Command::Swap { target }
            }
            "cmd_title_format" => {
                Command::TitleFormat { format: optional(0).filter(|format| !format.eq_ignore_ascii_case("%title")) }
            }
            "cmd_title_window_icon" => {
                let padding = clamp_i32(long_arg(call, 1));
                let icon = match str_arg(call, 0) {
                    Some("toggle") => TitleWindowIcon::Toggle { padding },
                    Some(enable) if !boolstr(enable) => TitleWindowIcon::Off,
                    _ => TitleWindowIcon::On { padding },
                };
                Command::TitleWindowIcon { icon }
            }
            "cmd_unmark" => Command::Unmark { mark: optional(0) },
            "cmd_workspace" => Command::Workspace { workspace: relative_workspace(0) },
            "cmd_workspace_back_and_forth" => Command::WorkspaceBackAndForth,
            "cmd_workspace_name" => Command::WorkspaceName { name: text(0), no_auto_back_and_forth },
            "cmd_workspace_number" => {
                Command::WorkspaceNumber { number: ws_name_to_number(&text(0)), name: text(0), no_auto_back_and_forth }
            }
            _ => return None,
        })
    }
}

impl LayoutToggle {
    /// Interprets the argument of `layout toggle` like `con_toggle_layout`.
    fn parse(mode: Option<&str>) -> LayoutToggle {
        let mode = mode.unwrap_or("default");
        if mode.eq_ignore_ascii_case("split") || mode.contains(' ') {
            const NAMES: [(&str, ToggleLayout); 6] = [
                ("split", ToggleLayout::Split),
                ("stacked", ToggleLayout::Stacked),
                ("stacking", ToggleLayout::Stacked),
                ("tabbed", ToggleLayout::Tabbed),
                ("splitv", ToggleLayout::SplitV),
                ("splith", ToggleLayout::SplitH),
            ];
            let layout = |token: &str| NAMES.iter().find(|(name, _)| token.eq_ignore_ascii_case(name)).map(|&(_, l)| l);
            LayoutToggle::Cycle(mode.split(' ').filter_map(layout).collect())
        } else if mode.eq_ignore_ascii_case("all") {
            LayoutToggle::All
        } else if mode.eq_ignore_ascii_case("default") {
            LayoutToggle::Default
        } else {
            LayoutToggle::Cycle(Vec::new())
        }
    }
}
