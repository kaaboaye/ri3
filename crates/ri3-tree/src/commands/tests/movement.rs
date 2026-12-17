use super::Fixture;
use crate::con::{Layout, Owner};
use crate::rect::Rect;

#[test]
fn a_lone_container_does_not_move() {
    // 124-move.t, part 1
    let mut f = Fixture::new();
    f.ok("open");
    for direction in ["left", "right", "up", "down"] {
        f.ok(&format!("move {direction}"));
    }
    assert_eq!(f.layout(), "_*");
}

#[test]
fn moving_swaps_with_the_neighbour() {
    // 124-move.t, part 2
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("move left");
    assert_eq!(f.layout(), "b* a");
    f.ok("move left");
    assert_eq!(f.layout(), "b* a");
    f.ok("move right");
    assert_eq!(f.layout(), "a b*");
    assert_eq!(f.window_events("move"), ["b", "b"]);
}

#[test]
fn moving_into_and_out_of_split_containers() {
    // 124-move.t, part 3
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("split v");
    f.ok("focus parent");
    f.open("c");
    assert_eq!(f.layout(), "a V[b] c*");
    f.ok("move left");
    assert_eq!(f.layout(), "a V[b c*]");
    f.ok("move up");
    assert_eq!(f.layout(), "a V[c* b]");
    f.ok("move left");
    assert_eq!(f.layout(), "a c* V[b]");
    f.ok("move right");
    assert_eq!(f.layout(), "a V[b c*]");
}

#[test]
fn emptied_split_containers_close() {
    // 124-move.t, part 4
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("split v");
    f.open("c");
    f.ok("focus left");
    f.ok("split v");
    f.open("d");
    assert_eq!(f.layout(), "V[a d*] V[b c]");
    f.ok("move right");
    f.ok("focus left");
    f.ok("move right");
    assert_eq!(f.layout(), "V[b c d a*]");
}

#[test]
fn redundant_split_containers_are_flattened() {
    // 145-flattening.t
    let mut f = Fixture::new();
    f.open("left");
    f.open("mid");
    f.open("right");
    f.ok("move up");
    assert_eq!(f.tree.get(f.ws()).layout, Layout::SplitV);
    assert_eq!(f.layout(), "right* H[left mid]");
    f.ok("move right");
    assert_eq!(f.tree.get(f.ws()).layout, Layout::SplitH);
    assert_eq!(f.layout(), "left mid right*");

    // Ticket #1053
    let mut f = Fixture::new();
    for name in ["a", "b", "m", "r"] {
        f.open(name);
    }
    f.ok("focus right");
    f.ok("split v");
    f.ok("focus right");
    f.ok("move left");
    f.ok("layout tabbed");
    f.ok("focus parent");
    f.ok("split v");
    assert_eq!(f.layout(), "V[T[a b]*] m r");
    f.ok("focus right");
    f.ok("move left");
    assert_eq!(f.layout(), "V[T[a b m*]] r");
}

#[test]
fn moving_floating_windows_by_pixels() {
    // 124-move.t, part 5
    let mut f = Fixture::new();
    f.open_floating("x", (200, 100));
    let fc = f.tree.get(f.focused()).parent.unwrap();
    let start = f.tree.get(fc).rect;
    f.ok("move left");
    assert_eq!(f.tree.get(fc).rect, Rect { x: start.x - 10, ..start });
    f.ok("move right");
    f.ok("move up 20 px");
    assert_eq!(f.tree.get(fc).rect, Rect { y: start.y - 20, ..start });
    f.ok("move down 20 px");
    f.ok("move right 10 ppt");
    assert_eq!(f.tree.get(fc).rect, Rect { x: start.x + 100, ..start });
}

#[test]
fn moving_the_only_window_goes_to_the_next_output() {
    // 537-move-single-to-output.t
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.ok("move right");
    assert_eq!(f.ws_name(), "2");
    assert_eq!(f.layout(), "a*");
    // The emptied workspace stays because it is still visible.
    assert_eq!(f.workspace_names(), ["1", "2"]);
    f.ok("move left");
    assert_eq!((f.ws_name().as_str(), f.layout().as_str()), ("1", "a*"));
    // The edge of the last output: nothing happens.
    f.ok("move left");
    assert_eq!(f.ws_name(), "1");
}

#[test]
fn move_events_and_flattening_only_touch_the_owner() {
    let mut f = Fixture::new();
    f.add_agent_output();
    let agent = super::agent();
    f.open_as("x", &agent);
    f.open_as("y", &agent);
    f.cmd_as(&agent, "move left");
    let ws = f.tree.workspace_of(f.tree.focused(&agent).unwrap()).unwrap();
    let names: Vec<String> = f.tree.get(ws).nodes.iter().map(|&n| f.name(n)).collect();
    assert_eq!(names, ["y", "x"]);
    assert_eq!(f.tree.focused(&Owner::User), Some(f.ws()));
}
