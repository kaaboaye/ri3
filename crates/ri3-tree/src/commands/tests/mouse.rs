//! Clicks and hovering (`mouse.rs`): hit-testing, `route_click` step by step (i3's `click.c`), and
//! focus_follows_mouse (`293-focus-follows-mouse.t`, `297-scroll-tabbed.t`, `320-mouse-bindings.t`).

use ri3_config::config::{self as cfg, Config};
use ri3_ipc::EventType;

use super::Fixture;
use crate::con::*;
use crate::mouse::*;
use crate::rect::Rect;
use crate::settings::{Settings, TilingDrag};

/// A fixture with `layout` built on the first workspace and rendered.
fn rendered(layout: &str) -> Fixture {
    let mut f = Fixture::new();
    f.build(layout);
    f.tree.render(&[]);
    f
}

pub(super) fn con(f: &Fixture, name: &str) -> ConId {
    f.tree.all_windows().into_iter().find(|&c| f.name(c) == name).unwrap_or_else(|| panic!("no window {name}"))
}

#[track_caller]
fn hit(f: &Fixture, x: i32, y: i32) -> (String, ClickDest) {
    let click = f.tree.click_at(x, y).unwrap_or_else(|| panic!("nothing at {x},{y}"));
    let c = f.tree.get(click.con);
    let name = if c.window.is_some() { f.name(click.con) } else { format!("{:?}", c.layout) };
    (name, click.dest)
}

fn press(button: u32) -> ClickInput {
    ClickInput { button, ..ClickInput::default() }
}

fn mod_press(button: u32) -> ClickInput {
    ClickInput { button, mod_pressed: true, ..ClickInput::default() }
}

/// Renders, hit-tests (x, y) and routes the click there.
fn click(f: &mut Fixture, x: i32, y: i32, input: ClickInput) -> ClickOutcome {
    click_with(f, x, y, input, None)
}

fn click_with(f: &mut Fixture, x: i32, y: i32, input: ClickInput, binding: Option<BindingScope>) -> ClickOutcome {
    f.tree.render(&[]);
    let target = f.tree.click_at(x, y).unwrap_or_else(|| panic!("nothing at {x},{y}"));
    f.tree.route_click(target, &input, binding, x, y)
}

fn floating(f: &mut Fixture, name: &str, size: (i32, i32)) -> (ConId, ConId) {
    let window = f.open_floating(name, size);
    f.tree.render(&[]);
    (window, f.tree.get(window).parent.unwrap())
}

use ClickDest::*;

#[test]
fn hit_testing_normal_borders() {
    // a: (0,0,500,600), titlebar 18px, 2px borders on the left, right and bottom.
    let f = rendered("a b*");
    assert_eq!(hit(&f, 250, 5), ("a".into(), Decoration));
    assert_eq!(hit(&f, 250, 300), ("a".into(), Inside));
    assert_eq!(hit(&f, 1, 300), ("a".into(), Border));
    assert_eq!(hit(&f, 499, 300), ("a".into(), Border));
    assert_eq!(hit(&f, 250, 599), ("a".into(), Border));
    assert_eq!(hit(&f, 750, 17), ("b".into(), Decoration));
    assert_eq!(hit(&f, 750, 18), ("b".into(), Inside));
    assert_eq!(f.tree.window_at(250, 300), Some(con(&f, "a")));
    assert_eq!(f.tree.window_at(250, 5), None);
    assert_eq!(f.tree.window_at(1, 300), None);
}

#[test]
fn hit_testing_pixel_borders() {
    let mut f = Fixture::with_settings(Settings { default_border: BorderStyle::Pixel, ..Settings::default() });
    f.build("a b");
    f.tree.render(&[]);
    assert_eq!(hit(&f, 250, 1), ("a".into(), Border));
    assert_eq!(hit(&f, 250, 5), ("a".into(), Inside));
    assert_eq!(hit(&f, 501, 5), ("b".into(), Border));
}

#[test]
fn hit_testing_tabs() {
    // Tabs of 333, 333 and 334 px; the selected tab's window below them.
    let f = rendered("T[a b c]");
    assert_eq!(hit(&f, 100, 5), ("a".into(), Decoration));
    assert_eq!(hit(&f, 400, 5), ("b".into(), Decoration));
    assert_eq!(hit(&f, 999, 17), ("c".into(), Decoration));
    assert_eq!(hit(&f, 500, 300), ("c".into(), Inside));
    assert_eq!(hit(&f, 1, 300), ("c".into(), Border));
    assert_eq!(f.tree.window_at(100, 5), None);

    // A split container in a tab: its tab hits the container, its windows have their own titlebars.
    let f = rendered("T[a H[b c]]");
    assert_eq!(hit(&f, 100, 5), ("a".into(), Decoration));
    assert_eq!(hit(&f, 750, 5), ("SplitH".into(), Decoration));
    assert_eq!(hit(&f, 250, 25), ("b".into(), Decoration));
    assert_eq!(hit(&f, 250, 300), ("b".into(), Inside));
    assert_eq!(hit(&f, 750, 300), ("c".into(), Inside));

    // Stacked titles are rows.
    let f = rendered("S[a b c]");
    assert_eq!(hit(&f, 500, 5), ("a".into(), Decoration));
    assert_eq!(hit(&f, 500, 40), ("c".into(), Decoration));
    assert_eq!(hit(&f, 500, 300), ("c".into(), Inside));
}

#[test]
fn hit_testing_floating_and_fullscreen() {
    let mut f = rendered("a b*");
    let (_, dc) = floating(&mut f, "d", (200, 100));
    assert_eq!(f.tree.get(dc).rect, Rect::new(398, 240, 204, 120));
    assert_eq!(hit(&f, 500, 300), ("d".into(), Inside));
    assert_eq!(hit(&f, 500, 245), ("d".into(), Decoration));
    assert_eq!(hit(&f, 399, 300), ("d".into(), Border));
    assert_eq!(hit(&f, 397, 300), ("a".into(), Inside));

    // The topmost floating window wins.
    let (_, ec) = floating(&mut f, "e", (200, 100));
    assert_eq!(f.tree.get(ec).rect, f.tree.get(dc).rect);
    assert_eq!(hit(&f, 500, 300), ("e".into(), Inside));
    f.ok("[title=d] focus");
    f.tree.render(&[]);
    assert_eq!(hit(&f, 500, 300), ("d".into(), Inside));

    // A fullscreen window covers the tiling windows and the floating ones that are not its popups.
    f.ok("[title=b] fullscreen enable");
    f.tree.render(&[]);
    assert_eq!(hit(&f, 500, 300), ("b".into(), Inside));
    assert_eq!(hit(&f, 100, 5), ("b".into(), Inside));
    // Its popups are drawn, and hit, above it.
    let mut popup = f.window_info("popup");
    popup.window_type = Some("dialog".into());
    popup.requested_size = Some((100, 50));
    popup.transient_for = f.tree.get(con(&f, "b")).window.as_ref().unwrap().id;
    f.tree.manage(popup);
    f.tree.render(&[]);
    assert_eq!(hit(&f, 500, 300), ("popup".into(), Inside));
    assert_eq!(hit(&f, 420, 300), ("b".into(), Inside));
}

#[test]
fn only_user_outputs_are_hit() {
    let mut f = Fixture::with_two_outputs();
    f.add_agent_output();
    f.open_as("agent-window", &super::agent());
    f.tree.render(&[]);
    assert_eq!(f.tree.click_at(10_100, 100), None);
    assert_eq!(f.tree.hover_target(10_100, 100), None);
    // Empty space is i3's root window.
    assert_eq!(f.tree.click_at(1500, 300), None);
}

#[test]
fn binding_scopes() {
    // i3's route_click: titlebars unless --exclude-titlebar, the window with --whole-window, the border with
    // --border.
    let plain = BindingScope::default();
    let whole = BindingScope { whole_window: true, ..plain };
    let border = BindingScope { border: true, ..plain };
    let no_title = BindingScope { exclude_titlebar: true, whole_window: true, ..plain };
    let mut f = rendered("a b*");
    let middle = press(BUTTON_MIDDLE);
    assert_eq!(click_with(&mut f, 250, 5, middle, Some(plain)), ClickOutcome::RunBinding);
    assert_eq!(click_with(&mut f, 250, 5, middle, Some(no_title)), ClickOutcome::PassThrough);
    assert_eq!(click_with(&mut f, 250, 300, middle, Some(plain)), ClickOutcome::PassThrough);
    assert_eq!(click_with(&mut f, 250, 300, middle, Some(whole)), ClickOutcome::RunBinding);
    assert_eq!(click_with(&mut f, 250, 300, middle, Some(no_title)), ClickOutcome::RunBinding);
    assert_eq!(click_with(&mut f, 1, 300, middle, Some(whole)), ClickOutcome::PassThrough);
    assert_eq!(click_with(&mut f, 1, 300, middle, Some(border)), ClickOutcome::RunBinding);

    // A binding that runs does not focus; a click that falls through does.
    let mut f = rendered("a b*");
    assert_eq!(click_with(&mut f, 250, 300, middle, Some(whole)), ClickOutcome::RunBinding);
    assert_eq!(f.focused_name(), "b");
    assert_eq!(click_with(&mut f, 250, 300, middle, Some(plain)), ClickOutcome::PassThrough);
    assert_eq!(f.focused_name(), "a");
}

#[test]
fn releases_without_binding_pass_through() {
    let mut f = rendered("a b*");
    let release = ClickInput { button: BUTTON_LEFT, release: true, ..ClickInput::default() };
    assert_eq!(click(&mut f, 250, 300, release), ClickOutcome::PassThrough);
    assert_eq!(f.focused_name(), "b");
    let binding = BindingScope { whole_window: true, ..BindingScope::default() };
    assert_eq!(click_with(&mut f, 250, 300, release, Some(binding)), ClickOutcome::RunBinding);
}

#[test]
fn clicks_focus_and_switch_workspaces() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.ok("focus output right");
    f.open("b");
    f.ok("focus output left");
    f.events();
    assert_eq!(click(&mut f, 1500, 300, press(BUTTON_LEFT)), ClickOutcome::PassThrough);
    assert_eq!((f.focused_name().as_str(), f.ws_name().as_str()), ("b", "2"));
    let events = f.events();
    assert!(events.contains(&(EventType::Workspace, "focus".into())), "{events:?}");
    assert!(events.contains(&(EventType::Window, "focus".into())), "{events:?}");
    // Mouse focus never warps the pointer.
    assert!(f.tree.take_effects().is_empty());

    // Clicking empty space shows that output's workspace (i3's root window).
    f.tree.close(con(&f, "b"));
    f.ok("focus output left");
    f.tree.click_on_root(1500, 300);
    assert_eq!(f.ws_name(), "2");
}

#[test]
fn clicks_raise_floating_windows() {
    let mut f = rendered("a");
    let (d, dc) = floating(&mut f, "d", (200, 100));
    let (_, ec) = floating(&mut f, "e", (100, 50));
    assert_eq!(f.tree.get(f.ws()).floating_nodes, [dc, ec]);
    // d is only visible around e.
    assert_eq!(click(&mut f, 410, 300, press(BUTTON_LEFT)), ClickOutcome::PassThrough);
    assert_eq!(f.focused(), d);
    assert_eq!(f.tree.get(f.ws()).floating_nodes, [ec, dc]);
}

#[test]
fn scrolling_on_tabs_switches_tabs() {
    // 297-scroll-tabbed.t: scrolling switches to the neighbouring tab of the selected one, without wrapping.
    let mut f = rendered("a T[b* c d]");
    let down = press(BUTTON_SCROLL_DOWN);
    let up = press(BUTTON_SCROLL_UP);
    assert_eq!(click(&mut f, 600, 5, down), ClickOutcome::PassThrough);
    assert_eq!(f.focused_name(), "c");
    click(&mut f, 600, 5, down);
    assert_eq!(f.focused_name(), "d");
    click(&mut f, 600, 5, down);
    assert_eq!(f.focused_name(), "d");
    click(&mut f, 600, 5, press(BUTTON_SCROLL_LEFT));
    assert_eq!(f.focused_name(), "c");
    // From outside the tabbed container.
    f.ok("[title=a] focus");
    click(&mut f, 600, 5, up);
    assert_eq!(f.focused_name(), "b");
    click(&mut f, 600, 5, up);
    assert_eq!(f.focused_name(), "b");
}

#[test]
fn scrolling_on_tabs_of_another_output() {
    // 297-scroll-tabbed.t: one workspace event.
    let mut f = Fixture::with_two_outputs();
    f.build("T[a b*]");
    f.ok("focus output right");
    f.events();
    click(&mut f, 10, 5, press(BUTTON_SCROLL_UP));
    assert_eq!(f.focused_name(), "a");
    let workspace_events: Vec<_> = f.events().into_iter().filter(|e| e.0 == EventType::Workspace).collect();
    assert_eq!(workspace_events, [(EventType::Workspace, "focus".into())]);
}

#[test]
fn clicking_tabs_cycles_between_contents_and_tab() {
    let mut f = rendered("T[a H[b c]]");
    f.ok("[title=a] focus");
    let h = f.tree.get(con(&f, "b")).parent.unwrap();
    click(&mut f, 750, 5, press(BUTTON_LEFT));
    assert_eq!(f.focused_name(), "c");
    // The tab's contents were focused: focus the tab.
    click(&mut f, 750, 5, press(BUTTON_LEFT));
    assert_eq!(f.focused(), h);
    // The tab was focused: back to its contents.
    click(&mut f, 750, 5, press(BUTTON_LEFT));
    assert_eq!(f.focused_name(), "c");
}

#[test]
fn modifier_drags_tiling_containers() {
    let mut f = rendered("a b*");
    let a = con(&f, "a");
    let drag = ClickOutcome::TilingDrag { con: a, use_threshold: false };
    assert_eq!(click(&mut f, 250, 300, mod_press(BUTTON_LEFT)), drag);
    // The drag starts before the click focuses anything.
    assert_eq!(f.focused_name(), "b");

    // Not without anywhere to drop it.
    let mut f = rendered("a");
    assert_eq!(click(&mut f, 250, 300, mod_press(BUTTON_LEFT)), ClickOutcome::PassThrough);
    // Not with tiling_drag off or titlebar.
    for mode in [TilingDrag::Off, TilingDrag::Titlebar] {
        let mut f = rendered("a b*");
        f.tree.settings.tiling_drag = mode;
        assert_eq!(click(&mut f, 250, 300, mod_press(BUTTON_LEFT)), ClickOutcome::PassThrough, "{mode:?}");
        assert_eq!(f.focused_name(), "a");
    }
}

#[test]
fn titlebar_drags_tiling_containers() {
    let mut f = rendered("a b*");
    let a = con(&f, "a");
    f.tree.settings.tiling_drag = TilingDrag::Titlebar;
    assert_eq!(click(&mut f, 250, 5, press(BUTTON_LEFT)), ClickOutcome::TilingDrag { con: a, use_threshold: true });
    assert_eq!(f.focused_name(), "a");
    // The modifier alone does not drag with `titlebar`, but does with `modifier+titlebar`.
    f.tree.settings.tiling_drag = TilingDrag::ModifierOrTitlebar;
    let tab = click(&mut f, 750, 5, press(BUTTON_LEFT));
    assert_eq!(tab, ClickOutcome::TilingDrag { con: con(&f, "b"), use_threshold: true });
    let inside = click(&mut f, 250, 300, mod_press(BUTTON_LEFT));
    assert_eq!(inside, ClickOutcome::TilingDrag { con: a, use_threshold: false });
}

#[test]
fn floating_windows_move_and_resize() {
    let mut f = rendered("a");
    let (_, dc) = floating(&mut f, "d", (200, 100));
    // d at (398, 240, 204, 120).
    let r#move = |use_threshold| ClickOutcome::FloatingMove { floating_con: dc, use_threshold };
    let resize = |corner, proportional| ClickOutcome::FloatingResize { floating_con: dc, corner, proportional };
    assert_eq!(click(&mut f, 500, 300, mod_press(BUTTON_LEFT)), r#move(false));
    assert_eq!(click(&mut f, 410, 260, mod_press(BUTTON_RIGHT)), resize(Corner::TopLeft, false));
    assert_eq!(click(&mut f, 590, 260, mod_press(BUTTON_RIGHT)), resize(Corner::TopRight, false));
    assert_eq!(click(&mut f, 410, 350, mod_press(BUTTON_RIGHT)), resize(Corner::BottomLeft, false));
    let shift = ClickInput { button: BUTTON_RIGHT, mod_pressed: true, shift: true, ..ClickInput::default() };
    assert_eq!(click(&mut f, 590, 350, shift), resize(Corner::BottomRight, true));
    // Right click on the titlebar, any click on the border.
    assert_eq!(click(&mut f, 590, 245, press(BUTTON_RIGHT)), resize(Corner::TopRight, false));
    assert_eq!(click(&mut f, 399, 350, press(BUTTON_LEFT)), resize(Corner::BottomLeft, false));
    // Plain clicks inside go to the client.
    assert_eq!(click(&mut f, 500, 300, press(BUTTON_LEFT)), ClickOutcome::PassThrough);
    // Dragging the titlebar moves, after the threshold when the click focused the window.
    assert_eq!(click(&mut f, 500, 245, press(BUTTON_LEFT)), r#move(false));
    f.ok("[title=a] focus");
    assert_eq!(click(&mut f, 500, 245, press(BUTTON_LEFT)), r#move(true));
    assert_eq!(f.focused_name(), "d");
}

#[test]
fn border_clicks_resize_tiling_containers() {
    let mut f = rendered("a b*");
    let (a, b) = (con(&f, "a"), con(&f, "b"));
    let horizontal = ClickOutcome::TilingResize {
        first: a,
        second: b,
        orientation: Orientation::Horizontal,
        initial_position: 500,
        use_threshold: false,
    };
    // a's right border and b's left border.
    assert_eq!(click(&mut f, 499, 300, press(BUTTON_LEFT)), horizontal);
    assert_eq!(click(&mut f, 501, 300, press(BUTTON_RIGHT)), horizontal);
    // Nothing left of a.
    assert_eq!(click(&mut f, 0, 300, press(BUTTON_LEFT)), ClickOutcome::PassThrough);
    // The middle button does not resize.
    assert_eq!(click(&mut f, 499, 300, press(BUTTON_MIDDLE)), ClickOutcome::PassThrough);

    // Titlebars resize vertically, after the threshold unless the window was focused already.
    let mut f = rendered("V[a b]");
    let (a, b) = (con(&f, "a"), con(&f, "b"));
    let vertical = |use_threshold| ClickOutcome::TilingResize {
        first: a,
        second: b,
        orientation: Orientation::Vertical,
        initial_position: 300,
        use_threshold,
    };
    assert_eq!(click(&mut f, 500, 305, press(BUTTON_LEFT)), vertical(false));
    f.ok("[title=a] focus");
    assert_eq!(click(&mut f, 500, 305, press(BUTTON_LEFT)), vertical(true));
    assert_eq!(click(&mut f, 500, 299, press(BUTTON_LEFT)), vertical(false));
    assert_eq!(click(&mut f, 500, 5, press(BUTTON_LEFT)), ClickOutcome::PassThrough);
}

#[test]
fn modifier_right_click_resizes_at_the_nearest_border() {
    let mut f = rendered("a b c*");
    let (a, b, c) = (con(&f, "a"), con(&f, "b"), con(&f, "c"));
    // b is (334, 0, 333, 600).
    let resize = |first, second| ClickOutcome::TilingResize {
        first,
        second,
        orientation: Orientation::Horizontal,
        initial_position: if first == a { 334 } else { 667 },
        use_threshold: false,
    };
    assert_eq!(click(&mut f, 640, 300, mod_press(BUTTON_RIGHT)), resize(b, c));
    assert_eq!(click(&mut f, 340, 300, mod_press(BUTTON_RIGHT)), resize(a, b));
    // Nearest to the top: nothing above b, and the click never reaches the client.
    assert_eq!(click(&mut f, 500, 30, mod_press(BUTTON_RIGHT)), ClickOutcome::Consume);
    assert_eq!(f.focused(), b);
}

#[test]
fn focus_follows_mouse_across_windows() {
    // 293-focus-follows-mouse.t
    let mut f = rendered("a b*");
    assert!(f.tree.focus_follows_mouse(250, 300));
    assert_eq!(f.focused_name(), "a");
    assert_eq!(f.window_events("focus"), ["a"]);
    assert!(!f.tree.focus_follows_mouse(250, 5));
    assert!(f.tree.focus_follows_mouse(750, 5));
    assert_eq!(f.focused_name(), "b");

    f.tree.settings.focus_follows_mouse = false;
    assert!(!f.tree.focus_follows_mouse(250, 300));
    assert_eq!(f.focused_name(), "b");
}

#[test]
fn focus_follows_mouse_over_tabs() {
    // 293-focus-follows-mouse.t: hovering a tab focuses what the container shows, it does not switch tabs.
    let mut f = rendered("T[a b*] c");
    let tabs = f.tree.get(con(&f, "a")).parent.unwrap();
    assert_eq!(f.tree.hover_target(10, 5), Some(tabs));
    f.ok("[title=c] focus");
    assert!(f.tree.focus_follows_mouse(10, 5));
    assert_eq!(f.focused_name(), "b");
    assert!(!f.tree.focus_follows_mouse(10, 5));
}

#[test]
fn focus_follows_mouse_does_not_raise() {
    // 293-focus-follows-mouse.t
    let mut f = rendered("a");
    let (d, dc) = floating(&mut f, "d", (200, 100));
    let (_, ec) = floating(&mut f, "e", (100, 50));
    assert!(f.tree.focus_follows_mouse(410, 300));
    assert_eq!(f.focused(), d);
    assert_eq!(f.tree.get(f.ws()).floating_nodes, [dc, ec]);
}

#[test]
fn focus_follows_mouse_across_outputs() {
    let mut f = Fixture::with_two_outputs();
    f.open("a");
    f.tree.render(&[]);
    f.events();
    // Empty space of the other output focuses its workspace.
    assert_eq!(f.tree.hover_target(1500, 300), Some(f.ws_named("2")));
    assert!(f.tree.focus_follows_mouse(1500, 300));
    assert_eq!(f.ws_name(), "2");
    assert!(f.events().contains(&(EventType::Workspace, "focus".into())));
    assert!(!f.tree.focus_follows_mouse(1600, 300));
    assert!(f.tree.focus_follows_mouse(500, 300));
    assert_eq!(f.focused_name(), "a");
    assert!(f.tree.take_effects().is_empty());
}

#[test]
fn mouse_settings_from_config() {
    let config = Config {
        tiling_drag: cfg::TilingDrag::ModifierOrTitlebar,
        focus_follows_mouse: false,
        ..Config::default()
    };
    let settings = Settings::from_config(&config, 18);
    assert_eq!((settings.tiling_drag, settings.focus_follows_mouse), (TilingDrag::ModifierOrTitlebar, false));
    let defaults = Settings::from_config(&Config::default(), 18);
    assert_eq!((defaults.tiling_drag, defaults.focus_follows_mouse), (TilingDrag::Modifier, true));
}
