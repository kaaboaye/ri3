use std::time::Duration;

use super::*;
use crate::criteria::{Pattern, WindowMode};

fn load(text: &str) -> LoadResult {
    Config::from_str(text, "<test>")
}

/// Loads a config that must not produce errors or warnings.
fn clean(text: &str) -> Config {
    let result = load(text);
    assert!(result.errors.is_empty(), "errors: {:#?}", result.errors);
    assert!(result.warnings.is_empty(), "warnings: {:#?}", result.warnings);
    result.config
}

fn error_messages(result: &LoadResult) -> Vec<(Option<usize>, String)> {
    result
        .errors
        .iter()
        .map(|error| match error {
            LoadError::Syntax { error, .. } => (Some(error.line), error.message.clone()),
            LoadError::Semantic(d) => (d.line, d.message.clone()),
        })
        .collect()
}

fn warning_messages(result: &LoadResult) -> Vec<(Option<usize>, String)> {
    result.warnings.iter().map(|d| (d.line, d.message.clone())).collect()
}

#[test]
fn defaults_are_i3_defaults() {
    let config = clean("");
    assert_eq!(config, Config::default());
    assert_eq!(config.modes.len(), 1);
    assert_eq!(config.modes[0].name, DEFAULT_MODE);
    assert_eq!(config.default_border, Border { style: BorderStyle::Normal, width: 2 });
    assert!(config.tearing_on_input);
    assert!(!config.immediate_resize);
    assert!(config.system_controls);
    assert!(config.show_marks && config.focus_follows_mouse);
    assert_eq!(config.focus_wrapping, FocusWrapping::On);
    assert_eq!(config.tiling_drag, TilingDrag::Modifier);
    assert_eq!(config.tiling_drag_swap_modifier, Modifiers::SHIFT);
    assert_eq!(config.force_display_urgency_hint, Duration::from_millis(500));
    assert_eq!(config.colors.focused.border.to_string(), "#4c7899");
    assert_eq!(config.colors.unfocused.child_border.to_string(), "#222222");
}

#[test]
fn sandboxed_apps_get_what_is_allowed() {
    let config = clean("sandbox_allow org.example.Panel layer_shell\nsandbox_allow org.example.Panel windows\n");
    let allowed = [("org.example.Panel".to_string(), "layer_shell".to_string()), ("org.example.Panel".into(), "windows".into())];
    assert_eq!(config.sandbox_allow, allowed);
    let result = load("sandbox_allow org.example.Panel everything\n");
    assert_eq!(error_messages(&result).len(), 1, "{:?}", error_messages(&result));
}

#[test]
fn simple_directives() {
    let config = clean(
        "font pango:DejaVu Sans Mono 10
exec --no-startup-id nm-applet
exec_always ~/bin/setup
default_border pixel 3
default_floating_border none
hide_edge_borders smart
smart_gaps inverse_outer
floating_modifier Mod4+Shift
floating_minimum_size 10 x 20
floating_maximum_size -1 x -1
default_orientation vertical
workspace_layout stacking
tearing_on_input disabled
immediate_resize enabled
system_controls disabled
focus_follows_mouse no
mouse_warping none
focus_wrapping workspace
workspace_auto_back_and_forth yes
force_display_urgency_hint 1500 ms
focus_on_window_activation urgent
title_align center
show_marks no
popup_during_fullscreen leave_fullscreen
tiling_drag titlebar
tiling_drag swap_modifier Ctrl
ipc_socket ~/.ri3/ipc.sock
ipc_kill_timeout 2500
",
    );
    assert_eq!(config.font.as_deref(), Some("pango:DejaVu Sans Mono 10"));
    assert_eq!(config.exec, [Exec { command: "nm-applet".into(), no_startup_id: true }]);
    assert_eq!(config.exec_always, [Exec { command: "~/bin/setup".into(), no_startup_id: false }]);
    assert_eq!(config.default_border, Border { style: BorderStyle::Pixel, width: 3 });
    assert_eq!(config.default_floating_border, Border { style: BorderStyle::None, width: 0 });
    assert_eq!(config.hide_edge_borders, HideEdgeBorders::Smart);
    assert_eq!(config.smart_gaps, SmartGaps::InverseOuter);
    assert_eq!(config.floating_modifier, Modifiers::MOD4 | Modifiers::SHIFT);
    assert_eq!(config.floating_minimum_size, Size { width: 10, height: 20 });
    assert_eq!(config.floating_maximum_size, Size { width: -1, height: -1 });
    assert_eq!(config.default_orientation, DefaultOrientation::Vertical);
    assert_eq!(config.workspace_layout, WorkspaceLayout::Stacked);
    assert!(!config.tearing_on_input);
    assert!(config.immediate_resize);
    assert!(!config.system_controls);
    assert!(!config.focus_follows_mouse);
    assert_eq!(config.mouse_warping, MouseWarping::None);
    assert_eq!(config.focus_wrapping, FocusWrapping::Workspace);
    assert!(config.workspace_auto_back_and_forth);
    assert_eq!(config.force_display_urgency_hint, Duration::from_millis(1500));
    assert_eq!(config.focus_on_window_activation, FocusOnWindowActivation::Urgent);
    assert_eq!(config.title_align, TitleAlign::Center);
    assert!(!config.show_marks);
    assert_eq!(config.popup_during_fullscreen, PopupDuringFullscreen::LeaveFullscreen);
    assert_eq!(config.tiling_drag, TilingDrag::Titlebar);
    assert_eq!(config.tiling_drag_swap_modifier, Modifiers::CONTROL);
    assert_eq!(config.ipc_socket.as_deref(), Some("~/.ri3/ipc.sock"));
    assert_eq!(config.ipc_kill_timeout, Duration::from_millis(2500));
}

#[test]
fn border_variants_and_aliases() {
    let config = clean("new_window normal\nnew_float 1pixel\n");
    assert_eq!(config.default_border, Border { style: BorderStyle::Normal, width: 2 });
    assert_eq!(config.default_floating_border, Border { style: BorderStyle::Pixel, width: 1 });
    assert_eq!(clean("default_border pixel\n").default_border, Border { style: BorderStyle::Pixel, width: 2 });
    assert_eq!(clean("default_border normal 5px\n").default_border, Border { style: BorderStyle::Normal, width: 5 });
}

#[test]
fn smart_borders_and_hide_edge_borders() {
    assert_eq!(clean("smart_borders on\n").hide_edge_borders, HideEdgeBorders::Smart);
    assert_eq!(clean("smart_borders no_gaps\n").hide_edge_borders, HideEdgeBorders::SmartNoGaps);
    assert_eq!(clean("hide_edge_borders yes\n").hide_edge_borders, HideEdgeBorders::Vertical);
    let result = load("hide_edge_borders both\nsmart_borders on\n");
    assert_eq!(result.config.hide_edge_borders, HideEdgeBorders::Both);
    assert_eq!(result.warnings.len(), 1);
}

#[test]
fn focus_wrapping_legacy_syntax() {
    assert_eq!(clean("force_focus_wrapping yes\n").focus_wrapping, FocusWrapping::Force);
    assert_eq!(clean("focus_wrapping force\nforce_focus_wrapping no\n").focus_wrapping, FocusWrapping::On);
    assert_eq!(clean("focus_wrapping off\nforce_focus_wrapping no\n").focus_wrapping, FocusWrapping::Off);
}

#[test]
fn gaps_global_and_per_workspace() {
    let config = clean(
        "gaps inner 10
gaps outer 5px
gaps horizontal -2
workspace 1 gaps inner 0
workspace 1 gaps top 7
workspace www gaps vertical 3
workspace WWW output DP-1
",
    );
    assert_eq!(config.gaps, Gaps { inner: 10, top: 5, right: -2, bottom: 5, left: -2 });
    assert_eq!(config.workspaces.len(), 2);
    assert_eq!(config.workspaces[0].name, "1");
    assert_eq!(config.workspaces[0].gaps, WorkspaceGaps { inner: Some(0), top: Some(7), ..WorkspaceGaps::default() });
    assert_eq!(config.workspaces[1].name, "www");
    assert_eq!(config.workspaces[1].gaps, WorkspaceGaps { top: Some(3), bottom: Some(3), ..WorkspaceGaps::default() });
    assert_eq!(config.workspaces[1].outputs, ["DP-1"]);
}

#[test]
fn workspace_outputs() {
    let result = load(
        "workspace 1 output DP-1 HDMI-1
workspace \"2: web\" output eDP-1
workspace 1 output VGA-1 VGA-2
",
    );
    let config = &result.config;
    assert_eq!(config.workspaces[0].outputs, ["DP-1", "HDMI-A-1"]);
    assert_eq!(config.workspaces[1].name, "2: web");
    assert_eq!(config.workspaces[1].outputs, ["eDP-1"]);
    assert_eq!(error_messages(&result), [(Some(3), "duplicate output assignment for workspace \"1\"".into())]);
}

/// Every place that names outputs takes the names X11 drivers give them.
#[test]
fn x11_output_names() {
    let config = clean(
        "workspace 1 output DisplayPort-0 HDMI-1
assign [class=x] output HDMI-A-0
output DisplayPort-2 scale 1.5
output DP-3 position 0 0
bar {
    output DisplayPort-0
    tray_output eDP
}
",
    );
    assert_eq!(config.workspaces[0].outputs, ["DP-1", "HDMI-A-1"]);
    assert_eq!(config.assign[0].target, AssignTarget::Output("HDMI-A-1".into()));
    assert_eq!(config.outputs.len(), 1);
    assert_eq!(config.output_config("DP-3", ""), config.outputs[0]);
    assert!(config.outputs[0].scale.is_some() && config.outputs[0].position.is_some());
    assert_eq!(config.bars[0].outputs, ["DP-1"]);
    assert_eq!(config.bars[0].tray_outputs, ["eDP-1"]);
}

#[test]
fn criteria_directives() {
    let config = clean(
        "for_window [class=\"^Firefox$\" floating] border none
assign [instance=\"irc\"] → 3: chat
assign [class=x] workspace number 4
assign [class=y] output HDMI-1
no_focus [window_role=\"pop-up\"]
",
    );
    assert_eq!(config.for_window.len(), 1);
    assert_eq!(config.for_window[0].criteria.class, Some(Pattern::Regex("^Firefox$".into())));
    assert_eq!(config.for_window[0].criteria.window_mode, Some(WindowMode::Floating));
    assert_eq!(config.for_window[0].command, "border none");
    let targets: Vec<&AssignTarget> = config.assign.iter().map(|a| &a.target).collect();
    assert_eq!(
        targets,
        [
            &AssignTarget::Workspace("3: chat".into()),
            &AssignTarget::WorkspaceNumber { number: 4, name: "4".into() },
            &AssignTarget::Output("HDMI-A-1".into()),
        ]
    );
    assert_eq!(config.no_focus.len(), 1);
    assert_eq!(config.no_focus[0].window_role, Some(Pattern::Regex("pop-up".into())));
}

#[test]
fn rejected_criteria_directives() {
    let result = load(
        "for_window [con_id=abc] kill
assign [tiling] 1
assign [class=a] number foo
no_focus [con_id=0]
for_window [title=ok] nop
",
    );
    assert_eq!(
        error_messages(&result),
        [
            (Some(1), "for_window: invalid criteria (invalid con_id), ignoring it".into()),
            (Some(2), "assign: criteria with tiling/floating are not supported, ignoring it".into()),
            (Some(3), "assign: could not parse initial part of \"foo\" as a number, ignoring it".into()),
            (Some(4), "no_focus: empty criteria, ignoring it".into()),
        ]
    );
    assert!(result.config.assign.is_empty() && result.config.no_focus.is_empty());
    assert_eq!(result.config.for_window.len(), 1);
}

#[test]
fn modes_and_bindings() {
    let config = clean(
        "set $mod Mod4
bindsym $mod+Return exec foot
bindsym --release $mod+x --whole-window exec xkill
bindcode Mod1+Control+24 kill
bindsym Mode_switch+a nop
mode --pango_markup \"<b>resize</b>\" {
    bindsym Escape mode default
    # a comment
    bindsym --border button3 nop
}
mode \"empty\" {
}
",
    );
    let names: Vec<&str> = config.modes.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, [DEFAULT_MODE, "<b>resize</b>"], "modes without bindings do not exist");
    let default = &config.modes[0].bindings;
    assert_eq!(default.len(), 4);
    assert_eq!(default[0].input, BindingInput::Keysym("Return".into()));
    assert_eq!(default[0].modifiers, Modifiers::MOD4);
    assert_eq!(default[0].command, "exec foot");
    assert!(default[1].release && default[1].whole_window);
    assert_eq!(default[2].input, BindingInput::Keycode(24));
    assert_eq!(default[2].modifiers, Modifiers::MOD1 | Modifiers::CONTROL);
    assert_eq!(default[3].modifiers, Modifiers::GROUP2);

    let resize = config.mode("<b>resize</b>").unwrap();
    assert!(resize.pango_markup);
    assert_eq!(resize.bindings.len(), 2);
    assert_eq!(resize.bindings[1].input, BindingInput::Button(3));
    assert!(resize.bindings[1].border);
}

#[test]
fn invalid_and_repeated_modes() {
    let result = load(
        "mode \"default\" {
    bindsym a nop
}
mode \"m\" {
    bindsym a nop
}
mode \"m\" {
    bindsym b nop
}
",
    );
    assert_eq!(error_messages(&result).len(), 1);
    assert_eq!(error_messages(&result)[0].0, Some(1));
    assert!(result.config.modes[0].bindings.is_empty(), "bindings of a mode called default are ignored");
    assert_eq!(warning_messages(&result).len(), 1);
    assert_eq!(result.config.mode("m").unwrap().bindings.len(), 2);
}

#[test]
fn duplicate_bindings() {
    let result = load(
        "bindsym Mod4+q kill
bindsym Mod4+Q nop
bindsym --release Mod4+q nop
bindcode 24 nop
bindcode 24 nop
mode \"m\" {
    bindsym a nop
    bindsym a nop
}
",
    );
    let errors = error_messages(&result);
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0], (Some(2), "duplicate binding Mod4+Q in mode \"default\" (already bound to \"kill\")".into()));
    assert_eq!(errors[1].0, Some(5));
    assert_eq!(warning_messages(&result).len(), 1);
    assert_eq!(result.config.modes[0].bindings.len(), 5, "duplicates are kept, like in i3");
}

#[test]
fn colors() {
    let result = load(
        "client.focused #111111 #222222 #333333 #444444 #555555
client.unfocused #111111 #222222 #333333
client.background #123456
client.focused_tab_title #aaaaaa #bbbbbb #cccccc #dddddd
client.urgent #111111 nope #333333
",
    );
    let colors = &result.config.colors;
    assert_eq!(colors.focused.child_border, Color::rgb(0x55, 0x55, 0x55));
    assert_eq!(colors.focused.indicator, Color::rgb(0x44, 0x44, 0x44));
    assert_eq!(colors.unfocused.child_border, Color::rgb(0x22, 0x22, 0x22));
    assert_eq!(colors.unfocused.indicator, ClientColors::default().unfocused.indicator);
    assert_eq!(colors.background, Color::rgb(0x12, 0x34, 0x56));
    assert_eq!(colors.focused_tab_title.unwrap().background, Color::rgb(0xbb, 0xbb, 0xbb));
    assert_eq!(colors.urgent.background, Color::FALLBACK);
    assert_eq!(error_messages(&result), [(Some(5), "invalid color \"nope\", expected #rrggbb or #rrggbbaa".into())]);
    assert_eq!(warning_messages(&result).len(), 1, "focused_tab_title ignores the indicator");
}

#[test]
fn bars() {
    let config = clean(
        "font pango:Sans 9
bar {
    status_command i3status
    position top
    mode hide
    hidden_state show
    modifier none
    output HDMI-1
    output DP-1
    tray_output primary
    tray_padding 4px
    separator_symbol \" | \"
    workspace_buttons no
    workspace_min_width 40
    strip_workspace_numbers yes
    binding_mode_indicator no
    height 30
    padding 2px 4px
    bindsym button4 nop up
    bindsym --release button3 nop menu
    colors {
        background #000000
        focused_statusline #ffffff
        focused_workspace #111111 #222222 #333333
        urgent_workspace #444444 #555555
    }
}
bar {
    id second
    font pango:Mono 12
    modifier Mod1
    i3bar_command ri3bar
    padding 1 2 3 4
}
bar {
}
",
    );
    assert_eq!(config.bars.len(), 3);
    let bar = &config.bars[0];
    assert_eq!(bar.id, "bar-0");
    assert_eq!(bar.status_command.as_deref(), Some("i3status"));
    assert_eq!(bar.position, BarPosition::Top);
    assert_eq!((bar.mode, bar.hidden_state), (BarMode::Hide, BarHiddenState::Show));
    assert_eq!(bar.modifier, Modifiers::NONE);
    assert_eq!(bar.outputs, ["HDMI-A-1", "DP-1"]);
    assert_eq!(bar.tray_outputs, ["primary"]);
    assert_eq!(bar.tray_padding, 4);
    assert_eq!(bar.separator_symbol.as_deref(), Some(" | "));
    assert!(!bar.workspace_buttons && bar.strip_workspace_numbers && !bar.binding_mode_indicator);
    assert_eq!((bar.workspace_min_width, bar.height), (40, 30));
    assert_eq!(bar.padding, BarPadding { top: 2, right: 4, bottom: 2, left: 4 });
    assert_eq!(
        bar.bindings,
        [
            BarBinding { button: 4, release: false, command: "nop up".into() },
            BarBinding { button: 3, release: true, command: "nop menu".into() },
        ]
    );
    assert_eq!(bar.colors.background, Some(Color::rgb(0, 0, 0)));
    assert_eq!(bar.colors.focused_statusline, Some(Color::rgb(0xff, 0xff, 0xff)));
    assert_eq!(bar.colors.focused_workspace.border, Some(Color::rgb(0x11, 0x11, 0x11)));
    assert_eq!(bar.colors.focused_workspace.text, Some(Color::rgb(0x33, 0x33, 0x33)));
    // The old syntax is `text background`.
    assert_eq!(
        bar.colors.urgent_workspace,
        BarColorClass {
            border: None,
            background: Some(Color::rgb(0x55, 0x55, 0x55)),
            text: Some(Color::rgb(0x44, 0x44, 0x44)),
        }
    );
    assert_eq!(bar.font.as_deref(), Some("pango:Sans 9"), "inherits the global font");

    let second = &config.bars[1];
    assert_eq!(second.id, "second");
    assert_eq!(second.font.as_deref(), Some("pango:Mono 12"));
    assert_eq!(second.modifier, Modifiers::MOD1);
    assert_eq!(second.i3bar_command.as_deref(), Some("ri3bar"));
    assert_eq!(second.padding, BarPadding { top: 1, right: 2, bottom: 3, left: 4 });

    let third = &config.bars[2];
    assert_eq!(third.id, "bar-2");
    assert_eq!((third.modifier, third.tray_padding, third.mode), (Modifiers::MOD4, 2, BarMode::Dock));
}

#[test]
fn bar_bindings_errors_and_deprecations() {
    let result = load(
        "bar {
    wheel_up_cmd workspace prev
    bindsym button4 nop
    bindsym Return nop
    bindsym button0 nop
}
",
    );
    let bar = &result.config.bars[0];
    assert_eq!(bar.bindings, [BarBinding { button: 4, release: false, command: "workspace prev".into() }]);
    assert_eq!(warning_messages(&result).len(), 1);
    let lines: Vec<Option<usize>> = error_messages(&result).iter().map(|(line, _)| *line).collect();
    assert_eq!(lines, [Some(3), Some(4), Some(5)]);
}

#[test]
fn x11_only_directives_are_warnings() {
    let result = load("force_xinerama yes\ndisable_randr15 yes\nfake-outputs 1024x768+0+0\nrestart_state /tmp/x\n");
    assert!(result.errors.is_empty());
    assert_eq!(
        warning_messages(&result),
        [
            (Some(1), "force_xinerama only applies to X11, ignoring it".into()),
            (Some(2), "disable_randr15 only applies to X11, ignoring it".into()),
            (Some(3), "fake_outputs only applies to X11, ignoring it".into()),
            (Some(4), "restart_state only applies to X11, ignoring it".into()),
        ]
    );
}

#[test]
fn x11_only_programs_are_warnings() {
    let result = load(
        "exec --no-startup-id numlockx on
exec nm-applet
exec_always xrandr --auto && wallpaper
bindsym Print exec --no-startup-id maim | xclip -selection clipboard -t image/png
bindsym Mod4+o exec loginctl lock-session && xset dpms force off
",
    );
    assert!(result.errors.is_empty());
    let warnings = warning_messages(&result);
    let lines: Vec<(Option<usize>, &str)> =
        warnings.iter().map(|(line, m)| (*line, m.split(" (on ri3:").next().unwrap())).collect();
    assert_eq!(
        lines,
        [
            (Some(1), "numlockx only works on X11, not starting it"),
            (Some(3), "xrandr only works on X11"),
            (Some(4), "maim only works on X11"),
            (Some(5), "xset only works on X11"),
        ]
    );
    assert!(result.config.exec[0].only_x11() && !result.config.exec[1].only_x11());
    assert!(!result.config.exec_always[0].only_x11());
}

#[test]
fn syntax_errors_and_unknown_values() {
    let result =
        load("font pango:x 8\nfrobnicate 1\nfocus_on_window_activation sometimes\nset foo bar\nshow_marks no\n");
    assert_eq!(result.config.font.as_deref(), Some("pango:x 8"));
    assert!(!result.config.show_marks, "loading continues after errors");
    let errors = error_messages(&result);
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(matches!(&result.errors[0], LoadError::Semantic(d) if d.line.is_none()), "invalid set");
    assert!(matches!(&result.errors[1], LoadError::Syntax { file, error } if file == "<test>" && error.line == 2));
    assert_eq!(errors[2].0, Some(3));
}

#[test]
fn line_numbers_count_joined_continuations_like_i3() {
    let result = load("bindsym a \\\n  nop\nclient.focused #1 #2 #3\n");
    assert_eq!(error_messages(&result)[0].0, Some(2));
}

#[test]
fn include_files() {
    let dir = std::env::temp_dir().join(format!("ri3-config-include-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("conf.d")).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "config",
        "set $mod Mod4
include conf.d/*.conf
include config
include ./conf.d/a.conf
include missing.conf
bindsym $mod+b exec $browser
include ~/../ri3\\ no-such-dir/x \"$HOME/../ri3-nope\"/y 'conf.d/late.cfg'
",
    );
    write("conf.d/a.conf", "bindsym $mod+a nop a\nset $browser firefox\nbindsym $mod+Return exec $term\n");
    write("conf.d/b.conf", "set $term foot\nmode \"m\" {\n    bindsym x nop\n}\n");
    write("conf.d/late.cfg", "bindsym $mod+t exec $term\n");

    let result = Config::load(dir.join("config"));
    let real = |name: &str| dir.join(name).canonicalize().unwrap();
    assert_eq!(result.files, [real("config"), real("conf.d/a.conf"), real("conf.d/b.conf"), real("conf.d/late.cfg")]);
    assert!(result.errors.is_empty(), "{:#?}", result.errors);
    let warnings = warning_messages(&result);
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert!(warnings.iter().all(|(line, message)| line.is_some() && message.starts_with("include: skipping")));

    let commands: Vec<&str> = result.config.modes[0].bindings.iter().map(|b| b.command.as_str()).collect();
    // a.conf is read before b.conf sets $term; late.cfg and, unlike in i3, the parent see everything.
    assert_eq!(commands, ["nop a", "exec $term", "exec firefox", "exec foot"]);
    assert_eq!(result.config.mode("m").unwrap().bindings.len(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Where a file sets a variable itself, included files do not change what it means there, like in i3.
#[test]
fn variables_of_included_files() {
    let dir = std::env::temp_dir().join(format!("ri3-config-variables-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write("i3", "set $mod Mod4\nset $term xterm\nbindsym $mod+a exec $term\n");
    write(
        "config",
        "set $term foot
bindsym $mod+x nop too early
include i3
bindsym $mod+b exec $term
mode \"m\" {
    bindsym $mod+c nop
}
",
    );
    let result = Config::load(dir.join("config"));
    assert_eq!(error_messages(&result), [(Some(2), "$mod is not set, ignoring the binding for x".into())]);
    let bindings: Vec<(Modifiers, &str)> =
        result.config.modes[0].bindings.iter().map(|b| (b.modifiers, b.command.as_str())).collect();
    assert_eq!(bindings, [(Modifiers::MOD4, "exec xterm"), (Modifiers::MOD4, "exec foot")]);
    assert_eq!(result.config.mode("m").unwrap().bindings[0].modifiers, Modifiers::MOD4);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A ri3 config around an i3 config: its own bindings win, before and after the `include`.
#[test]
fn bindings_of_the_including_file_win() {
    let dir = std::env::temp_dir().join(format!("ri3-config-override-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    write(
        "config",
        "bindsym Mod4+a nop ri3 a
include i3
bindsym $mod+c nop ri3 c
mode \"m\" {
    bindsym x nop ri3 x
}
",
    );
    write(
        "i3",
        "set $mod Mod4
bindsym $mod+a nop i3 a
bindsym $mod+b nop i3 b
bindsym Mod4+c nop i3 c
mode \"m\" {
    bindsym x nop i3 x
    bindsym y nop i3 y
}
",
    );
    let result = Config::load(dir.join("config"));
    assert!(result.errors.is_empty() && result.warnings.is_empty(), "{result:#?}");
    let commands = |mode: &str| -> Vec<String> {
        result.config.mode(mode).unwrap().bindings.iter().map(|b| b.command.clone()).collect()
    };
    assert_eq!(commands(DEFAULT_MODE), ["nop ri3 a", "nop i3 b", "nop ri3 c"]);
    assert_eq!(commands("m"), ["nop ri3 x", "nop i3 y"]);

    // Within a file, and between two files included side by side, it is i3's error.
    write("config", "include i3\ninclude other\nbindsym Mod4+d nop\nbindsym Mod4+d nop\n");
    write("other", "bindsym Mod4+a nop other\n");
    let messages = error_messages(&Config::load(dir.join("config")));
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages[0].1.contains("Mod4+a") && messages[1].1.contains("Mod4+d"), "{messages:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn include_errors() {
    let result = load("include $(rm -rf /)\n");
    assert_eq!(
        error_messages(&result),
        [(Some(1), "include $(rm -rf /): command substitution is not supported".into())]
    );

    let missing = Config::load("/nonexistent/ri3/config");
    assert_eq!(missing.config, Config::default());
    assert!(matches!(&missing.errors[..], [LoadError::Semantic(d)] if d.file == "/nonexistent/ri3/config"));
    assert!(missing.files.is_empty());
}

#[test]
fn from_str_resolves_includes_next_to_the_named_file() {
    let dir = std::env::temp_dir().join(format!("ri3-config-from-str-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extra"), "show_marks no\n").unwrap();
    let result = Config::from_str("include extra\n", &dir.join("config").display().to_string());
    assert!(!result.config.show_marks);
    assert_eq!(result.files, [dir.join("extra").canonicalize().unwrap()]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn diagnostics_display_with_file_and_line() {
    let result = load("client.focused #1 #2 #3\nfoo\n");
    let shown: Vec<String> = result.errors.iter().map(ToString::to_string).collect();
    assert_eq!(shown[0], "<test>:1: invalid color \"#1\", expected #rrggbb or #rrggbbaa");
    assert!(shown[3].starts_with("<test>:2: Expected one of these tokens:"), "{shown:?}");
}

/// sway's `--inhibited`, on either side of the key like i3's options, and in modes.
#[test]
fn inhibited_bindings() {
    let config = clean(
        "bindsym --inhibited Mod4+Escape shortcuts_inhibitor disable\n\
         bindsym Mod4+x nop\n\
         bindcode --release 24 --inhibited nop\n\
         mode \"m\" {\n  bindsym --inhibited a nop\n}\n",
    );
    let inhibited: Vec<bool> = config.modes.iter().flat_map(|m| &m.bindings).map(|b| b.inhibited).collect();
    assert_eq!(inhibited, [true, false, true, true]);
    assert_eq!(config.modes[0].bindings[0].command, "shortcuts_inhibitor disable");
}
