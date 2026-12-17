//! Drags (`mouse/drop.rs`, `mouse/drag.rs`): drop targets and drops of tiling containers
//! (`316-drag-container.t`), floating moves and resizes, and the tiling resize bar.

use super::mouse::con;
use super::{Fixture, agent, assert_percents};
use crate::con::*;
use crate::mouse::*;
use crate::rect::Rect;
use crate::render::Direction;

fn rendered(layout: &str) -> Fixture {
    let mut f = Fixture::new();
    f.build(layout);
    f.tree.render(&[]);
    f
}

/// Renders and drops `name` at (x, y), returning the drop.
#[track_caller]
fn drop_at(f: &mut Fixture, name: &str, x: i32, y: i32, swap: bool) -> DropTarget {
    f.tree.render(&[]);
    let dragged = con(f, name);
    let drop = f.tree.drop_target(dragged, x, y).expect("no drop target");
    f.tree.apply_drop(dragged, &drop, swap);
    drop
}

fn spot(target: ConId, direction: Direction, kind: DropKind, indicator: Option<Rect>) -> DropTarget {
    DropTarget { target, direction, kind, indicator }
}

/// Two outputs with `left` built on workspace 1 and `right` on workspace 2 (focused).
fn two_outputs(left: &str, right: &str) -> Fixture {
    let mut f = Fixture::with_two_outputs();
    f.build(left);
    f.ok("focus output right");
    f.build(right);
    f.tree.render(&[]);
    f.events();
    f
}

fn moves(f: &mut Fixture) -> usize {
    f.window_events("move").len()
}

#[test]
fn drop_targets_exist() {
    assert!(!rendered("a").tree.has_drop_targets());
    assert!(rendered("a b").tree.has_drop_targets());
    // Hidden tabs are no targets.
    assert!(!rendered("T[a b]").tree.has_drop_targets());
    // Floating windows neither.
    let mut f = rendered("a");
    f.open_floating("d", (100, 100));
    assert!(!f.tree.has_drop_targets());
    // Agent windows neither.
    f.add_agent_output();
    f.open_as("x", &agent());
    f.open_as("y", &agent());
    assert!(!f.tree.has_drop_targets());
    // An empty visible workspace is one.
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    assert!(f.tree.has_drop_targets());
}

#[test]
fn drop_target_kinds_and_indicators() {
    // b is (500, 0, 500, 600): the sibling zone is 150px, the parent zone 23px (titlebar + 5).
    let f = rendered("a b*");
    let (a, b) = (con(&f, "a"), con(&f, "b"));
    let ws = f.ws();
    let at = |x, y| f.tree.drop_target(a, x, y).unwrap();
    let center = Some(Rect::new(650, 150, 200, 300));
    assert_eq!(at(750, 300), spot(b, Direction::Left, DropKind::Center, center));
    let right = Some(Rect::new(850, 0, 150, 600));
    assert_eq!(at(900, 300), spot(b, Direction::Right, DropKind::Sibling, right));
    let top = Some(Rect::new(500, 0, 500, 150));
    assert_eq!(at(750, 50), spot(b, Direction::Up, DropKind::Sibling, top));
    // Out of the parent: strips along the workspace's edges.
    let ws_right = Some(Rect::new(977, 0, 23, 600));
    assert_eq!(at(990, 300), spot(b, Direction::Right, DropKind::Parent, ws_right));
    let ws_top = Some(Rect::new(0, 0, 1000, 23));
    assert_eq!(at(750, 10), spot(b, Direction::Up, DropKind::Parent, ws_top));
    // The parent zone only exists at the parent's edge: b's left edge is inside the workspace.
    assert_eq!(at(505, 300), spot(b, Direction::Left, DropKind::Sibling, Some(Rect::new(500, 0, 150, 600))));
    // Onto itself: no indicator, unless it leaves its parent.
    assert_eq!(at(250, 300), spot(a, Direction::Left, DropKind::Center, None));
    let ws_left = Some(Rect::new(0, 0, 23, 600));
    assert_eq!(at(5, 300), spot(a, Direction::Left, DropKind::Parent, ws_left));
    assert_eq!(f.tree.get(ws).rect, Rect::new(0, 0, 1000, 600));
}

#[test]
fn drop_target_in_tabbed_containers() {
    // Only the shown tab is a target; the parent zone covers the tabbed container's edge.
    let f = rendered("x T[a b* c]");
    let b = con(&f, "b");
    let dragged = con(&f, "x");
    let target = f.tree.drop_target(dragged, 995, 300).unwrap();
    assert_eq!(target, spot(b, Direction::Right, DropKind::Parent, Some(Rect::new(977, 0, 23, 600))));
}

#[test]
fn drop_target_climbs_to_the_outermost_container_at_the_edge() {
    // b is (750, 300, 250, 300), at the right edge of H, which is at the right edge of V (other orientation).
    let f = rendered("x V[y H[a b*]]");
    let h = f.tree.get(con(&f, "b")).parent.unwrap();
    let target = f.tree.drop_target(con(&f, "x"), 995, 450).unwrap();
    assert_eq!(target, spot(h, Direction::Right, DropKind::Parent, Some(Rect::new(977, 0, 23, 600))));
    // H is not at V's bottom edge in i3's sense (V's bottom-most leaf is b, not H).
    let target = f.tree.drop_target(con(&f, "x"), 875, 598).unwrap();
    let b = con(&f, "b");
    assert_eq!(target, spot(b, Direction::Down, DropKind::Parent, Some(Rect::new(500, 577, 500, 23))));
}

#[test]
fn drop_moves_swaps_and_splits() {
    // Into the center: like `move to mark`, focus stays.
    let mut f = rendered("a b c*");
    drop_at(&mut f, "a", 833, 300, false);
    assert_eq!(f.layout(), "b c* a");
    assert_eq!(moves(&mut f), 1);
    // With the swap modifier.
    let mut f = rendered("a b c*");
    drop_at(&mut f, "a", 833, 300, true);
    assert_eq!(f.layout(), "c* b a");
    // Next to the target, splitting it.
    let mut f = rendered("a b c*");
    let d = drop_at(&mut f, "a", 833, 550, false);
    assert_eq!((d.kind, d.direction), (DropKind::Sibling, Direction::Down));
    assert_eq!(f.layout(), "b V[c* a]");
    assert_eq!(moves(&mut f), 1);
    // Two siblings: the parent turns instead.
    let mut f = rendered("a b*");
    drop_at(&mut f, "a", 750, 550, false);
    assert_eq!(f.layout(), "b* a");
    assert_eq!(f.tree.get(f.ws()).layout, Layout::SplitV);
    // Out of the parent, onto itself.
    let mut f = rendered("a V[b c*]");
    let d = drop_at(&mut f, "c", 990, 450, false);
    assert_eq!((d.kind, d.direction), (DropKind::Parent, Direction::Right));
    assert_eq!(f.layout(), "a V[b] c*");
    assert_eq!(moves(&mut f), 1);
    // Out of the outermost container at that edge.
    let mut f = rendered("x V[y H[a b*]]");
    drop_at(&mut f, "x", 995, 450, false);
    assert_eq!(f.layout(), "V[y H[a b*]] x");
}

#[test]
fn drop_next_to_tabbed_containers() {
    // A tab dropped at the tabbed container's right edge leaves it after its last tab.
    let mut f = rendered("x T[a b* c]");
    drop_at(&mut f, "a", 995, 300, false);
    assert_eq!(f.layout(), "x T[b* c] a");
    assert_eq!(moves(&mut f), 1);
    // And at its left edge before the first tab, which is next to x.
    let mut f = rendered("x T[a b* c]");
    drop_at(&mut f, "c", 505, 300, false);
    assert_eq!(f.layout(), "x c T[a b*]");
}

#[test]
fn drop_keeps_focus_where_it_was() {
    // 316-drag-container.t: an unfocused dragged container does not gain focus.
    let mut f = rendered("a b*");
    drop_at(&mut f, "a", 750, 300, false);
    assert_eq!(f.layout(), "b* a");
    assert_eq!(f.tree.get(f.ws()).focus, [con(&f, "b"), con(&f, "a")]);
}

#[test]
fn drop_onto_another_output() {
    // 316-drag-container.t
    let mut f = two_outputs("a*", "");
    f.ok("focus output left");
    drop_at(&mut f, "a", 1500, 300, false);
    assert_eq!((f.focused_name().as_str(), f.ws_name().as_str()), ("a", "2"));
    assert_eq!(f.layout_of(f.ws_named("1")), "");
    assert_eq!(moves(&mut f), 1);

    // Swapping with an empty workspace does nothing.
    let mut f = two_outputs("a*", "");
    f.ok("focus output left");
    drop_at(&mut f, "a", 1500, 300, true);
    assert_eq!((f.focused_name().as_str(), f.ws_name().as_str()), ("a", "1"));

    // Onto a window: the dragged container keeps the focus.
    let mut f = two_outputs("a*", "b*");
    f.ok("focus output left");
    drop_at(&mut f, "a", 1500, 300, false);
    assert_eq!(f.ws_name(), "2");
    assert_eq!(f.tree.get(f.ws()).focus, [con(&f, "a"), con(&f, "b")]);
    assert_eq!(moves(&mut f), 1);
    // Swapped.
    let mut f = two_outputs("a*", "b*");
    f.ok("focus output left");
    drop_at(&mut f, "a", 1500, 300, true);
    assert_eq!(f.ws_name(), "2");
    assert_eq!((f.layout_of(f.ws_named("1")), f.layout()), ("b".into(), "a*".into()));

    // An unfocused container does not take the focus along.
    let mut f = two_outputs("a*", "b*");
    drop_at(&mut f, "a", 1500, 300, false);
    assert_eq!(f.ws_name(), "2");
    assert_eq!(f.tree.get(f.ws()).focus, [con(&f, "b"), con(&f, "a")]);
}

#[test]
fn drop_onto_a_panel() {
    // 316-drag-container.t: outside every window (here a 20px panel) the workspace's focused container is
    // the target, and the dropped container lands next to it.
    let mut f = two_outputs("b*", "a*");
    let out1 = f.tree.output_by_name("OUT-1").unwrap();
    f.tree.render(&[(out1, Rect::new(0, 0, 1000, 580))]);
    let a = con(&f, "a");
    let drop = f.tree.drop_target(a, 1, 590).unwrap();
    f.tree.apply_drop(a, &drop, false);
    assert_eq!(f.ws_name(), "1");
    assert_eq!(f.tree.get(f.ws()).focus, [a, con(&f, "b")]);
    assert_eq!(moves(&mut f), 1);
}

#[test]
fn drop_of_fullscreen_containers() {
    // 316-drag-container.t: a fullscreen container covers the workspace, so dropping it there does nothing.
    let mut f = rendered("a b*");
    f.ok("fullscreen enable");
    drop_at(&mut f, "b", 250, 300, false);
    assert_eq!(f.layout(), "a b*");
    assert_eq!(f.tree.get(con(&f, "b")).fullscreen, FullscreenMode::Output);

    // An unfocused fullscreen container dropped onto the focused workspace becomes focused there.
    let mut f = two_outputs("a*", "x y*");
    f.ok("[title=a] fullscreen enable, focus output right");
    let d = drop_at(&mut f, "a", 1085, 200, false);
    assert_eq!((d.kind, d.direction), (DropKind::Sibling, Direction::Left));
    assert_eq!(f.layout(), "a* x y");
    assert_eq!(f.tree.get(con(&f, "a")).fullscreen, FullscreenMode::Output);

    // Dropped out of the other workspace's edge, it moves back next to its old workspace's windows and stays
    // fullscreen there, without the focus.
    let mut f = two_outputs("p q r a*", "b*");
    f.ok("[title=a] fullscreen enable, focus output right");
    let d = drop_at(&mut f, "a", 1004, 100, false);
    assert_eq!((d.kind, d.direction), (DropKind::Parent, Direction::Left));
    assert_eq!(f.focused_name(), "b");
    let ws1 = f.ws_named("1");
    assert_eq!(f.layout_of(ws1), "p q r a");
    assert_eq!(f.tree.get(ws1).focus[0], con(&f, "a"));
    assert_eq!(f.tree.get(con(&f, "a")).fullscreen, FullscreenMode::Output);
}

#[test]
fn drop_after_the_target_closed() {
    // 316-drag-container.t: the target window closes during the drag.
    let mut f = rendered("a b*");
    let (a, b) = (con(&f, "a"), con(&f, "b"));
    let drop = f.tree.drop_target(b, 250, 300).unwrap();
    f.tree.close(a);
    f.tree.apply_drop(b, &drop, false);
    assert_eq!(f.layout(), "b*");
}

#[test]
fn floating_drag_moves_to_another_output() {
    // 316-drag-container.t: the window and the focus move to the other output's workspace.
    let mut f = Fixture::with_two_outputs();
    let d = f.open_floating("d", (200, 100));
    let dc = f.tree.get(d).parent.unwrap();
    let start = f.tree.get(dc).rect;
    f.events();
    f.tree.floating_drag_to(dc, start, 50, 20);
    assert_eq!(f.tree.get(dc).rect, Rect { x: start.x + 50, y: start.y + 20, ..start });
    assert_eq!(f.ws_name(), "1");
    f.tree.floating_drag_to(dc, start, 1000, 0);
    assert_eq!((f.focused(), f.ws_name().as_str()), (d, "2"));
    assert!(f.events().contains(&(ri3_ipc::EventType::Workspace, "focus".into())));
    assert!(f.tree.take_effects().is_empty());
    // A cancelled drag puts it back.
    f.tree.floating_revert(dc, start);
    assert_eq!((f.focused(), f.ws_name().as_str()), (d, "1"));
    assert_eq!(f.tree.get(dc).rect, start);
}

#[test]
fn floating_resize_from_each_corner() {
    let mut f = rendered("a");
    let d = f.open_floating("d", (200, 100));
    let dc = f.tree.get(d).parent.unwrap();
    let start = f.tree.get(dc).rect;
    assert_eq!(start, Rect::new(398, 240, 204, 120));
    let mut resize = |corner, dx, dy, proportional| {
        f.tree.get_mut(dc).rect = start;
        f.tree.floating_resize_drag(dc, start, corner, dx, dy, proportional);
        f.tree.get(dc).rect
    };
    assert_eq!(resize(Corner::BottomRight, 50, 30, false), Rect::new(398, 240, 254, 150));
    assert_eq!(resize(Corner::TopLeft, -50, -30, false), Rect::new(348, 210, 254, 150));
    assert_eq!(resize(Corner::TopRight, 50, -30, false), Rect::new(398, 210, 254, 150));
    assert_eq!(resize(Corner::BottomLeft, -50, 30, false), Rect::new(348, 240, 254, 150));
    // Proportional: the other side grows along.
    assert_eq!(resize(Corner::BottomRight, 96, 0, true), Rect::new(398, 240, 300, 176));
    // Down to floating_minimum_size (75×50 plus the borders), the other corner staying put.
    assert_eq!(resize(Corner::BottomRight, -1000, -1000, false), Rect::new(398, 240, 79, 70));
    assert_eq!(resize(Corner::TopLeft, 1000, 1000, false), Rect::new(523, 290, 79, 70));
    // The window's own minimum size.
    f.tree.update_window(d, |w| w.min_size = Some((150, 80)));
    f.tree.get_mut(dc).rect = start;
    f.tree.floating_resize_drag(dc, start, Corner::BottomRight, -1000, -1000, false);
    assert_eq!(f.tree.get(dc).rect, Rect::new(398, 240, 154, 100));
}

#[test]
fn tiling_resize_by_dragging_a_border() {
    let mut f = rendered("a b*");
    let ws = f.ws();
    let (a, b) = (con(&f, "a"), con(&f, "b"));
    let target = f.tree.click_at(499, 300).unwrap();
    let outcome = f.tree.route_click(target, &ClickInput { button: BUTTON_LEFT, ..Default::default() }, None, 499, 300);
    let ClickOutcome::TilingResize { first, second, orientation, initial_position, .. } = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!((first, second, orientation, initial_position), (a, b, Orientation::Horizontal, 500));
    // The bar stays 25px away from the output's edges.
    assert_eq!(f.tree.tiling_resize_clamp(first, orientation, 600), Some(600));
    assert_eq!(f.tree.tiling_resize_clamp(first, orientation, 975), Some(975));
    assert_eq!(f.tree.tiling_resize_clamp(first, orientation, 976), None);
    assert_eq!(f.tree.tiling_resize_clamp(first, orientation, 24), None);
    assert_eq!(f.tree.tiling_resize_clamp(first, Orientation::Vertical, 576), None);
    assert!(f.tree.tiling_resize_finish(first, second, 600 - initial_position));
    assert_percents(&f.percents(ws), &[0.6, 0.4]);
    assert!(!f.tree.tiling_resize_finish(first, second, 0));
    // Not below a pixel.
    assert!(!f.tree.tiling_resize_finish(first, second, 400));
    assert_percents(&f.percents(ws), &[0.6, 0.4]);
    assert!(f.tree.tiling_resize_finish(first, second, -200));
    assert_percents(&f.percents(ws), &[0.4, 0.6]);

    // Vertically, inside a split container.
    let mut f = rendered("x V[a b]");
    let v = f.tree.get(con(&f, "a")).parent.unwrap();
    assert!(f.tree.tiling_resize_finish(con(&f, "a"), con(&f, "b"), -60));
    assert_percents(&f.percents(v), &[0.4, 0.6]);
    // Only between siblings.
    assert!(!f.tree.tiling_resize_finish(con(&f, "x"), con(&f, "a"), 10));

    // On the second output, the margins are that output's.
    let f = two_outputs("", "c*");
    let c = con(&f, "c");
    assert_eq!(f.tree.tiling_resize_clamp(c, Orientation::Horizontal, 1010), None);
    assert_eq!(f.tree.tiling_resize_clamp(c, Orientation::Horizontal, 1025), Some(1025));
}

#[test]
fn drag_threshold() {
    assert!(!threshold_exceeded((100, 100), (110, 110)));
    assert!(!threshold_exceeded((100, 100), (115, 100)));
    assert!(threshold_exceeded((100, 100), (116, 100)));
    assert!(threshold_exceeded((100, 100), (89, 89)));
}
