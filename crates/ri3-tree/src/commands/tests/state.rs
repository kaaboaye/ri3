//! Floating, sticky, fullscreen, positions, and the commands that only produce effects or replies.

use ri3_config::command::KillMode;
use ri3_ipc::EventType;

use super::Fixture;
use crate::commands::Effect;
use crate::con::{FloatingState, FullscreenMode, Owner};

#[test]
fn floating_toggle_enable_disable() {
    let mut f = Fixture::new();
    let a = f.open("a");
    f.open("b");
    f.ok("[title=a] floating toggle");
    assert_eq!(f.tree.get(a).floating, FloatingState::UserOn);
    assert_eq!(f.layout(), "b* F[a]");
    f.ok("[title=a] floating enable");
    assert_eq!(f.layout(), "b* F[a]");
    f.ok("[title=a] floating disable");
    assert_eq!(f.tree.get(a).floating, FloatingState::UserOff);
    assert_eq!(f.layout(), "b* a");
    assert_eq!(f.window_events("floating"), ["a", "a"]);
}

#[test]
fn floating_windows_are_centered_on_their_workspace() {
    // 244-new-workspace-floating-enable-center.t
    let mut f = Fixture::new();
    f.open_floating("d", (400, 300));
    let fc = f.tree.get(f.focused()).parent.unwrap();
    assert_eq!(f.tree.get(fc).rect.center(), (500, 300));
}

#[test]
fn floating_size_limits() {
    // 189-floating-constraints.t
    let mut f = Fixture::new();
    f.tree.settings.floating_minimum_size = (300, 200);
    f.tree.settings.floating_maximum_size = (500, 400);
    let d = f.open_floating("small", (10, 10));
    let fc = f.tree.get(d).parent.unwrap();
    let border = f.tree.border_rect(d);
    let inner = |f: &Fixture| (f.tree.get(fc).rect.width + border.width, f.tree.get(fc).rect.height + border.height);
    assert_eq!(inner(&f), (300, 200));
    f.ok("resize set 900 900");
    assert_eq!(inner(&f), (500, 400));
}

#[test]
fn fullscreen_modes() {
    // 100-fullscreen.t, 225-ipc-window-fullscreen.t
    let mut f = Fixture::new();
    let a = f.open("a");
    let b = f.open("b");
    f.ok("fullscreen");
    assert_eq!(f.tree.get(b).fullscreen, FullscreenMode::Output);
    // Only one fullscreen container per workspace.
    f.ok("[title=a] fullscreen enable");
    assert_eq!((f.tree.get(a).fullscreen, f.tree.get(b).fullscreen), (FullscreenMode::Output, FullscreenMode::None));
    assert_eq!(f.focused(), a);
    f.ok("fullscreen toggle global");
    assert_eq!(f.tree.get(a).fullscreen, FullscreenMode::None);
    f.ok("fullscreen enable global");
    assert_eq!(f.tree.get(a).fullscreen, FullscreenMode::Global);
    f.ok("fullscreen disable");
    assert_eq!(f.tree.get(a).fullscreen, FullscreenMode::None);
    assert_eq!(f.window_events("fullscreen_mode"), ["b", "b", "a", "a", "a", "a"]);
    // Workspaces cannot be fullscreen.
    f.ok("focus parent, fullscreen");
    assert_eq!(f.tree.get(f.ws()).fullscreen, FullscreenMode::None);
}

#[test]
fn new_windows_open_behind_a_fullscreen_window() {
    // 156-fullscreen-focus.t
    let mut f = Fixture::new();
    let a = f.open("a");
    f.ok("fullscreen");
    let b = f.open("b");
    assert_eq!(f.focused(), a);
    f.ok("fullscreen disable");
    f.tree.close(a);
    assert_eq!(f.focused(), b);
}

#[test]
fn workspace_switch_leaves_global_fullscreen() {
    let mut f = Fixture::new();
    let a = f.open("a");
    f.ok("fullscreen global");
    f.ok("workspace 2");
    assert_eq!(f.tree.get(a).fullscreen, FullscreenMode::None);
}

#[test]
fn sticky_windows_follow_the_visible_workspace() {
    // 285-sticky.t
    let mut f = Fixture::new();
    f.open("t");
    let s = f.open_floating("s", (100, 100));
    f.ok("sticky enable");
    f.ok("workspace 2");
    assert_eq!(f.tree.workspace_of(s), Some(f.ws()));
    // It was focused before, so it keeps the focus.
    assert_eq!(f.focused(), s);
    f.ok("sticky toggle, workspace 1");
    assert_eq!(f.tree.workspace_of(s), Some(f.ws_named("2")));
    // Tiling windows only remember the flag.
    f.ok("[title=t] sticky enable, workspace 3");
    assert_eq!(f.tree.workspace_of(f.tree.find_window(crate::con::WindowId(1)).unwrap()), Some(f.ws_named("1")));
}

#[test]
fn move_position() {
    // 523-move-position-center.t
    let mut f = Fixture::new();
    let d = f.open_floating("d", (200, 100));
    let fc = f.tree.get(d).parent.unwrap();
    f.ok("move position 10 px 20 px");
    assert_eq!((f.tree.get(fc).rect.x, f.tree.get(fc).rect.y), (10, 20));
    f.ok("move position 50 ppt 50 ppt");
    assert_eq!((f.tree.get(fc).rect.x, f.tree.get(fc).rect.y), (500, 300));
    f.ok("move position center");
    assert_eq!(f.tree.get(fc).rect.center(), (500, 300));
    f.ok("move absolute position center");
    assert_eq!(f.tree.get(fc).rect.center(), (500, 300));
    assert_eq!(f.error("move position 5000 px 5000 px"), "Cannot move window/container out of bounds.");

    f.tree.set_pointer_position(&Owner::User, 990, 590);
    f.ok("move position mouse");
    let r = f.tree.get(fc).rect;
    assert_eq!((r.x + r.width, r.y + r.height), (1000, 600));

    let tiled = f.open("t");
    f.ok("floating disable");
    assert_eq!(
        f.error("move position 1 px 1 px"),
        "Cannot change position of a window/container because it is not floating."
    );
    assert!(!f.tree.get(tiled).floating.is_on());
}

#[test]
fn moving_a_floating_window_onto_another_output_changes_its_workspace() {
    let mut f = Fixture::with_two_outputs();
    let d = f.open_floating("d", (200, 100));
    f.ok("move position 1400 px 100 px");
    assert_eq!(f.tree.workspace_of(d), Some(f.ws_named("2")));
    // It was focused, so focus followed it.
    assert_eq!(f.ws_name(), "2");
}

#[test]
fn shortcuts_inhibitors_are_for_windows() {
    let mut f = Fixture::new();
    let (a, b) = (f.open("a"), f.open("b"));
    let window = |f: &Fixture, con| f.tree.get(con).window.as_ref().unwrap().id.unwrap();
    let outcome = f.ok("shortcuts_inhibitor disable");
    assert_eq!(outcome.effects, [Effect::ShortcutsInhibitor { window: window(&f, b), enable: false }]);
    let outcome = f.ok("[class=\"^a$\"] shortcuts_inhibitor enable");
    assert_eq!(outcome.effects, [Effect::ShortcutsInhibitor { window: window(&f, a), enable: true }]);
    f.ok("open");
    let outcome = f.tree.run_command_str("shortcuts_inhibitor enable", &Owner::User);
    assert!(!outcome.results[0].success, "not for an empty container");
}

#[test]
fn kill_produces_effects_and_closes_empty_containers() {
    // 164-kill-win-vs-client.t
    let mut f = Fixture::new();
    let a = f.open("a");
    let outcome = f.ok("kill");
    assert_eq!(
        outcome.effects,
        [Effect::Kill { window: f.tree.get(a).window.as_ref().unwrap().id.unwrap(), mode: KillMode::Window }]
    );
    let outcome = f.ok("kill client");
    assert!(matches!(outcome.effects[..], [Effect::Kill { mode: KillMode::Client, .. }]));
    f.ok("open");
    let placeholder = f.focused();
    let outcome = f.ok("kill");
    assert!(outcome.effects.is_empty());
    assert!(!f.tree.exists(placeholder));
    assert_eq!(f.focused(), a);
    // Killing a workspace kills everything on it.
    f.open("b");
    let outcome = f.ok("focus parent, kill");
    assert_eq!(Fixture::kills(&outcome).len(), 2);
}

#[test]
fn open_creates_a_placeholder_new_windows_fill() {
    let mut f = Fixture::new();
    f.open("a");
    f.ok("open");
    assert_eq!(f.layout(), "a _*");
    let b = f.open("b");
    assert_eq!(f.layout(), "a b*");
    assert_eq!(f.tree.get(f.ws()).nodes[1], b);
}

#[test]
fn effect_only_commands() {
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    let outcome = f.ok("exec foo; mode resize; exit; reload; restart; nop hi; debuglog on; shmlog 1024");
    assert_eq!(outcome.results.len(), 8);
    assert_eq!(
        outcome.effects,
        [
            Effect::Exec { command: "foo".into(), no_startup_id: false, owner: Owner::User },
            Effect::Mode { name: "resize".into() },
            Effect::Exit,
            Effect::Reload,
            Effect::Restart,
        ]
    );
    // `exec` with criteria runs once per match and does not touch the tree.
    let outcome = f.ok("[class=.] exec --no-startup-id bar");
    assert_eq!(outcome.effects.len(), 2);
    assert!(!outcome.tree_changed);
    let outcome = f.ok("exec foot; nop hi");
    assert!(!outcome.tree_changed);
    let outcome = f.ok("exec foot; focus left");
    assert!(outcome.tree_changed);
    let outcome = f.ok("[class=nope] exec bar");
    assert!(outcome.effects.is_empty());
    assert!(!outcome.tree_changed);
    let outcome = f.ok("bar mode toggle");
    assert!(matches!(outcome.effects[..], [Effect::Bar { .. }]));
    assert_eq!(f.error("append_layout /tmp/x.json"), "append_layout is not supported by ri3");
}

#[test]
fn window_focus_events() {
    // 219-ipc-window-focus.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    assert_eq!(f.window_events("focus"), ["a", "b"]);
    f.ok("focus left");
    assert_eq!(f.window_events("focus"), ["a"]);
    f.ok("focus left");
    assert_eq!(f.window_events("focus"), ["b"]);
    // Focusing a split container is not a window focus.
    f.ok("focus parent");
    assert!(f.window_events("focus").is_empty());
}

#[test]
fn urgency() {
    // 113-urgent.t, 277-ipc-window-urgent.t
    let mut f = Fixture::new();
    let a = f.open("a");
    f.open("b");
    f.events();
    f.tree.update_window(a, |w| w.urgent = true);
    assert!(f.tree.get(a).urgent);
    assert!(f.tree.get(f.ws()).urgent);
    let events = f.events();
    assert!(events.contains(&(EventType::Window, "urgent".into())));
    assert!(events.contains(&(EventType::Workspace, "urgent".into())));
    // Focusing clears it.
    f.ok("[urgent=latest] focus");
    assert_eq!(f.focused(), a);
    assert!(!f.tree.get(a).urgent && !f.tree.get(f.ws()).urgent);
    // The focused window never becomes urgent.
    f.tree.update_window(a, |w| w.urgent = false);
    f.tree.update_window(a, |w| w.urgent = true);
    assert!(!f.tree.get(a).urgent);
}

#[test]
fn warp_pointer_when_focus_changes_output() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    let outcome = f.ok("focus output right");
    assert_eq!(outcome.effects, [Effect::WarpPointer { x: 1500, y: 300 }]);
    // Not when the pointer is there already.
    f.tree.set_pointer_position(&Owner::User, 100, 100);
    let outcome = f.ok("focus output left");
    assert!(outcome.effects.is_empty(), "{:?}", outcome.effects);
    f.tree.settings.mouse_warping = false;
    assert!(f.ok("focus output right").effects.is_empty());
}
