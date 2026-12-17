use super::Fixture;
use crate::con::{Owner, ScratchpadState};

fn scratch_count(f: &Fixture) -> usize {
    f.tree.get(f.tree.scratch_workspace).floating_nodes.len()
}

#[test]
fn scratchpad_workspace_cannot_be_used_directly() {
    // 185-scratchpad.t, part 2
    let mut f = Fixture::new();
    f.open("w");
    assert!(f.error("workspace __i3_scratch").contains("i3-internal"));
    assert!(f.error("move workspace __i3_scratch").contains("i3-internal"));
    f.cmd("move output __i3");
    assert_eq!(scratch_count(&f), 0);
    assert!(f.tree.workspaces_reply().iter().all(|w| !w.name.starts_with("__")));
}

#[test]
fn move_scratchpad_and_show() {
    // 185-scratchpad.t, parts 3 and 4
    let mut f = Fixture::new();
    let w = f.open("w");
    f.ok("move scratchpad");
    assert_eq!(scratch_count(&f), 1);
    assert_eq!(f.layout(), "");
    let fc = f.tree.get(w).parent.unwrap();
    assert_eq!(f.tree.get(fc).scratchpad, ScratchpadState::Fresh);
    // Focus does not go to the internal output.
    assert_eq!(f.focused(), f.ws());

    f.open("second");
    f.ok("scratchpad show");
    assert_eq!(f.focused(), w);
    assert_eq!(scratch_count(&f), 0);
    // Fresh scratchpad windows get half the width and three quarters of the height, centered.
    let r = f.tree.get(fc).rect;
    assert_eq!((r.width, r.height), (500, 450));
    assert_eq!(r.center(), (500, 300));

    // Showing again hides it.
    f.ok("scratchpad show");
    assert_eq!(scratch_count(&f), 1);
    assert_eq!(f.focused_name(), "second");
}

#[test]
fn scratchpad_show_cycles_and_focuses() {
    let mut f = Fixture::new();
    f.open("a");
    f.ok("move scratchpad");
    f.open("b");
    f.ok("move scratchpad");
    f.open("t");
    f.ok("scratchpad show");
    assert_eq!(f.focused_name(), "a");
    // Hide a, then the next one comes.
    f.ok("scratchpad show");
    f.ok("scratchpad show");
    assert_eq!(f.focused_name(), "b");
    // A shown but unfocused scratchpad window gets the focus.
    f.ok("focus tiling");
    f.ok("scratchpad show");
    assert_eq!(f.focused_name(), "b");
    // Shown on another workspace: it comes over.
    f.ok("workspace 2");
    f.ok("scratchpad show");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("2", "b"));
}

#[test]
fn scratchpad_show_with_criteria() {
    // 202-scratchpad-criteria.t
    let mut f = Fixture::new();
    f.open("a");
    f.ok("move scratchpad");
    f.open("b");
    f.ok("move scratchpad");
    f.ok("[title=b] scratchpad show");
    assert_eq!(f.focused_name(), "b");
    f.ok("[title=b] scratchpad show");
    assert_ne!(f.focused_name(), "b");
    // Not a scratchpad window: nothing happens.
    f.open("c");
    let outcome = f.cmd("[title=c] scratchpad show");
    assert!(!outcome.results[0].success);
    // `focus` on a hidden scratchpad window shows it.
    f.ok("[title=a] focus");
    assert_eq!(f.focused_name(), "a");
}

#[test]
fn floating_windows_moved_to_the_scratchpad_keep_their_size() {
    let mut f = Fixture::new();
    let d = f.open_floating("d", (200, 100));
    let fc = f.tree.get(d).parent.unwrap();
    let before = f.tree.get(fc).rect;
    f.ok("move scratchpad, scratchpad show");
    assert_eq!(f.tree.get(fc).scratchpad, ScratchpadState::Changed);
    assert_eq!(f.tree.get(fc).rect, before);
}

#[test]
fn scratchpad_is_per_owner() {
    let mut f = Fixture::new();
    f.add_agent_output();
    let agent = super::agent();
    f.open_as("x", &agent);
    f.cmd_as(&agent, "move scratchpad");
    // The user has no scratchpad window.
    let outcome = f.cmd("scratchpad show");
    assert!(!outcome.results[0].success);
    let outcome = f.cmd_as(&agent, "scratchpad show");
    assert!(outcome.results[0].success);
    assert_eq!(f.name(f.tree.focused(&agent).unwrap()), "x");
    assert_eq!(f.tree.focused(&Owner::User), Some(f.ws()));
}
