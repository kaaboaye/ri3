use super::{Fixture, assert_percents};

#[test]
fn resize_in_a_direction() {
    // 141-resize.t
    let mut f = Fixture::new();
    f.ok("split v");
    f.open("top");
    f.open("bottom");
    f.tree.render(&[]);
    f.ok("resize grow up 10 px or 25 ppt");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
    // Splitting keeps the shares.
    f.ok("split h");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
}

#[test]
fn resize_inside_stacked_containers_uses_the_parent() {
    // 141-resize.t
    let mut f = Fixture::new();
    f.ok("split v");
    f.open("top");
    f.open("bottom");
    f.ok("split h, layout stacked");
    f.tree.render(&[]);
    assert_percents(&f.percents(f.ws()), &[0.5, 0.5]);
    f.ok("resize grow up 10 px or 25 ppt");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
}

#[test]
fn resize_in_the_grandparents_orientation() {
    // 141-resize.t
    let mut f = Fixture::new();
    f.open("left");
    f.open("right");
    f.ok("split v");
    f.open("top");
    f.open("bottom");
    f.tree.render(&[]);
    f.ok("resize grow left 10 px or 25 ppt");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
}

#[test]
fn resize_width_and_height() {
    // 141-resize.t
    let mut f = Fixture::new();
    f.open("left");
    f.open("right");
    f.tree.render(&[]);
    f.ok("resize grow width 10 px or 25 ppt");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
    f.ok("resize shrink width 10 px or 25 ppt");
    assert_percents(&f.percents(f.ws()), &[0.5, 0.5]);
    // Pixels only: 100 px of 1000 px.
    f.ok("resize grow width 100 px");
    assert_percents(&f.percents(f.ws()), &[0.4, 0.6]);
}

#[test]
fn resize_errors() {
    let mut f = Fixture::new();
    f.open("a");
    f.tree.render(&[]);
    let outcome = f.cmd("resize grow left");
    let errors: Vec<_> = outcome.results.iter().map(|r| r.error.clone().unwrap_or_default()).collect();
    assert_eq!(errors, ["No second container found in this direction.", "Cannot resize."]);
    let outcome = f.cmd("resize grow width");
    let errors: Vec<_> = outcome.results.iter().map(|r| r.error.clone().unwrap_or_default()).collect();
    assert_eq!(errors, ["Failed to find appropriate tiling containers for resize operation", "Cannot resize."]);

    f.open("b");
    f.tree.render(&[]);
    // a would end up smaller than a pixel.
    let outcome = f.cmd("[title=a] resize shrink right 0 px or 60 ppt");
    let errors: Vec<_> = outcome.results.iter().map(|r| r.error.clone().unwrap_or_default()).collect();
    assert_eq!(errors, ["Cannot resize."]);
    assert_percents(&f.percents(f.ws()), &[0.5, 0.5]);
}

#[test]
fn resize_set_tiling() {
    // 541-resize-set-tiling.t
    let mut f = Fixture::new();
    f.open("left");
    f.open("right");
    f.tree.render(&[]);
    f.ok("resize set 75 ppt 0 ppt");
    assert_percents(&f.percents(f.ws()), &[0.25, 0.75]);
    f.tree.render(&[]);
    f.ok("resize set 300 px");
    assert_percents(&f.percents(f.ws()), &[0.7, 0.3]);
    f.tree.render(&[]);
    let right = f.focused();
    assert_eq!(f.tree.get(right).rect.width, 300);
    assert_eq!(f.error("resize set -1 0"), "Dimensions cannot be negative.");
}

#[test]
fn resize_floating() {
    // 112-floating-resize.t
    let mut f = Fixture::new();
    let d = f.open_floating("d", (200, 100));
    let fc = f.tree.get(d).parent.unwrap();
    let start = f.tree.get(fc).rect;
    f.ok("resize grow width 30 px");
    assert_eq!(f.tree.get(fc).rect, crate::rect::Rect { width: start.width + 30, ..start });
    f.ok("resize grow left 10 px");
    let r = f.tree.get(fc).rect;
    assert_eq!((r.x, r.width), (start.x - 10, start.width + 40));
    f.ok("resize shrink up 20 px");
    let r = f.tree.get(fc).rect;
    assert_eq!((r.y, r.height), (start.y + 20, start.height - 20));
    f.ok("resize set 50 ppt 50 ppt");
    let r = f.tree.get(fc).rect;
    assert_eq!((r.width, r.height), (500, 300));
}
