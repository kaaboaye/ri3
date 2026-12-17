//! `assign`, `no_focus` and `for_window` when windows are managed.

use ri3_config::config::{AssignTarget, Assignment};
use ri3_config::criteria::Criteria;

use super::Fixture;
use crate::commands::Effect;
use crate::con::{FloatingState, Owner, WindowInfo};
use crate::settings::Settings;

fn criteria(pairs: &[(&str, &str)]) -> Criteria {
    let mut c = Criteria::default();
    for (ctype, value) in pairs {
        c.add(ctype, Some(value));
    }
    c
}

fn class(name: &str) -> Criteria {
    criteria(&[("class", &format!("^{name}$"))])
}

#[test]
fn assign_to_a_workspace() {
    // 166-assign.t
    let assign = vec![Assignment { criteria: class("foo"), target: AssignTarget::Workspace("2".into()) }];
    let mut f = Fixture::with_settings(Settings { assign, ..Settings::default() });
    let a = f.open("a");
    let foo = f.open("foo");
    assert_eq!(f.focused(), a);
    assert_eq!(f.layout_of(f.ws_named("2")), "foo");
    // Opened on a hidden workspace: urgent.
    assert!(f.tree.get(foo).urgent && f.tree.get(f.ws_named("2")).urgent);
}

#[test]
fn assign_to_a_workspace_number_and_an_output() {
    let assign = vec![
        Assignment { criteria: class("n"), target: AssignTarget::WorkspaceNumber { number: 3, name: "3".into() } },
        Assignment { criteria: class("o"), target: AssignTarget::Output("OUT-2".into()) },
    ];
    let mut f = Fixture::with_settings(Settings { assign, ..Settings::default() });
    f.tree.add_output("OUT-2", crate::rect::Rect::new(1000, 0, 1000, 600), Owner::User);
    f.ok("workspace 3: mail");
    f.open("m");
    f.ok("workspace 1");
    let a = f.open("a");
    f.open("n");
    assert_eq!(f.layout_of(f.ws_named("3: mail")), "m n");
    f.open("o");
    assert_eq!(f.layout_of(f.ws_named("2")), "o");
    assert_eq!(f.focused(), a);
}

#[test]
fn no_focus() {
    // 242-no-focus.t
    let mut f = Fixture::with_settings(Settings { no_focus: vec![class("nf")], ..Settings::default() });
    let a = f.open("a");
    f.open("nf");
    assert_eq!(f.focused(), a);
    // The first window on a workspace is always focused.
    f.ok("workspace 2");
    let nf = f.open("nf");
    assert_eq!(f.focused(), nf);
}

#[test]
fn opens_unfocused() {
    let mut f = Fixture::new();
    let quiet = |f: &mut Fixture| {
        let info = WindowInfo { opens_unfocused: true, ..f.window_info("quiet") };
        f.tree.manage(info)
    };
    // Not even as the first window, and the next one opens beside it as usual.
    let ws = f.focused();
    quiet(&mut f);
    assert_eq!(f.focused(), ws);
    let a = f.open("a");
    assert_eq!(f.layout_of(ws), "quiet a*");
    // Not behind a fullscreen window either, and not by taking the place of an empty container.
    f.ok("fullscreen enable");
    quiet(&mut f);
    f.ok("fullscreen disable");
    assert_eq!(f.focused(), a);
    f.ok("open");
    let empty = f.focused();
    let window = quiet(&mut f);
    assert_ne!(window, empty);
    assert_eq!(f.focused(), empty);
    // A rule decides otherwise.
    f.tree.settings.for_window = vec![(class("quiet"), "focus".into())];
    let window = quiet(&mut f);
    assert_eq!(f.focused(), window);
}

#[test]
fn for_window_runs_commands_on_the_new_window() {
    // 165-for_window.t
    let for_window = vec![
        (class("fl"), "floating enable, mark floater".to_string()),
        (class("ex"), "exec notify-send hi".to_string()),
        (criteria(&[("title", "^renamed$")]), "mark renamed".to_string()),
    ];
    let mut f = Fixture::with_settings(Settings { for_window, ..Settings::default() });
    let fl = f.open("fl");
    assert_eq!(f.tree.get(fl).floating, FloatingState::UserOn);
    assert_eq!(f.tree.get(fl).marks, ["floater"]);
    assert_eq!(f.focused(), fl);

    f.open("ex");
    assert_eq!(
        f.tree.take_effects(),
        [Effect::Exec { command: "notify-send hi".into(), no_startup_id: false, owner: Owner::User }]
    );
    assert!(f.tree.take_effects().is_empty());

    // Rules run again when the class changes, but each rule only once per window.
    f.tree.update_window(fl, |w| w.class = Some("ex".into()));
    assert_eq!(f.tree.take_effects().len(), 1);
    f.tree.update_window(fl, |w| w.class = Some("fl".into()));
    f.tree.update_window(fl, |w| w.class = Some("ex".into()));
    assert!(f.tree.take_effects().is_empty());
}

#[test]
fn for_window_with_tiling_and_floating_criteria() {
    // 271-for_window_tilingfloating.t
    let for_window = vec![
        (criteria(&[("floating", "")]), "mark --add floating".to_string()),
        (criteria(&[("tiling", "")]), "mark --add tiling".to_string()),
    ];
    let mut f = Fixture::with_settings(Settings { for_window, ..Settings::default() });
    let t = f.open("t");
    let d = f.open_floating("d", (100, 100));
    assert_eq!(f.tree.get(t).marks, ["tiling"]);
    assert_eq!(f.tree.get(d).marks, ["floating"]);
    // Making it float runs the rules that did not run yet.
    f.ok("[title=t] floating enable");
    assert_eq!(f.tree.get(t).marks, ["tiling", "floating"]);
}

#[test]
fn for_window_moving_the_window_away_prevents_focus() {
    let for_window = vec![(class("away"), "move to workspace 5".to_string())];
    let mut f = Fixture::with_settings(Settings { for_window, ..Settings::default() });
    let a = f.open("a");
    f.open("away");
    assert_eq!(f.focused(), a);
    assert_eq!(f.layout_of(f.ws_named("5")), "away");
}

#[test]
fn for_window_applies_to_agent_windows_as_the_agent() {
    let for_window = vec![(class("x"), "exec echo".to_string())];
    let mut f = Fixture::with_settings(Settings { for_window, ..Settings::default() });
    f.add_agent_output();
    f.open_as("x", &super::agent());
    assert_eq!(
        f.tree.take_effects(),
        [Effect::Exec { command: "echo".into(), no_startup_id: false, owner: super::agent() }]
    );
}

#[test]
fn rules_with_unsupported_regexes_never_match() {
    let for_window = vec![(criteria(&[("class", "^(?!x).*")]), "kill".to_string())];
    let mut f = Fixture::with_settings(Settings { for_window, ..Settings::default() });
    f.open("a");
    assert!(f.tree.take_effects().is_empty());
}
