use ri3_ipc::EventType;

use super::Fixture;
use crate::con::*;
use crate::rect::Rect;
use crate::settings::Settings;

fn with_workspaces(names: &[&str]) -> Fixture {
    let mut f = Fixture::new();
    for name in names {
        f.ok(&format!("workspace {name}"));
        f.open(&format!("w{name}"));
    }
    f
}

#[test]
fn next_and_prev_go_through_numbers_then_names() {
    // 528-workspace-next-prev-reversed.t, 535-workspace-next-prev.t
    let mut f = with_workspaces(&["1", "mail", "10", "3"]);
    f.ok("workspace 1");
    let mut seen = Vec::new();
    for _ in 0..4 {
        f.ok("workspace next");
        seen.push(f.ws_name());
    }
    assert_eq!(seen, ["3", "10", "mail", "1"]);
    let mut seen = Vec::new();
    for _ in 0..4 {
        f.ok("workspace prev");
        seen.push(f.ws_name());
    }
    assert_eq!(seen, ["mail", "10", "3", "1"]);
}

#[test]
fn next_and_prev_on_output() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.ok("workspace 3");
    f.open("b");
    f.ok("focus output right, workspace 4");
    f.open("c");
    f.ok("focus output left");
    assert_eq!(f.ws_name(), "3");
    f.ok("workspace next_on_output");
    assert_eq!(f.ws_name(), "1");
    f.ok("workspace prev_on_output");
    assert_eq!(f.ws_name(), "3");
    // Across outputs, `next` goes to workspace 4 on OUT-2.
    f.ok("workspace next");
    assert_eq!(f.ws_name(), "4");
}

#[test]
fn back_and_forth() {
    // 176-workspace-baf.t
    let mut f = Fixture::new();
    f.ok("workspace 1, workspace 2, workspace 3");
    f.ok("workspace back_and_forth");
    assert_eq!(f.ws_name(), "2");
    // Without auto back-and-forth, switching to the focused workspace does nothing.
    f.ok("workspace 2");
    assert_eq!(f.ws_name(), "2");
}

#[test]
fn auto_back_and_forth() {
    // 176-workspace-baf.t
    let mut f = Fixture::with_settings(Settings { workspace_auto_back_and_forth: true, ..Settings::default() });
    f.ok("workspace number 5");
    f.ok("open");
    f.ok("workspace number 6");
    f.ok("open");
    f.ok("workspace number 6");
    assert_eq!(f.ws_name(), "5");
    f.ok("rename workspace 5 to 5: foo");
    f.ok("rename workspace 6 to 6: baz");
    assert_eq!(f.ws_name(), "5: foo");
    f.ok("workspace number 6");
    assert_eq!(f.ws_name(), "6: baz");
    f.ok("workspace number 6");
    assert_eq!(f.ws_name(), "5: foo");
    f.ok("workspace --no-auto-back-and-forth 5: foo");
    assert_eq!(f.ws_name(), "5: foo");
}

#[test]
fn back_and_forth_follows_renames() {
    // 176-workspace-baf.t, issue #3694
    let mut f = Fixture::new();
    f.ok("workspace --no-auto-back-and-forth 1");
    f.open("a");
    f.ok("workspace --no-auto-back-and-forth 2");
    f.ok("rename workspace 1 to 3");
    f.ok("workspace back_and_forth");
    assert_eq!(f.ws_name(), "3");
}

#[test]
fn empty_workspaces_close_when_left() {
    // 227-ipc-workspace-empty.t
    let mut f = Fixture::new();
    f.ok("workspace 2");
    f.events();
    f.ok("workspace 3");
    let events = f.events();
    assert!(events.contains(&(EventType::Workspace, "init".into())));
    assert!(events.contains(&(EventType::Workspace, "focus".into())));
    assert!(events.contains(&(EventType::Workspace, "empty".into())));
    assert_eq!(f.workspace_names(), ["3"]);
}

#[test]
fn workspace_number_and_names() {
    // 518-interpret-workspace-numbers.t
    let mut f = Fixture::new();
    f.ok("workspace 3: mail");
    f.open("m");
    f.ok("workspace 1");
    f.ok("workspace number 3");
    assert_eq!(f.ws_name(), "3: mail");
    f.ok("workspace number 4: www");
    assert_eq!(f.ws_name(), "4: www");
    assert_eq!(f.error("workspace number foo"), "Could not parse initial part of \"foo\" as a number.");
    assert_eq!(
        f.error("workspace __i3_scratch"),
        "You cannot switch to the i3-internal workspaces (\"__i3_scratch\")."
    );
    // Workspace names are case-insensitive, like in i3.
    f.ok("workspace MAIL, open, workspace mail");
    assert_eq!(f.ws_name(), "MAIL");
}

#[test]
fn rename_workspace() {
    let mut f = with_workspaces(&["1", "2"]);
    f.ok("rename workspace to 5");
    assert_eq!(f.workspace_names(), ["1", "5"]);
    assert_eq!(f.ws_name(), "5");
    f.ok("rename workspace 1 to 7");
    assert_eq!(f.workspace_names(), ["5", "7"]);
    assert_eq!(f.ws_name(), "5");
    assert_eq!(f.error("rename workspace 5 to 7"), "New workspace \"7\" already exists");
    assert_eq!(f.error("rename workspace 9 to 8"), "Old workspace \"9\" not found");
    assert_eq!(
        f.error("rename workspace to __x"),
        "Cannot rename workspace to \"__x\": names starting with __ are i3-internal."
    );
    // Changing the case of the same workspace is fine.
    f.ok("rename workspace 5 to 5");
    assert!(f.events().contains(&(EventType::Workspace, "rename".into())));
}

#[test]
fn move_workspace_to_output() {
    // 504-move-workspace-to-output.t
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.ok("move workspace to output right");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("1", "a"));
    let out2 = f.tree.output_by_name("OUT-2").unwrap();
    assert_eq!(f.tree.visible_workspace(out2), Some(f.ws()));
    // OUT-1 got a new workspace; the empty workspace 2 that OUT-2 showed is gone.
    assert_eq!(f.workspace_names(), ["3", "1"]);
    f.ok("move workspace to output left");
    // Now OUT-2 needs a new workspace, and the empty workspace 3 is closed.
    assert_eq!(f.workspace_names(), ["1", "2"]);
    assert_eq!(f.ws_name(), "1");
}

#[test]
fn workspace_assigned_to_the_first_output_that_exists() {
    let settings = Settings {
        workspace_outputs: vec![
            ("1".into(), vec!["OUT-3".into(), "OUT-2".into()]),
            ("5: mail".into(), vec!["OUT-9".into()]),
            ("5".into(), vec!["OUT-2".into()]),
        ],
        ..Settings::default()
    };
    let mut f = Fixture::with_settings(settings);
    let output_of = |f: &Fixture, ws: &str| {
        let ws = f.tree.workspace_by_name(ws).unwrap();
        f.tree.get(f.tree.output_of(ws).unwrap()).name().to_string()
    };
    // Neither output of workspace 1 is there.
    f.ok("workspace 1");
    assert_eq!(output_of(&f, "1"), "OUT-1");
    f.open("a");
    f.tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
    assert_eq!(output_of(&f, "1"), "OUT-2");
    f.tree.add_output("OUT-3", Rect::new(2000, 0, 1000, 600), Owner::User);
    assert_eq!(output_of(&f, "1"), "OUT-3");
    // An assignment by name that leads nowhere leaves the one by number.
    f.ok("workspace 5: mail");
    assert_eq!(output_of(&f, "5: mail"), "OUT-2");
}

/// The second monitor of [`Fixture::with_two_outputs`] goes away and comes back.
fn unplug(f: &mut Fixture) {
    let output = f.tree.output_by_name("OUT-2").unwrap();
    f.tree.remove_output(output);
}

fn replug(f: &mut Fixture) -> ConId {
    f.tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User)
}

#[test]
fn workspaces_return_with_their_output() {
    let mut f = Fixture::with_two_outputs();
    f.open("a"); // Workspace 1 on OUT-1.
    f.ok("workspace 2"); // OUT-2 shows it.
    f.open("b");
    f.ok("workspace 3");
    f.open("c");
    f.ok("workspace 4");
    f.open("d");
    f.ok("workspace 3");
    f.ok("workspace 1");

    unplug(&mut f);
    assert_eq!(f.workspace_names(), ["1", "2", "3", "4"]);
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("1", "a"), "focus stays");
    // One the user moved for good while the monitor was away does not return.
    f.ok("workspace 4");
    f.tree.add_output("OUT-3", Rect::new(0, 600, 1000, 600), Owner::User);
    f.ok("move workspace to output OUT-3");
    f.ok("workspace 1");

    let out2 = replug(&mut f);
    let on = |f: &Fixture, ws: &str| f.tree.get(f.tree.output_of(f.ws_named(ws)).unwrap()).name().to_string();
    assert_eq!(["1", "2", "3", "4"].map(|ws| on(&f, ws)), ["OUT-1", "OUT-2", "OUT-2", "OUT-3"]);
    assert_eq!(f.tree.visible_workspace(out2), Some(f.ws_named("3")), "shows what it showed before");
    assert_eq!(f.focused_name(), "a");
}

#[test]
fn focus_stays_visible_when_its_output_goes_away() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.ok("workspace 2");
    f.open("b");
    unplug(&mut f);
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("2", "b"));
    assert!(f.tree.is_visible_workspace(f.ws()), "the focused workspace is on screen");

    // It also keeps the focus on its way back, and OUT-1 shows its own workspace again.
    let out2 = replug(&mut f);
    assert_eq!(f.focused_name(), "b");
    assert_eq!(f.tree.visible_workspace(out2), Some(f.ws_named("2")));
    let out1 = f.tree.output_by_name("OUT-1").unwrap();
    assert_eq!(f.tree.visible_workspace(out1), Some(f.ws_named("1")));
}

#[test]
fn empty_workspaces_do_not_outlive_their_output() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    unplug(&mut f);
    assert_eq!(f.workspace_names(), ["1"], "the empty workspace 2 of OUT-2 is gone");
    assert!(f.events().iter().all(|(_, change)| change != "init"), "no replacements on the dying output");
    replug(&mut f);
    assert_eq!(f.workspace_names(), ["1", "2"]);

    // The one the user is on stays.
    f.ok("workspace 2");
    unplug(&mut f);
    assert_eq!((f.workspace_names(), f.ws_name()), (vec!["1".to_string(), "2".into()], "2".to_string()));
}

#[test]
fn floating_windows_follow_their_output() {
    let mut f = Fixture::with_two_outputs();
    f.ok("workspace 2");
    let dialog = f.open_floating("dialog", (200, 100));
    let frame = f.tree.get(dialog).parent.unwrap();
    f.ok("move position 1100 50");
    let at = |f: &Fixture| (f.tree.get(frame).rect.x, f.tree.get(frame).rect.y);
    assert_eq!(at(&f), (1100, 50));
    unplug(&mut f);
    assert_eq!(at(&f), (100, 50), "at the same place of the remaining output");
    let out2 = replug(&mut f);
    assert_eq!(at(&f), (1100, 50));
    f.tree.set_output_rect(out2, Rect::new(2000, 0, 1000, 600));
    assert_eq!(at(&f), (2100, 50), "also when the output itself moves");
}

#[test]
fn assignments_to_missing_outputs_do_not_count() {
    let assign = |name: &str, outputs: &[&str]| (name.to_string(), outputs.iter().map(|o| o.to_string()).collect());
    // Names from an X driver for outputs that are called OUT-1 and OUT-2 here, with the second workspace's fixed.
    let workspace_outputs = vec![assign("1", &["DisplayPort-0"]), assign("2", &["DisplayPort-2", "OUT-2"])];
    let mut f = Fixture::with_settings(Settings { workspace_outputs, ..Settings::default() });
    assert_eq!(f.workspace_names(), ["1"], "not the first unassigned number");
    f.ok("workspace 2");
    f.open("a");
    let on = |f: &Fixture, ws: &str| f.tree.get(f.tree.output_of(f.ws_named(ws)).unwrap()).name().to_string();
    assert_eq!(on(&f, "2"), "OUT-1");
    f.tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
    assert_eq!(on(&f, "2"), "OUT-2", "moves once one of its outputs appears");
    assert_eq!(f.focused_name(), "a");
}
