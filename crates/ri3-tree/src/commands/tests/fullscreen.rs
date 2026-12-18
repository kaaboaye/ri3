//! What is on screen while a container is fullscreen, wherever in the tree it is. The other fullscreen tests look at
//! the tree; these look at the [`Snapshot`], which is what gets drawn.

use super::mouse::con;
use super::{Fixture, agent};
use crate::con::*;
use crate::mouse::ClickDest;
use crate::rect::Rect;
use crate::settings::{PopupDuringFullscreen, Settings};
use crate::snapshot::{Item, Snapshot};

const OUTPUT: Rect = Rect { x: 0, y: 0, width: 1000, height: 600 };

fn snapshot(f: &mut Fixture) -> Snapshot {
    // A bar takes the bottom: fullscreen containers cover it.
    let outputs: Vec<ConId> = f.tree.outputs_of(&Owner::User);
    let usable: Vec<(ConId, Rect)> = outputs
        .into_iter()
        .map(|o| {
            let r = f.tree.get(o).rect;
            (o, Rect::new(r.x, r.y, r.width, r.height - 20))
        })
        .collect();
    f.tree.render(&usable);
    f.tree.snapshot(&[])
}

/// What an output shows, front to back: windows by name, titles in parentheses. Borders are left out.
fn shown_on(f: &mut Fixture, output: &str) -> String {
    let snapshot = snapshot(f);
    let items = snapshot.output(output).unwrap().items.iter().filter_map(|item| match item {
        Item::Window { con, .. } => Some(f.name(*con)),
        Item::Title(title) => Some(format!("({})", title.text)),
        Item::Border { .. } => None,
    });
    items.collect::<Vec<_>>().join(" ")
}

fn shown(f: &mut Fixture) -> String {
    shown_on(f, "OUT-1")
}

/// Checks that `window` covers its output alone: without border, bar or anything else.
#[track_caller]
fn assert_covers(f: &mut Fixture, output: &str, window: &str, rect: Rect) {
    let snapshot = snapshot(f);
    let layout = snapshot.output(output).unwrap();
    let con = con(f, window);
    let id = f.tree.get(con).window.as_ref().unwrap().id.unwrap();
    assert_eq!(layout.items, [Item::Window { con, window: id, rect }], "{}", f.layout());
    assert!(layout.fullscreen, "panels go below it");
    let placement = snapshot.placement(id).unwrap();
    assert_eq!((placement.rect, placement.visible, placement.fullscreen), (rect, true, true));
}

/// A window goes fullscreen from everywhere in the tree, and back to where it was.
#[test]
fn from_any_nesting() {
    for layout in [
        "a b*",
        "T[a b*]",
        "a T[b c*]",
        "a T[b* c]",
        "a S[b* c d]",
        "a T[b*]",
        "a V[b*]",
        "a V[b T[c* d]]",
        "a T[V[b c*] d]",
        "T[a V[b T[c S[d* e]]]]",
        "S[a H[b* c]] d",
    ] {
        let mut f = Fixture::new();
        f.build(layout);
        let window = f.focused_name();
        let before = snapshot(&mut f);
        f.ok("fullscreen toggle");
        assert_covers(&mut f, "OUT-1", &window, OUTPUT);
        assert_eq!(f.focused_name(), window);
        let click = f.tree.click_at(999, 599).unwrap();
        assert_eq!((f.name(click.con), click.dest), (window, ClickDest::Inside), "{layout}");
        f.ok("fullscreen toggle");
        assert_eq!(snapshot(&mut f), before, "{layout}");
    }
}

/// i3 focuses a container that goes fullscreen, so a hidden tab stays in front afterwards.
#[test]
fn a_hidden_tab_by_criteria() {
    for layout in ["a* T[b c]", "a* S[b c]", "a T[b c*]", "a* T[V[b d] c]"] {
        let mut f = Fixture::new();
        f.build(layout);
        f.ok("[title=b] fullscreen enable");
        assert_covers(&mut f, "OUT-1", "b", OUTPUT);
        assert_eq!(f.focused_name(), "b", "{layout}");
        // Another one takes over.
        f.ok("[title=c] fullscreen enable");
        assert_covers(&mut f, "OUT-1", "c", OUTPUT);
        f.ok("[title=b] fullscreen enable, fullscreen disable");
        let shown = shown(&mut f);
        assert!(shown.split(' ').any(|w| w == "b") && !shown.split(' ').any(|w| w == "c"), "{layout}: {shown}");
    }
}

/// A whole tabbed container goes fullscreen with its tabs, and they can be switched there.
#[test]
fn a_container_of_windows() {
    let mut f = Fixture::new();
    f.build("a V[b T[c d*]]");
    f.ok("focus parent, fullscreen toggle, focus child");
    assert_eq!(shown(&mut f), "(c) (d) d");
    let tabs = f.tree.get(f.focused()).parent.unwrap();
    assert_eq!(f.tree.get(tabs).rect, OUTPUT);
    f.ok("focus left");
    assert_eq!(shown(&mut f), "(c) (d) c");
    // A window inside goes fullscreen instead, which ends that of the container like in i3.
    f.ok("fullscreen toggle");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    f.ok("fullscreen toggle");
    assert_eq!(shown(&mut f), "a (a) b (b) (c) (d) c");
}

#[test]
fn across_all_outputs() {
    for layout in ["a b*", "a T[b* c]", "a V[b T[c d*]]"] {
        let mut f = Fixture::with_two_outputs();
        f.build(layout);
        let window = f.focused_name();
        let before = snapshot(&mut f);
        f.ok("fullscreen toggle global");
        for output in ["OUT-1", "OUT-2"] {
            assert_covers(&mut f, output, &window, Rect::new(0, 0, 2000, 600));
        }
        f.ok("fullscreen toggle global");
        assert_eq!(snapshot(&mut f), before, "{layout}");
    }
}

#[test]
fn floating_windows() {
    let mut f = Fixture::with_two_outputs();
    f.build("a T[b c*]");
    f.open_floating("d", (200, 100));
    let before = snapshot(&mut f);
    f.ok("fullscreen toggle");
    assert_covers(&mut f, "OUT-1", "d", OUTPUT);
    f.ok("fullscreen toggle");
    assert_eq!(snapshot(&mut f), before);
    f.ok("fullscreen toggle global");
    assert_covers(&mut f, "OUT-1", "d", Rect::new(0, 0, 2000, 600));
    assert_covers(&mut f, "OUT-2", "d", Rect::new(0, 0, 2000, 600));
    f.ok("fullscreen toggle global");
    assert_eq!(snapshot(&mut f), before);
    // One of several in a floating container.
    f.ok("[title=c] focus; focus parent; floating enable; focus child");
    assert_eq!(f.layout(), "a F[d] F[T[b c*]]");
    f.ok("fullscreen toggle");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
}

/// 156-fullscreen-focus.t, with the windows in tabs.
#[test]
fn focus_and_workspaces_meanwhile() {
    let mut f = Fixture::with_two_outputs();
    f.build("a T[b c*]");
    f.ok("fullscreen enable, focus left, focus up");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    assert_eq!(f.focused_name(), "c", "a direction leads to another output or nowhere");
    f.ok("workspace 3");
    assert_eq!(shown(&mut f), "");
    f.open("d");
    assert_eq!(shown(&mut f), "d (d)");
    f.ok("workspace 1");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    assert_eq!(f.focused_name(), "c");

    // It stays while the focus is on the other output.
    f.ok("focus output right");
    let e = f.open("e");
    assert_eq!(f.focused(), e);
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    assert_eq!(shown_on(&mut f, "OUT-2"), "e (e)");
    // There its window can also go fullscreen without taking the focus away.
    f.ok("[title=b] fullscreen enable");
    assert_eq!(f.focused(), e);
    assert_covers(&mut f, "OUT-1", "b", OUTPUT);

    // Focusing what is behind it ends it.
    f.ok("[title=a] focus");
    assert_eq!(shown(&mut f), "a (a) (b) (c) b");
}

#[test]
fn windows_that_open_and_close_meanwhile() {
    let mut f = Fixture::new();
    f.build("a T[b c*]");
    f.ok("fullscreen enable");
    f.open("d");
    assert_eq!(f.layout(), "a T[b c* d]");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    // A dialog of the fullscreen window shows on top of it (`popup_during_fullscreen smart`), others do not.
    let mut dialog = f.window_info("dialog");
    dialog.transient_for = f.tree.get(con(&f, "c")).window.as_ref().unwrap().id;
    let dialog = f.tree.manage(dialog);
    f.open_floating("other", (100, 100));
    assert_eq!(shown(&mut f), "dialog (dialog) c");
    f.tree.close(dialog);
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    // The next tab comes when it closes.
    let c = con(&f, "c");
    f.tree.close(c);
    assert_eq!(shown(&mut f), "other (other) a (a) (b) (d) d");
}

#[test]
fn popup_during_fullscreen() {
    use PopupDuringFullscreen::*;
    for (setting, expected) in [(Ignore, "c"), (LeaveFullscreen, "dialog (dialog) a (a) (b) (c) c"), (All, "dialog (dialog) c")] {
        let mut f = Fixture::with_settings(Settings { popup_during_fullscreen: setting, ..Settings::default() });
        f.build("a T[b c*]");
        f.ok("fullscreen enable");
        let mut dialog = f.window_info("dialog");
        dialog.transient_for = f.tree.get(con(&f, "c")).window.as_ref().unwrap().id;
        f.tree.manage(dialog);
        assert_eq!(shown(&mut f), expected);
    }
}

/// Moving containers about never leaves a workspace that is fullscreen but shows nothing.
#[test]
fn moved_between_workspaces() {
    let mut f = Fixture::new();
    f.build("a T[b c*]");
    f.ok("fullscreen enable, workspace 2");
    f.open("x");
    f.ok("[title=x] move container to workspace 1");
    f.ok("workspace 1");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    // It takes its fullscreen along.
    f.ok("move container to workspace 3");
    f.ok("workspace 3");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    f.ok("[title=a] mark m, [title=c] move container to mark m, workspace 1");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
}

/// A fullscreen container covers everything, whether or not it is the selected tab or on a visible workspace.
#[test]
fn without_being_selected() {
    let mut f = Fixture::with_two_outputs();
    f.build("a V[b T[c d*]]");
    f.ok("[title=a] move container to output right; [title=a] fullscreen enable");
    assert_covers(&mut f, "OUT-2", "a", Rect::new(1000, 0, 1000, 600));
    f.ok("[title=a] move container to workspace 1");
    assert_eq!(f.layout(), "V[b T[c d* a]]");
    assert_covers(&mut f, "OUT-1", "a", OUTPUT);

    let mut f = Fixture::with_two_outputs();
    f.build("a T[b*]");
    f.ok("fullscreen enable global, focus output right");
    f.ok("move workspace to output right");
    assert_ne!(f.tree.visible_workspace(f.tree.outputs()[0]), Some(f.ws_named("1")));
    assert_covers(&mut f, "OUT-1", "b", Rect::new(0, 0, 2000, 600));
}

#[test]
fn agents_see_their_own() {
    let mut f = Fixture::new();
    f.add_agent_output();
    let a = f.open_as("a", &agent());
    f.open_as("b", &agent());
    f.cmd_as(&agent(), "split v, layout tabbed");
    f.open_as("c", &agent());
    f.cmd_as(&agent(), "fullscreen enable");
    let snapshot = snapshot(&mut f);
    assert!(f.tree.exists(a));
    let items = &snapshot.output("AGENT-1").unwrap().items;
    assert!(matches!(items[..], [Item::Window { rect: Rect { x: 10_000, y: 0, width: 1280, height: 720 }, .. }]), "{items:?}");
}

/// 100-fullscreen.t and 531-fullscreen-on-given-output.t: windows that ask for it before they are there.
#[test]
fn windows_that_open_fullscreen() {
    let mut f = Fixture::with_two_outputs();
    f.build("a T[b c*]");
    let open = |f: &mut Fixture, name: &str, output: Option<&str>| {
        let mut info = f.window_info(name);
        (info.fullscreen, info.fullscreen_output) = (true, output.map(String::from));
        f.tree.manage(info)
    };
    open(&mut f, "d", None);
    assert_covers(&mut f, "OUT-1", "d", OUTPUT);
    assert_eq!((f.layout().as_str(), f.focused_name().as_str()), ("a T[b c d*]", "d"));
    // The next one replaces it.
    let e = open(&mut f, "e", Some("OUT-1"));
    assert_covers(&mut f, "OUT-1", "e", OUTPUT);
    f.tree.close(e);
    assert_eq!(shown(&mut f), "a (a) (b) (c) (d) d");
    // On another output the focus goes along.
    open(&mut f, "g", Some("OUT-2"));
    assert_covers(&mut f, "OUT-2", "g", Rect::new(1000, 0, 1000, 600));
    assert_eq!(f.focused_name(), "g");
    open(&mut f, "h", Some("unknown"));
    assert_covers(&mut f, "OUT-2", "h", Rect::new(1000, 0, 1000, 600));

    // Rules have the last word.
    let mut tiled = ri3_config::criteria::Criteria::default();
    tiled.add("title", Some("^tiled$"));
    f.tree.settings.for_window.push((tiled, "fullscreen disable".into()));
    f.ok("workspace 5");
    open(&mut f, "tiled", None);
    assert_eq!(shown_on(&mut f, "OUT-2"), "tiled (tiled)");
}

/// Whether `window`'s container is fullscreen, and whether the window is told so.
fn told(f: &mut Fixture, window: &str) -> (bool, bool) {
    let snapshot = snapshot(f);
    let id = f.tree.get(con(f, window)).window.as_ref().unwrap().id.unwrap();
    let placement = snapshot.placement(id).unwrap();
    (placement.fullscreen, placement.app_fullscreen)
}

/// What the compositor does when a window asks for fullscreen itself (`xdg_toplevel.set_fullscreen`).
fn window_asks(f: &mut Fixture, window: &str) {
    let con = con(f, window);
    let asked = f.tree.app_fullscreen_asked(con);
    f.ok(&format!("[con_id={}] fullscreen enable", con.0));
    f.tree.set_app_fullscreen(con, asked);
}

/// The command gives a window the whole output without telling it that it is fullscreen, like X11 windows in i3,
/// which keep their tabs and toolbars. Only one that asks for it is told.
#[test]
fn only_windows_that_ask_are_told() {
    let mut f = Fixture::new();
    f.build("a T[b c*]");
    let c = con(&f, "c");
    f.ok("fullscreen toggle");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    assert_eq!(told(&mut f, "c"), (true, false));
    // Asking in the command's fullscreen, and leaving it, gets back there.
    window_asks(&mut f, "c");
    assert_eq!((told(&mut f, "c"), f.tree.get(c).app_fullscreen), ((true, true), AppFullscreen::AskedInCommand));
    f.tree.set_app_fullscreen(c, AppFullscreen::No);
    assert_eq!(told(&mut f, "c"), (true, false));
    // The command ends both, like in i3.
    window_asks(&mut f, "c");
    f.ok("fullscreen toggle");
    assert_eq!((told(&mut f, "c"), f.tree.get(c).app_fullscreen), ((false, false), AppFullscreen::No));
    // Asking on its own.
    window_asks(&mut f, "c");
    assert_covers(&mut f, "OUT-1", "c", OUTPUT);
    assert_eq!((told(&mut f, "c"), f.tree.get(c).app_fullscreen), ((true, true), AppFullscreen::Asked));
    f.ok("fullscreen enable");
    assert_eq!(told(&mut f, "c"), (true, true), "nothing to do, as in i3");
    f.ok("fullscreen enable global");
    assert_eq!(told(&mut f, "c"), (true, false), "the command's now");
    f.ok("fullscreen disable");
    f.tree.set_app_fullscreen(c, AppFullscreen::Asked);
    assert_eq!((told(&mut f, "c"), f.tree.get(c).app_fullscreen), ((false, false), AppFullscreen::No));
}

/// Whatever ends a window's fullscreen, it is no longer told it is fullscreen when it gets it again by the command.
#[test]
fn other_ways_out_forget_that_it_asked() {
    let mut f = Fixture::new();
    f.build("a T[b c*]");
    window_asks(&mut f, "c");
    f.ok("[title=^b$] fullscreen enable");
    assert_eq!((told(&mut f, "b"), told(&mut f, "c")), ((true, false), (false, false)));
    window_asks(&mut f, "c");
    f.ok("[title=^a$] focus");
    assert_eq!(told(&mut f, "c"), (false, false), "focusing another window ends it, as in i3");
    f.ok("[title=^c$] fullscreen enable");
    assert_eq!(told(&mut f, "c"), (true, false));
    window_asks(&mut f, "c");
    f.ok("move scratchpad");
    f.ok("scratchpad show");
    assert_eq!(f.tree.get(con(&f, "c")).app_fullscreen, AppFullscreen::No);
}

/// A window that asks for fullscreen before it is there asked for it.
#[test]
fn windows_that_open_fullscreen_asked() {
    let mut f = Fixture::new();
    f.build("a");
    let mut info = f.window_info("b");
    info.fullscreen = true;
    f.tree.manage(info);
    assert_eq!(told(&mut f, "b"), (true, true));
}
