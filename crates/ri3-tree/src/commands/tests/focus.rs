use super::Fixture;
use crate::settings::{FocusWrapping, Settings};

fn with_wrapping(wrapping: FocusWrapping) -> Fixture {
    Fixture::with_settings(Settings { focus_wrapping: wrapping, ..Settings::default() })
}

#[track_caller]
fn check(wrapping: FocusWrapping, before: &str, command: &str, after: &str) {
    let mut f = with_wrapping(wrapping);
    f.build(before);
    f.ok(command);
    assert_eq!(f.layout(), after, "`{command}` on {before} with focus_wrapping {wrapping:?}");
}

#[test]
fn directional_focus_in_and_across_containers() {
    // 308-focus_wrapping.t, the parts that do not depend on the setting.
    for wrapping in [FocusWrapping::On, FocusWrapping::Off, FocusWrapping::Force, FocusWrapping::Workspace] {
        check(wrapping, "S[a b*] V[c d T[e f g]]", "focus up", "S[a* b] V[c d T[e f g]]");
        check(wrapping, "S[a b] V[c d T[e* f g]]", "focus right", "S[a b] V[c d T[e f* g]]");
    }
}

#[test]
fn focus_wrapping_yes() {
    let on = FocusWrapping::On;
    check(on, "S[a* b] V[c d T[e f g]]", "focus up", "S[a b*] V[c d T[e f g]]");
    check(on, "S[a b*] V[c d T[e f g]]", "focus left", "S[a b] V[c d T[e f g*]]");
    // Moving in the parent's orientation does not wrap inside the tabbed container.
    check(on, "S[a b] V[c d T[e* f g]]", "focus left", "S[a b*] V[c d T[e f g]]");
}

#[test]
fn focus_wrapping_no() {
    let off = FocusWrapping::Off;
    check(off, "S[a* b] V[c d T[e f g]]", "focus up", "S[a* b] V[c d T[e f g]]");
    check(off, "S[a b*] V[c d T[e f g]]", "focus left", "S[a b*] V[c d T[e f g]]");
    check(off, "S[a b] V[c d T[e* f g]]", "focus left", "S[a b*] V[c d T[e f g]]");
}

#[test]
fn focus_wrapping_force() {
    let force = FocusWrapping::Force;
    check(force, "S[a* b] V[c d T[e f g]]", "focus up", "S[a b*] V[c d T[e f g]]");
    // Force wraps inside the innermost container with the right orientation.
    check(force, "S[a b] V[c d T[e* f g]]", "focus left", "S[a b] V[c d T[e f g*]]");
}

#[test]
fn focus_leaves_the_workspace_for_the_next_output() {
    let mut f = Fixture::with_two_outputs();
    f.build("H[a b*]");
    f.ok("focus right");
    assert_eq!(f.ws_name(), "2");
    f.ok("focus left");
    assert_eq!(f.ws_name(), "1");
    assert_eq!(f.focused_name(), "b");

    // focus_wrapping workspace keeps focus on the workspace.
    let mut f = Fixture::with_two_outputs();
    f.tree.settings.focus_wrapping = FocusWrapping::Workspace;
    f.build("H[a b*]");
    f.ok("focus right");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("1", "a"));
}

#[test]
fn focus_prev_next_and_siblings() {
    // 307-focus-next-prev.t
    let on = FocusWrapping::On;
    check(on, "S[a b] V[c d* T[e f g]]", "focus prev", "S[a b] V[c* d T[e f g]]");
    check(on, "S[a b] V[c* d T[e f g]]", "focus parent, focus prev", "S[a b*] V[c d T[e f g]]");
    check(on, "S[a b] V[c d* T[e f g]]", "focus prev sibling", "S[a b] V[c* d T[e f g]]");
    check(on, "S[a b] V[c d* T[e f g]]", "focus next", "S[a b] V[c d T[e f g*]]");
    check(on, "S[a b] V[c d* T[e f g]]", "focus next sibling", "S[a b] V[c d T[e f g]*]");
    check(on, "S[a b*] V[c d T[e f g]]", "focus parent, focus next sibling", "S[a b] V[c d T[e f g]]*");
}

#[test]
fn focus_sibling_switches_workspaces() {
    // 307-focus-next-prev.t, #3997
    let mut f = Fixture::new();
    f.ok("workspace 2");
    f.open("x");
    f.ok("workspace 1");
    f.open("y");
    let outcome = f.cmd("focus parent, focus parent, focus next sibling, focus prev sibling");
    // The second `focus parent` cannot go above the workspace.
    assert!(!outcome.results[1].success);
    assert_eq!(f.ws_name(), "1");
    f.cmd("focus parent, focus parent, focus next sibling");
    assert_eq!(f.ws_name(), "2");
}

#[test]
fn focus_parent_and_child() {
    let mut f = Fixture::new();
    f.build("a V[b c*]");
    f.ok("focus parent");
    assert_eq!(f.layout(), "a V[b c]*");
    f.ok("focus parent");
    assert_eq!(f.focused(), f.ws());
    assert!(!f.cmd("focus parent").results[0].success);
    f.ok("focus child");
    assert_eq!(f.layout(), "a V[b c]*");
    f.ok("focus child");
    assert_eq!(f.layout(), "a V[b c*]");
    assert!(!f.cmd("focus child").results[0].success);
}

#[test]
fn focus_stays_when_toggling_floating() {
    // 135-floating-focus.t, part 1
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("floating enable");
    assert_eq!(f.layout(), "a F[b*]");
    f.ok("floating disable");
    assert_eq!(f.layout(), "a b*");
}

#[test]
fn closing_floating_windows_focuses_the_next_floating_one() {
    // 135-floating-focus.t, parts 2 and 3
    let mut f = Fixture::new();
    f.open("a");
    let b = f.open("b");
    let c = f.open("c");
    f.ok("floating enable");
    f.ok("[title=b] focus");
    f.ok("floating enable");
    let outcome = f.ok("[title=c] kill");
    assert_eq!(Fixture::kills(&outcome).len(), 1);
    // The window is only gone once its client closes it.
    assert!(f.tree.exists(c));
    f.tree.close(c);
    assert_eq!(f.focused(), b);

    let mut f = Fixture::new();
    let a = f.open("a");
    f.open("b");
    let c = f.open("c");
    f.ok("floating enable");
    f.ok("[title=b] focus, floating enable");
    let b = f.focused();
    f.tree.close(b);
    assert_eq!(f.focused(), c);
    f.tree.close(c);
    assert_eq!(f.focused(), a);
}

#[test]
fn focus_mode_toggle_and_floating_tiling() {
    let mut f = Fixture::new();
    f.open("a");
    f.open_floating("d", (200, 100));
    assert_eq!(f.focused_name(), "d");
    f.ok("focus mode_toggle");
    assert_eq!(f.focused_name(), "a");
    f.ok("focus floating");
    assert_eq!(f.focused_name(), "d");
    f.ok("focus tiling");
    assert_eq!(f.focused_name(), "a");
    f.ok("[title=d] kill");
    let d = f.tree.workspace_of(f.focused()).map(|ws| f.tree.get(ws).floating_nodes[0]).unwrap();
    let d = f.tree.get(d).nodes[0];
    f.tree.close(d);
    assert_eq!(f.error("focus floating"), "Failed to find a floating container in workspace.");
}

#[test]
fn focus_left_right_between_floating_windows() {
    let mut f = Fixture::new();
    f.open("a");
    f.open_floating("x", (100, 100));
    f.open_floating("y", (100, 100));
    assert_eq!(f.focused_name(), "y");
    f.ok("focus left");
    assert_eq!(f.focused_name(), "x");
    // The focused floating window is raised.
    let ws = f.ws();
    let top = *f.tree.get(ws).floating_nodes.last().unwrap();
    assert_eq!(f.name(f.tree.get(top).nodes[0]), "x");
    f.ok("focus left");
    assert_eq!(f.focused_name(), "y");
    // Up and down do not change floating focus.
    f.ok("focus up");
    assert_eq!(f.focused_name(), "y");
}

#[test]
fn focus_with_criteria_switches_workspace() {
    let mut f = Fixture::new();
    f.open("a");
    f.ok("workspace 2");
    f.open("b");
    f.ok("[title=^a$] focus");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("1", "a"));
    assert_eq!(f.error("focus"), "You have to specify which window/container should be focused");
    assert_eq!(f.error("[title=nope] focus"), "No window matches given criteria");
    f.ok("[title=b] focus workspace");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("2", "b"));
}

#[test]
fn fullscreen_restricts_focus() {
    // 156-fullscreen-focus.t: focus cannot leave a fullscreen container by direction.
    let mut f = Fixture::new();
    f.build("a b*");
    f.ok("fullscreen");
    f.ok("focus left");
    assert_eq!(f.focused_name(), "b");
    assert!(!f.cmd("focus parent").results[0].success);
    assert_eq!(f.focused_name(), "b");
    // Focusing by criteria leaves fullscreen.
    f.ok("[title=a] focus");
    assert_eq!(f.focused_name(), "a");
    let b = f.tree.get(f.ws()).nodes[1];
    assert_eq!(f.tree.get(b).fullscreen, crate::con::FullscreenMode::None);
}

#[test]
fn focus_output() {
    // 502-focus-output.t
    let mut f = Fixture::with_two_outputs();
    assert_eq!(f.ws_name(), "1");
    f.ok("focus output right");
    assert_eq!(f.ws_name(), "2");
    f.ok("focus output right");
    assert_eq!(f.ws_name(), "1");
    f.ok("focus output OUT-2");
    assert_eq!(f.ws_name(), "2");
    f.ok("focus output out-1");
    assert_eq!(f.ws_name(), "1");
    // A list cycles through the outputs after the current one.
    f.ok("focus output OUT-1 OUT-2");
    assert_eq!(f.ws_name(), "2");
    f.ok("focus output OUT-1 OUT-2");
    assert_eq!(f.ws_name(), "1");
    assert_eq!(f.error("focus output NOPE"), "No output matched");
}
