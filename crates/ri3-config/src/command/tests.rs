use std::collections::BTreeSet;

use super::*;
use crate::criteria::{ConId, Pattern};
use crate::parser::commands_spec;

/// The operations of a command string that must parse into a single group without criteria.
fn ops(input: &str) -> Vec<Command> {
    let list = CommandList::parse(input);
    assert_eq!(list.error, None, "{input}");
    assert_eq!(list.groups.len(), 1, "{input}: {list:?}");
    assert_eq!(list.groups[0].criteria, None, "{input}");
    list.groups[0].ops.clone()
}

fn op(input: &str) -> Command {
    let ops = ops(input);
    assert_eq!(ops.len(), 1, "{input}: {ops:?}");
    ops[0].clone()
}

/// One example per `cmd_*` function of the spec, with the command it must become.
fn examples() -> Vec<(&'static str, Command)> {
    use Command as C;
    vec![
        ("append_layout ~/layout.json", C::AppendLayout { path: "~/layout.json".into() }),
        ("bar hidden_state toggle", C::BarHiddenState { state: BarHiddenStateChange::Toggle, bar_id: None }),
        (
            "bar hidden_state show bar-1",
            C::BarHiddenState { state: BarHiddenStateChange::Set(BarHiddenState::Show), bar_id: Some("bar-1".into()) },
        ),
        ("bar mode invisible", C::BarMode { mode: BarModeChange::Set(BarMode::Invisible), bar_id: None }),
        ("bar controls toggle", C::BarControls { action: PanelAction::Toggle, bar_id: None }),
        ("bar controls open top", C::BarControls { action: PanelAction::Open, bar_id: Some("top".into()) }),
        ("night_light toggle", C::NightLight { action: ToggleAction::Toggle, kelvin: None }),
        ("night_light enable 3500", C::NightLight { action: ToggleAction::Enable, kelvin: Some(3500) }),
        ("stay_awake disable", C::StayAwake { action: ToggleAction::Disable }),
        ("bar mode toggle top", C::BarMode { mode: BarModeChange::Toggle, bar_id: Some("top".into()) }),
        ("border pixel 3", C::Border { action: BorderAction::Set(BorderStyle::Pixel), width: Some(3) }),
        ("border normal", C::Border { action: BorderAction::Set(BorderStyle::Normal), width: None }),
        ("border none", C::Border { action: BorderAction::Set(BorderStyle::None), width: Some(0) }),
        ("border 1pixel", C::Border { action: BorderAction::Set(BorderStyle::Pixel), width: Some(1) }),
        ("border toggle", C::Border { action: BorderAction::Toggle, width: None }),
        ("debuglog on", C::Debuglog { action: ToggleAction::Enable }),
        ("exec --no-startup-id foot -e htop", C::Exec { command: "foot -e htop".into(), no_startup_id: true }),
        ("exec \"a b\"", C::Exec { command: "a b".into(), no_startup_id: false }),
        ("exit", C::Exit),
        ("floating toggle", C::Floating { action: ToggleAction::Toggle }),
        ("focus", C::Focus { workspace: false }),
        ("focus workspace", C::Focus { workspace: true }),
        ("focus left", C::FocusDirection { direction: FocusDirection::Left }),
        ("focus next", C::FocusDirection { direction: FocusDirection::Next }),
        ("focus parent", C::FocusLevel { level: FocusLevel::Parent }),
        ("focus child", C::FocusLevel { level: FocusLevel::Child }),
        ("focus output HDMI-A-1 DP-1", C::FocusOutput { outputs: vec!["HDMI-A-1".into(), "DP-1".into()] }),
        ("focus prev sibling", C::FocusSibling { direction: SiblingDirection::Prev }),
        ("focus mode_toggle", C::FocusWindowMode { mode: FocusWindowMode::ModeToggle }),
        ("fullscreen", C::Fullscreen { action: ToggleAction::Toggle, global: false }),
        ("fullscreen enable global", C::Fullscreen { action: ToggleAction::Enable, global: true }),
        ("fullscreen disable", C::Fullscreen { action: ToggleAction::Disable, global: false }),
        (
            "gaps outer current plus 5",
            C::Gaps { kind: GapsKind::Outer, scope: GapsScope::Current, mode: GapsMode::Plus, pixels: 5 },
        ),
        (
            "gaps inner all set 10px",
            C::Gaps { kind: GapsKind::Inner, scope: GapsScope::All, mode: GapsMode::Set, pixels: 10 },
        ),
        ("kill", C::Kill { mode: KillMode::Window }),
        ("kill client", C::Kill { mode: KillMode::Client }),
        ("layout stacking", C::Layout { layout: Layout::Stacked }),
        ("layout splitv", C::Layout { layout: Layout::SplitV }),
        ("layout toggle", C::LayoutToggle { toggle: LayoutToggle::Default }),
        ("layout toggle all", C::LayoutToggle { toggle: LayoutToggle::All }),
        ("layout toggle split", C::LayoutToggle { toggle: LayoutToggle::Cycle(vec![ToggleLayout::Split]) }),
        (
            "layout toggle tabbed bogus SplitH",
            C::LayoutToggle { toggle: LayoutToggle::Cycle(vec![ToggleLayout::Tabbed, ToggleLayout::SplitH]) },
        ),
        ("layout toggle tabbed", C::LayoutToggle { toggle: LayoutToggle::Cycle(vec![]) }),
        ("mark foo", C::Mark { mark: "foo".into(), mode: MarkMode::Replace, toggle: false }),
        ("mark --add --toggle foo", C::Mark { mark: "foo".into(), mode: MarkMode::Add, toggle: true }),
        ("mode \"resize\"", C::Mode { name: "resize".into() }),
        ("move window to mark target", C::MoveConToMark { mark: "target".into() }),
        ("move container to output left", C::MoveConToOutput { outputs: vec!["left".into()], workspace: false }),
        (
            "move workspace to output DP-1 HDMI-A-1",
            C::MoveConToOutput { outputs: vec!["DP-1".into(), "HDMI-A-1".into()], workspace: true },
        ),
        ("move to workspace next_on_output", C::MoveConToWorkspace { workspace: RelativeWorkspace::NextOnOutput }),
        ("move workspace current", C::MoveConToWorkspace { workspace: RelativeWorkspace::Current }),
        ("move workspace back_and_forth", C::MoveConToWorkspaceBackAndForth),
        (
            "move --no-auto-back-and-forth container to workspace www",
            C::MoveConToWorkspaceName { name: "www".into(), no_auto_back_and_forth: true },
        ),
        (
            "move container to workspace number \"3: mail\"",
            C::MoveConToWorkspaceNumber { number: Some(3), name: "3: mail".into(), no_auto_back_and_forth: false },
        ),
        (
            "move to workspace number mail",
            C::MoveConToWorkspaceNumber { number: None, name: "mail".into(), no_auto_back_and_forth: false },
        ),
        ("move left", C::MoveDirection { direction: Direction::Left, amount: 10, unit: Unit::Px }),
        ("move down 20 ppt", C::MoveDirection { direction: Direction::Down, amount: 20, unit: Unit::Ppt }),
        ("move up 5", C::MoveDirection { direction: Direction::Up, amount: 5, unit: Unit::Px }),
        ("move scratchpad", C::MoveScratchpad),
        ("move absolute position center", C::MoveWindowToCenter { absolute: true }),
        ("move position center", C::MoveWindowToCenter { absolute: false }),
        ("move position mouse", C::MoveWindowToMouse),
        ("move position 10 ppt 20 px", C::MoveWindowToPosition { x: 10, x_unit: Unit::Ppt, y: 20, y_unit: Unit::Px }),
        ("move position 10 20", C::MoveWindowToPosition { x: 10, x_unit: Unit::Px, y: 20, y_unit: Unit::Px }),
        ("nop", C::Nop { comment: None }),
        ("nop hello world", C::Nop { comment: Some("hello world".into()) }),
        ("open", C::Open),
        ("reload", C::Reload),
        ("rename workspace to new", C::RenameWorkspace { old_name: None, new_name: "new".into() }),
        ("rename workspace 1 to \"2: b\"", C::RenameWorkspace { old_name: Some("1".into()), new_name: "2: b".into() }),
        ("resize grow width", C::Resize { way: ResizeWay::Grow, direction: ResizeDirection::Width, px: 10, ppt: 10 }),
        (
            "resize shrink left 20 px",
            C::Resize { way: ResizeWay::Shrink, direction: ResizeDirection::Left, px: 20, ppt: 0 },
        ),
        (
            "resize grow up 5 px or 3 ppt",
            C::Resize { way: ResizeWay::Grow, direction: ResizeDirection::Up, px: 5, ppt: 3 },
        ),
        ("resize set 640 480", C::ResizeSet { width: 640, width_unit: Unit::Px, height: 480, height_unit: Unit::Px }),
        (
            "resize set width 50 ppt height 20 ppt",
            C::ResizeSet { width: 50, width_unit: Unit::Ppt, height: 20, height_unit: Unit::Ppt },
        ),
        ("resize set height 300", C::ResizeSet { width: 0, width_unit: Unit::Px, height: 300, height_unit: Unit::Px }),
        ("restart", C::Restart),
        ("scratchpad show", C::ScratchpadShow),
        ("shmlog toggle", C::Shmlog { argument: ShmlogArgument::Toggle }),
        ("shmlog 0x1000", C::Shmlog { argument: ShmlogArgument::Size(Some(4096)) }),
        ("shmlog lots", C::Shmlog { argument: ShmlogArgument::Size(None) }),
        ("split v", C::Split { direction: SplitDirection::Vertical }),
        ("split horizontal", C::Split { direction: SplitDirection::Horizontal }),
        ("split toggle", C::Split { direction: SplitDirection::Toggle }),
        ("sticky enable", C::Sticky { action: ToggleAction::Enable }),
        ("swap container with id 0x400001", C::Swap { target: SwapTarget::WindowId(Some(0x400001)) }),
        ("swap with con_id abc", C::Swap { target: SwapTarget::ConId(None) }),
        ("swap with mark m", C::Swap { target: SwapTarget::Mark("m".into()) }),
        ("title_format <b>%title</b>", C::TitleFormat { format: Some("<b>%title</b>".into()) }),
        ("title_format %TITLE", C::TitleFormat { format: None }),
        ("title_window_icon on", C::TitleWindowIcon { icon: TitleWindowIcon::On { padding: 0 } }),
        ("title_window_icon padding 3px", C::TitleWindowIcon { icon: TitleWindowIcon::On { padding: 3 } }),
        ("title_window_icon no", C::TitleWindowIcon { icon: TitleWindowIcon::Off }),
        ("title_window_icon toggle 2", C::TitleWindowIcon { icon: TitleWindowIcon::Toggle { padding: 2 } }),
        (
            "global org.example.Dictation push to talk",
            C::Global { app_id: "org.example.Dictation".into(), shortcut: "push to talk".into() },
        ),
        ("output * power off", C::OutputPower { output: "*".into(), power: ToggleAction::Disable }),
        ("shortcuts_inhibitor disable", C::ShortcutsInhibitor { enable: false }),
        ("unmark", C::Unmark { mark: None }),
        ("unmark foo", C::Unmark { mark: Some("foo".into()) }),
        ("workspace prev_on_output", C::Workspace { workspace: RelativeWorkspace::PrevOnOutput }),
        ("workspace back_and_forth", C::WorkspaceBackAndForth),
        (
            "workspace --no-auto-back-and-forth web",
            C::WorkspaceName { name: "web".into(), no_auto_back_and_forth: true },
        ),
        ("workspace number 7", C::WorkspaceNumber { number: Some(7), name: "7".into(), no_auto_back_and_forth: false }),
    ]
}

#[test]
fn every_function_becomes_its_command() {
    for (input, expected) in examples() {
        assert_eq!(op(input), expected, "{input}");
    }
}

#[test]
fn examples_cover_every_function_of_the_spec() {
    let spec: BTreeSet<&str> = commands_spec()
        .calls
        .iter()
        .map(|call| call.func.as_str())
        .filter(|func| !func.starts_with("cmd_criteria_"))
        .collect();
    let covered: BTreeSet<&str> = examples()
        .iter()
        .flat_map(|(input, _)| crate::parser::parse_command(input).calls)
        .map(|call| call.func)
        .filter(|func| !func.starts_with("cmd_criteria_"))
        .collect();
    assert_eq!(spec.difference(&covered).collect::<Vec<_>>(), Vec::<&&str>::new());
    assert_eq!(spec.len(), 57);
}

#[test]
fn groups_by_criteria_and_semicolons() {
    let list = CommandList::parse("[class=\"Firefox\" con_id=__focused__] focus, move left; kill; [title=x] nop a");
    assert_eq!(list.error, None);
    assert_eq!(list.groups.len(), 3);

    let first = &list.groups[0];
    let criteria = first.criteria.as_ref().unwrap();
    assert_eq!(criteria.class, Some(Pattern::Regex("Firefox".into())));
    assert_eq!(criteria.con_id, Some(ConId::Focused));
    assert_eq!(
        first.ops,
        [
            Command::Focus { workspace: false },
            Command::MoveDirection { direction: Direction::Left, amount: 10, unit: Unit::Px }
        ]
    );

    assert_eq!(list.groups[1], CommandGroup { criteria: None, ops: vec![Command::Kill { mode: KillMode::Window }] });
    assert_eq!(list.groups[2].criteria.as_ref().unwrap().title, Some(Pattern::Regex("x".into())));
    assert_eq!(list.groups[2].ops, [Command::Nop { comment: Some("a".into()) }]);
}

#[test]
fn new_criteria_after_comma_start_a_new_group() {
    let list = CommandList::parse("kill, [class=a] kill, focus");
    assert_eq!(list.groups.len(), 2);
    assert_eq!(list.groups[0].criteria, None);
    assert_eq!(list.groups[1].ops.len(), 2);
    assert!(list.groups[1].criteria.is_some());
}

#[test]
fn empty_criteria_mean_none_but_invalid_ones_stay() {
    assert_eq!(CommandList::parse("[] kill").groups[0].criteria, None);
    let invalid = CommandList::parse("[con_id=abc] kill");
    assert_eq!(invalid.groups[0].criteria.as_ref().unwrap().error.as_deref(), Some("invalid con_id"));
    // Criteria without operations do nothing.
    assert_eq!(CommandList::parse("[class=a]; kill").groups.len(), 1);
}

#[test]
fn syntax_error_keeps_earlier_operations() {
    let list = CommandList::parse("workspace 1; [class=x] kill, frobnicate; exit");
    let error = list.error.unwrap();
    assert!(error.message.starts_with("Expected one of these tokens:"), "{}", error.message);
    assert_eq!(list.groups.len(), 2);
    assert_eq!(list.groups[0].ops, [Command::WorkspaceName { name: "1".into(), no_auto_back_and_forth: false }]);
    assert_eq!(list.groups[1].ops, [Command::Kill { mode: KillMode::Window }]);
}

#[test]
fn chained_operations_keep_their_own_output_lists() {
    assert_eq!(
        ops("move to output a b, focus output c"),
        [
            Command::MoveConToOutput { outputs: vec!["a".into(), "b".into()], workspace: false },
            Command::FocusOutput { outputs: vec!["c".into()] },
        ]
    );
}

#[test]
fn empty_and_blank_input() {
    assert_eq!(CommandList::parse(""), CommandList::default());
    assert_eq!(CommandList::parse("  ;  "), CommandList::default());
}

#[test]
fn shortcuts_inhibitor_extension() {
    assert_eq!(ops("shortcuts_inhibitor enable"), [Command::ShortcutsInhibitor { enable: true }]);
    let list = CommandList::parse("[class=\"vm\"] shortcuts_inhibitor disable");
    assert_eq!(list.groups[0].ops, [Command::ShortcutsInhibitor { enable: false }]);
    assert!(CommandList::parse("shortcuts_inhibitor").error.is_some());
    assert!(CommandList::parse("shortcuts_inhibitor sometimes").error.is_some());
}

#[test]
fn output_power_extension() {
    assert_eq!(ops("output * power off"), [Command::OutputPower { output: "*".into(), power: ToggleAction::Disable }]);
    assert_eq!(ops("output DP-1 dpms on"), [Command::OutputPower { output: "DP-1".into(), power: ToggleAction::Enable }]);
    assert_eq!(
        ops("output HDMI-A-1 power toggle"),
        [Command::OutputPower { output: "HDMI-A-1".into(), power: ToggleAction::Toggle }]
    );
    assert_eq!(
        ops("focus output DisplayPort-0, move workspace to output HDMI-1 right, output DisplayPort-2 power off"),
        [
            Command::FocusOutput { outputs: vec!["DP-1".into()] },
            Command::MoveConToOutput { outputs: vec!["HDMI-A-1".into(), "right".into()], workspace: true },
            Command::OutputPower { output: "DP-3".into(), power: ToggleAction::Disable },
        ]
    );
    assert!(CommandList::parse("output * power sideways").error.is_some());
    assert!(CommandList::parse("output * mode 1920x1080").error.is_some(), "only power is a runtime command");
}
