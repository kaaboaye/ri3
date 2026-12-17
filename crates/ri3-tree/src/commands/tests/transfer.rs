use super::Fixture;
use crate::settings::Settings;

#[test]
fn move_to_workspace_keeps_focus_on_the_current_workspace() {
    // 132-move-workspace.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("move container to workspace 2");
    assert_eq!((f.ws_name().as_str(), f.layout().as_str()), ("1", "a*"));
    let ws2 = f.ws_named("2");
    assert_eq!(f.layout_of(ws2), "b");
    f.ok("workspace 2");
    assert_eq!(f.layout(), "b*");
    // Moving the focused window makes its new workspace the back-and-forth target, like in i3.
    f.ok("workspace 1");
    f.ok("move container to workspace 3");
    f.ok("workspace back_and_forth");
    assert_eq!(f.ws_name(), "3");
}

#[test]
fn move_to_workspace_number_and_relative() {
    let mut f = Fixture::new();
    f.open("a");
    f.ok("workspace 2");
    f.open("x");
    f.ok("workspace 3: mail");
    f.open("m");
    f.ok("workspace 1");
    f.open("b");
    f.ok("move to workspace number 3");
    assert_eq!(f.layout_of(f.ws_named("3: mail")), "m b");
    f.ok("move to workspace next");
    assert_eq!(f.layout_of(f.ws_named("2")), "x a");
    // Workspace 1 is empty but focused, so it stays.
    assert_eq!(f.workspace_names(), ["1", "2", "3: mail"]);
    assert_eq!(f.error("move to workspace number foo"), "Nothing to move: workspace empty");
    f.ok("workspace 3: mail");
    assert_eq!(f.workspace_names(), ["2", "3: mail"]);
    f.ok("[title=m] move to workspace prev");
    assert_eq!(f.layout_of(f.ws_named("2")), "x a m");
    f.ok("[title=x] move to workspace current");
    assert_eq!(f.layout_of(f.ws_named("2")), "a m");
    assert!(f.layout().contains('x'));
}

#[test]
fn move_to_workspace_errors() {
    let mut f = Fixture::new();
    assert_eq!(f.error("move to workspace 2"), "Nothing to move: workspace empty");
    f.open("a");
    assert_eq!(
        f.error("[title=nope] move to workspace 2"),
        "Nothing to move: specified criteria don't match any window"
    );
    assert_eq!(
        f.error("move to workspace __i3_scratch"),
        "You cannot move containers to i3-internal workspaces (\"__i3_scratch\")."
    );
    assert_eq!(f.error("move to workspace back_and_forth"), "No workspace was previously active.");
    assert_eq!(f.error("move to workspace number x"), "Could not parse number \"x\"");
}

#[test]
fn move_workspace_back_and_forth_and_auto_back_and_forth() {
    // 176-workspace-baf.t
    let mut f = Fixture::new();
    f.ok("workspace 1");
    f.open("first");
    f.ok("workspace 2");
    f.open("second");
    f.ok("move workspace back_and_forth");
    assert_eq!(f.layout_of(f.ws_named("1")), "first second");
    f.open("third");
    f.ok("workspace 1");
    // Moving to the focused workspace does nothing without auto back-and-forth.
    f.ok("move workspace 1");
    assert_eq!(f.layout_of(f.ws_named("2")), "third");

    let mut f = Fixture::with_settings(Settings { workspace_auto_back_and_forth: true, ..Settings::default() });
    f.ok("workspace 2");
    f.open("first");
    f.ok("workspace 1");
    f.open("second");
    f.ok("move workspace 1");
    assert_eq!(f.layout_of(f.ws_named("2")), "first second");
}

#[test]
fn move_to_mark() {
    // 243-move-to-mark.t
    let mut f = Fixture::new();
    f.build("a b c*");
    f.ok("mark target");
    f.ok("[title=a] focus");
    f.ok("move to mark target");
    assert_eq!(f.layout(), "b c a*");

    // Into a split container: after its focused child.
    let mut f = Fixture::new();
    f.build("a V[x y*]");
    f.ok("focus parent; mark target; [title=a] focus; move window to mark target");
    assert_eq!(f.layout(), "V[x y a*]");

    // Unknown marks fail without a message, like i3.
    let outcome = f.cmd("move to mark nope");
    assert!(!outcome.results[0].success);
    assert_eq!(outcome.results[0].error, None);

    // A mark in the scratchpad sends the window there.
    let mut f = Fixture::new();
    f.open("s");
    f.ok("mark scratch, move scratchpad");
    f.open("w");
    f.ok("move to mark scratch");
    assert_eq!(f.tree.get(f.tree.scratch_workspace).floating_nodes.len(), 2);
}

#[test]
fn move_to_output() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.open("b");
    f.ok("move container to output right");
    assert_eq!((f.ws_name().as_str(), f.layout().as_str()), ("1", "a*"));
    assert_eq!(f.layout_of(f.ws_named("2")), "b");
    f.ok("move container to output OUT-2");
    assert_eq!(f.layout_of(f.ws_named("2")), "b a");
    assert_eq!(f.error("[title=b] move container to output NOPE"), "No output matched");
}

#[test]
fn move_floating_window_to_another_output_keeps_relative_position() {
    let mut f = Fixture::with_two_outputs();
    f.open("t");
    f.open_floating("d", (200, 100));
    let fc = f.tree.get(f.focused()).parent.unwrap();
    let before = f.tree.get(fc).rect;
    f.ok("move container to output right");
    let after = f.tree.get(fc).rect;
    assert_eq!((after.x, after.y), (before.x + 1000, before.y));
    assert_eq!(f.tree.workspace_of(fc), Some(f.ws_named("2")));
}
