//! Loads i3's default configs (`fixtures/i3-etc-config*`, copied from `i3/etc`) and checks the result.

use std::path::PathBuf;

use ri3_config::command::{Command, ResizeDirection, ResizeWay};
use ri3_config::config::{BindingInput, ClientColors, DEFAULT_MODE, Modifiers, TilingDrag};
use ri3_config::{CommandList, Config, LoadResult};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn load(name: &str) -> LoadResult {
    let result = Config::load(fixture(name));
    assert!(result.errors.is_empty(), "errors: {:#?}", result.errors);
    // i3's defaults start one program that only works on X11.
    let warnings: Vec<&str> = result.warnings.iter().map(|w| w.message.as_str()).collect();
    assert_eq!(warnings, ["xss-lock only works on X11, not starting it (on ri3: use swayidle)"]);
    assert_eq!(result.files, [fixture(name).canonicalize().unwrap()]);
    result
}

/// Every bound command must parse without errors.
fn assert_commands_parse(config: &Config) {
    for mode in &config.modes {
        for binding in &mode.bindings {
            let list = CommandList::parse(&binding.command);
            assert_eq!(list.error, None, "command {:?} in mode {}", binding.command, mode.name);
            assert!(!list.groups.is_empty());
        }
    }
}

/// What both default configs share.
fn assert_common(config: &Config) {
    assert_eq!(config.font.as_deref(), Some("pango:monospace 8"));
    assert_eq!(config.floating_modifier, Modifiers::MOD1);
    assert_eq!(config.tiling_drag, TilingDrag::ModifierOrTitlebar);
    assert_eq!(config.colors, ClientColors::default());

    let names: Vec<&str> = config.modes.iter().map(|mode| mode.name.as_str()).collect();
    assert_eq!(names, [DEFAULT_MODE, "resize"]);
    let resize = config.mode("resize").unwrap();
    assert_eq!(resize.bindings.len(), 11);
    assert!(resize.bindings.iter().filter(|b| b.command == "mode \"default\"").count() == 3);
    let shrink = CommandList::parse(&resize.bindings[0].command);
    assert_eq!(
        shrink.groups[0].ops,
        [Command::Resize { way: ResizeWay::Shrink, direction: ResizeDirection::Width, px: 10, ppt: 10 }]
    );

    assert!(config.exec.len() >= 3 && config.exec.iter().take(3).all(|exec| exec.no_startup_id));
    assert_eq!(config.exec[0].command, "dex --autostart --environment i3");

    assert_eq!(config.bars.len(), 1);
    let bar = &config.bars[0];
    assert_eq!(bar.id, "bar-0");
    assert_eq!(bar.status_command.as_deref(), Some("i3status"));
    assert_eq!(bar.font.as_deref(), Some("pango:monospace 8"), "bars inherit the global font");
    assert_eq!(bar.modifier, Modifiers::MOD4);

    assert_commands_parse(config);
}

#[test]
fn default_config() {
    let config = load("i3-etc-config").config;
    assert_common(&config);
    let default = config.mode(DEFAULT_MODE).unwrap();
    assert_eq!(default.bindings.len(), 58);
    let terminal = default.bindings.iter().find(|b| b.command == "exec i3-sensible-terminal").unwrap();
    assert_eq!(terminal.input, BindingInput::Keysym("Return".into()));
    assert_eq!(terminal.modifiers, Modifiers::MOD1);
    let ws1 =
        default.bindings.iter().find(|b| b.input == BindingInput::Keysym("1".into()) && b.modifiers == Modifiers::MOD1);
    let ws1 = CommandList::parse(&ws1.unwrap().command);
    assert_eq!(
        ws1.groups[0].ops,
        [Command::WorkspaceNumber { number: Some(1), name: "1".into(), no_auto_back_and_forth: false }]
    );
    let volume = default.bindings.iter().find(|b| b.input == BindingInput::Keysym("XF86AudioMute".into())).unwrap();
    assert_eq!(
        volume.command,
        "exec --no-startup-id pactl set-sink-mute @DEFAULT_SINK@ toggle && killall -SIGUSR1 i3status"
    );
    assert_eq!(config.exec.len(), 4);
    assert_eq!(config.exec[3].command, "i3-config-wizard");
}

#[test]
fn default_config_with_keycodes() {
    let config = load("i3-etc-config.keycodes").config;
    assert_common(&config);
    let default = config.mode(DEFAULT_MODE).unwrap();
    assert_eq!(default.bindings.len(), 56);
    let terminal = default.bindings.iter().find(|b| b.command == "exec i3-sensible-terminal").unwrap();
    assert_eq!(terminal.input, BindingInput::Keycode(36));
    assert_eq!(terminal.modifiers, Modifiers::MOD1);
    let resize = config.mode("resize").unwrap();
    assert!(resize.bindings.iter().all(|b| matches!(b.input, BindingInput::Keycode(_))));
    let back = resize.bindings.last().unwrap();
    assert_eq!((&back.input, back.modifiers), (&BindingInput::Keycode(27), Modifiers::MOD1));
    assert_eq!(config.exec.len(), 3);
}

/// Every config of i3's parser tests must load without panicking, whatever errors they contain.
#[test]
fn i3_parser_test_configs_never_panic() {
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("i3-config-parser.json")).unwrap()).unwrap();
    for case in json.as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let result = Config::from_str(input, "<test>");
        assert!(!result.config.modes.is_empty());
    }
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("i3-commands-parser.json")).unwrap()).unwrap();
    for case in json.as_array().unwrap() {
        let list = CommandList::parse(case["input"].as_str().unwrap());
        assert!(list.groups.iter().all(|group| !group.ops.is_empty()));
    }
}
