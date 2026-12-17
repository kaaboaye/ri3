use super::Fixture;
use crate::con::FullscreenMode;

fn marks(f: &Fixture, name: &str) -> Vec<String> {
    let con = f.tree.cons_of(&crate::con::Owner::User).into_iter().find(|&c| f.name(c) == name).unwrap();
    f.tree.get(con).marks.clone()
}

#[test]
fn mark_replace_add_toggle() {
    // 210-mark-unmark.t, 255-multiple-marks.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("mark x");
    f.ok("mark --add y");
    assert_eq!(marks(&f, "b"), ["x", "y"]);
    f.ok("mark z");
    assert_eq!(marks(&f, "b"), ["z"]);
    f.ok("mark --add --toggle z");
    assert!(marks(&f, "b").is_empty());
    f.ok("mark --toggle z");
    assert_eq!(marks(&f, "b"), ["z"]);
    // A mark is unique: setting it elsewhere moves it.
    f.ok("[title=a] mark z");
    assert_eq!((marks(&f, "a"), marks(&f, "b")), (vec!["z".to_string()], vec![]));
    assert_eq!(f.tree.marks_reply(), ["z"]);
    // One event per added or removed mark.
    assert_eq!(f.window_events("mark"), ["b", "b", "b", "b", "b", "b", "b", "b", "a"]);
}

#[test]
fn mark_needs_exactly_one_container() {
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    assert_eq!(f.error("[class=.] mark x"), "A mark must not be put onto more than one window");
    assert_eq!(f.error("[class=nope] mark x"), "Given criteria don't match a window");
}

#[test]
fn unmark() {
    // 210-mark-unmark.t
    let mut f = Fixture::new();
    f.open("a");
    f.ok("mark --add a1, mark --add a2");
    f.open("b");
    f.ok("mark b1");
    f.ok("unmark a1");
    assert_eq!(marks(&f, "a"), ["a2"]);
    f.ok("[title=a] unmark");
    assert!(marks(&f, "a").is_empty());
    f.ok("[title=a] mark a3");
    f.ok("unmark");
    assert!(f.tree.marks_reply().is_empty());
}

#[test]
fn criteria_by_mark() {
    // 261-match-con_id-con_mark-combinations.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("split v");
    f.open("c");
    f.ok("focus parent; mark container; [title=a] focus");
    // Containers without windows match by mark.
    f.ok("[con_mark=^cont] focus");
    assert_eq!(f.layout(), "a V[b c]*");
    // Window criteria do not apply to containers without a window.
    f.ok("[title=a] focus");
    f.ok("[con_mark=container title=nope] focus");
    assert_eq!(f.layout(), "a V[b c]*");
}

#[test]
fn swap() {
    // 291-swap.t
    let mut f = Fixture::new();
    f.build("a b c*");
    f.ok("[title=a] mark m");
    f.ok("swap container with mark m");
    assert_eq!(f.layout(), "c* b a");
    let c = f.focused();
    f.ok(&format!("[title=b] swap container with con_id {}", c.0));
    assert_eq!(f.layout(), "b c* a");
    assert_eq!(f.error("swap container with mark nope"), "Could not find container for mark = nope");
    // Swapping with itself fails without a message.
    let outcome = f.cmd(&format!("swap container with con_id {}", c.0));
    assert!(!outcome.results[0].success);

    // Across workspaces the focus stays in place, on the window swapped in.
    let mut f = Fixture::new();
    f.open("a");
    f.ok("mark m");
    f.ok("workspace 2");
    f.open("x");
    f.ok("[title=x] swap with mark m");
    assert_eq!((f.ws_name().as_str(), f.focused_name().as_str()), ("2", "a"));
    assert_eq!(f.layout_of(f.ws_named("1")), "x");
}

#[test]
fn swap_exchanges_fullscreen_and_sizes() {
    let mut f = Fixture::new();
    let a = f.open("a");
    let b = f.open("b");
    f.tree.render(&[]);
    f.ok("resize set 70 ppt 0");
    f.ok("fullscreen; [title=a] mark m; swap with mark m");
    assert_eq!(f.tree.get(a).fullscreen, FullscreenMode::Output);
    assert_eq!(f.tree.get(b).fullscreen, FullscreenMode::None);
    assert!((f.tree.get(a).percent - 0.7).abs() < 1e-9);
}
