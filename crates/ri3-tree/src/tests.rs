//! Layout and focus tests. Expected rectangles are what i3 4.25 computes for the same tree.

use crate::con::*;
use crate::rect::Rect;
use crate::settings::Settings;
use crate::tree::Tree;

fn window(n: u64) -> WindowInfo {
    WindowInfo { id: Some(WindowId(n)), class: Some(format!("app{n}")), title: Some(format!("w{n}")), ..Default::default() }
}

fn tree_with_output() -> (Tree, ConId) {
    let mut tree = Tree::new(Settings::default());
    let out = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    (tree, out)
}

#[test]
fn new_output_gets_workspace_1_and_focus() {
    let (tree, out) = tree_with_output();
    let ws = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws).name(), "1");
    assert_eq!(tree.focused(&Owner::User), Some(ws));
    let names: Vec<_> = tree.get(tree.root).nodes.iter().map(|&o| tree.get(o).name().to_string()).collect();
    assert_eq!(names, ["__i3", "OUT-1"]);
}

#[test]
fn windows_split_horizontally_with_titlebars() {
    let (mut tree, out) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    tree.render(&[]);
    assert_eq!(tree.focused(&Owner::User), Some(b));
    assert_eq!(tree.get(a).rect, Rect::new(0, 0, 500, 600));
    assert_eq!(tree.get(b).rect, Rect::new(500, 0, 500, 600));
    // Normal border: 2px sides and bottom, titlebar of deco_height on top.
    let d = tree.settings.deco_height;
    assert_eq!(tree.get(a).window_rect, Rect::new(2, d, 496, 600 - d - 2));
    assert_eq!(tree.get(a).deco_rect, Rect::new(0, 0, 500, d));
    let ws = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws).nodes, vec![a, b]);
}

#[test]
fn three_windows_share_rounding_like_i3() {
    let (mut tree, _) = tree_with_output();
    let ids: Vec<_> = (1..=3).map(|n| tree.manage(window(n))).collect();
    tree.render(&[]);
    let widths: Vec<_> = ids.iter().map(|&c| tree.get(c).rect.width).collect();
    assert_eq!(widths.iter().sum::<i32>(), 1000);
    // i3 rounds each share and hands the remainder out from the left.
    assert_eq!(widths, [334, 333, 333]);
}

#[test]
fn new_window_opens_after_focused_sibling() {
    let (mut tree, out) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    tree.focus(a, &Owner::User);
    let c = tree.manage(window(3));
    let ws = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws).nodes, vec![a, c, b]);
}

#[test]
fn closing_focused_window_focuses_previous() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    let _c = tree.manage(window(3));
    tree.focus(b, &Owner::User);
    tree.close(b);
    let focused = tree.focused(&Owner::User).unwrap();
    assert!(focused != b && tree.exists(focused));
    assert!(tree.get(focused).window.is_some());
    tree.close(a);
    assert!(tree.focused(&Owner::User).is_some());
}

#[test]
fn switching_away_from_empty_workspace_closes_it() {
    let (mut tree, _) = tree_with_output();
    let ws2 = tree.get_or_create_workspace("2", &Owner::User);
    tree.show_workspace(ws2, &Owner::User);
    assert!(tree.workspace_by_name("1").is_none(), "empty workspace 1 should be closed");
    let w = tree.manage(window(1));
    let ws3 = tree.get_or_create_workspace("3", &Owner::User);
    tree.show_workspace(ws3, &Owner::User);
    assert!(tree.workspace_by_name("2").is_some(), "workspace 2 has a window");
    assert_eq!(tree.workspace_of(w), tree.workspace_by_name("2"));
    let names: Vec<_> = tree.workspaces().iter().map(|&w| tree.get(w).name().to_string()).collect();
    assert_eq!(names, ["2", "3"]);
}

#[test]
fn workspaces_sort_by_number() {
    let (mut tree, out) = tree_with_output();
    tree.manage(window(1));
    for name in ["10", "3", "mail", "2"] {
        let ws = tree.get_or_create_workspace(name, &Owner::User);
        tree.show_workspace(ws, &Owner::User);
        tree.manage(window(name.len() as u64 + 10));
    }
    let content = tree.output_content(out);
    let names: Vec<_> = tree.get(content).nodes.iter().map(|&w| tree.get(w).name().to_string()).collect();
    assert_eq!(names, ["1", "2", "3", "10", "mail"]);
}

#[test]
fn tabbed_container_gives_each_tab_a_slice() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    // Wrap both into a tabbed container, as `layout tabbed` does.
    let ws = tree.workspace_of(a).unwrap();
    let tabbed = tree.open_con(ws);
    tree.get_mut(tabbed).layout = Layout::Tabbed;
    for c in [a, b] {
        tree.detach(c);
        tree.attach(c, tabbed, true);
    }
    tree.focus(b, &Owner::User);
    tree.render(&[]);
    let d = tree.settings.deco_height;
    assert_eq!(tree.get(a).deco_rect, Rect::new(0, 0, 500, d));
    assert_eq!(tree.get(b).deco_rect, Rect::new(500, 0, 500, d));
    assert_eq!(tree.get(a).rect, Rect::new(0, d, 1000, 600 - d));
    assert!(tree.is_window_visible(b));
    assert!(!tree.is_window_visible(a));
}

#[test]
fn dialogs_float_centered() {
    let (mut tree, _) = tree_with_output();
    tree.manage(window(1));
    let mut info = window(2);
    info.window_type = Some("dialog".into());
    info.requested_size = Some((400, 300));
    let d = tree.manage(info);
    assert!(tree.is_floating(d));
    tree.render(&[]);
    let fc = tree.floating_con_of(d).unwrap();
    let r = tree.get(fc).rect;
    assert_eq!((r.x + r.width / 2, r.y + r.height / 2), (500, 300));
    assert!(tree.is_window_visible(d));
    assert_eq!(tree.focused(&Owner::User), Some(d));
}

#[test]
fn new_floating_windows_are_kept_on_their_output() {
    // Astra's Mousepad on X11: GTK centers a Save As of 1203x936 (its size from a larger monitor) on a 1280x800 screen
    // at y = -68; i3 leaves its top off the screen.
    let mut tree = Tree::new(Settings::default());
    tree.add_output("AGENT", Rect::new(0, 0, 1280, 800), Owner::User);
    let parent = tree.manage(window(1));
    let mut info = window(2);
    info.window_type = Some("dialog".into());
    info.transient_for = Some(WindowId(1));
    info.requested_size = Some((1203, 936));
    info.requested_pos = Some((38, -68));
    let d = tree.manage(info);
    tree.render(&[]);
    let fc = tree.floating_con_of(d).unwrap();
    let r = tree.get(fc).rect;
    assert!(r.y >= 0 && r.x >= 0 && r.y + r.height <= 800 && r.x + r.width <= 1280, "{r:?}");
    assert_eq!((r.width, r.height), (1203 + tree.get(fc).rect.width - tree.get(d).window_rect.width, 800));
    let w = tree.get(d).window_rect;
    assert!(tree.get(d).rect.y + w.y >= 0 && w.height < 800, "the window itself, below its title: {w:?}");
    assert_eq!(tree.focused(&Owner::User), Some(d));
    assert!(tree.is_window_visible(parent));

    // One that fits but sticks out (a position from another layout): moved onto the output, at its size.
    let mut info = window(3);
    info.window_type = Some("dialog".into());
    info.requested_size = Some((400, 300));
    info.requested_pos = Some((1100, 700));
    let e = tree.manage(info);
    tree.render(&[]);
    let r = tree.get(tree.floating_con_of(e).unwrap()).rect;
    assert_eq!((r.x + r.width, r.y + r.height), (1280, 800));
    assert_eq!(tree.get(e).window_rect.width, 400);

    // One whose minimum size is larger than the output: as small as i3's size limits let it be (the window as large as
    // all outputs at most), its top left on the output.
    let mut info = window(4);
    info.window_type = Some("dialog".into());
    info.requested_size = Some((1500, 900));
    info.requested_pos = Some((-100, -50));
    info.min_size = Some((1400, 850));
    let f = tree.manage(info);
    tree.render(&[]);
    let r = tree.get(tree.floating_con_of(f).unwrap()).rect;
    assert_eq!((r.x, r.y), (0, 0));

    // A floating window that fits where it asked to be stays there.
    let mut info = window(5);
    info.window_type = Some("dialog".into());
    info.requested_size = Some((300, 200));
    info.requested_pos = Some((40, 60));
    let g = tree.manage(info);
    tree.render(&[]);
    let r = tree.get(tree.floating_con_of(g).unwrap()).rect;
    assert_eq!((r.x, r.y), (40, 60));
}

#[test]
fn agent_focus_is_independent() {
    let (mut tree, _) = tree_with_output();
    let agent = Owner::Agent("claude".into());
    tree.add_output("AGENT-claude", Rect::new(10000, 0, 1280, 720), agent.clone());
    let user_win = tree.manage(window(1));
    let mut info = window(2);
    info.owner = agent.clone();
    let agent_win = tree.manage(info);
    assert_eq!(tree.focused(&Owner::User), Some(user_win));
    assert_eq!(tree.focused(&agent), Some(agent_win));
    let agent_ws = tree.workspace_of(agent_win).unwrap();
    assert_eq!(tree.get(agent_ws).name(), "11");
    // Another user window still opens next to the user's focus.
    let user_win2 = tree.manage(window(3));
    assert_eq!(tree.workspace_of(user_win2), tree.workspace_of(user_win));
    assert_eq!(tree.focused(&agent), Some(agent_win));
}

#[test]
fn ipc_tree_has_i3_shape() {
    let (mut tree, _) = tree_with_output();
    tree.manage(window(1));
    tree.render(&[]);
    let t = tree.dump_tree();
    assert_eq!(t["type"], "root");
    let out = &t["nodes"][1];
    assert_eq!(out["type"], "output");
    assert_eq!(out["name"], "OUT-1");
    let kinds: Vec<_> = out["nodes"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["topdock", "content", "bottomdock"]);
    let ws = &out["nodes"][1]["nodes"][0];
    assert_eq!(ws["type"], "workspace");
    assert_eq!(ws["num"], 1);
    assert_eq!(ws["fullscreen_mode"], 1);
    let win = &ws["nodes"][0];
    assert_eq!(win["focused"], true);
    assert_eq!(win["window_properties"]["class"], "app1");
    assert_eq!(win["name"], "w1");
    let scratch = &t["nodes"][0]["nodes"][1]["nodes"][0];
    assert_eq!(scratch["name"], "__i3_scratch");
}

fn dock_window(id: u64, pos: (i32, i32), size: (i32, i32), reserved: ReservedEdges) -> WindowInfo {
    WindowInfo {
        id: Some(WindowId(id)),
        class: Some(format!("dock{id}")),
        title: Some(format!("d{id}")),
        window_type: Some("unknown".into()),
        is_dock: true,
        requested_pos: Some(pos),
        requested_size: Some(size),
        reserved,
        x11_id: Some(id as u32),
        ..Default::default()
    }
}

#[test]
fn dock_windows_reserve_space_and_never_take_focus() {
    let (mut tree, out) = tree_with_output();
    let app = tree.manage(window(1));
    assert_eq!(tree.focused(&Owner::User), Some(app));

    let top = tree.manage(dock_window(2, (0, 0), (30, 30), ReservedEdges::default()));
    assert!(tree.is_dock(top));
    assert_eq!(tree.focused(&Owner::User), Some(app), "dock must not steal focus");
    assert!(!tree.is_floating(top));

    tree.render(&[]);
    assert_eq!(tree.get(top).rect, Rect::new(0, 0, 1000, 30));
    assert_eq!(tree.get(top).window_rect, Rect::new(0, 0, 1000, 30));
    assert_eq!(tree.get(app).rect, Rect::new(0, 30, 1000, 570));

    // Bottom dock via coordinates (y >= height / 2) and strut_partial override to top.
    let bottom = tree.manage(dock_window(3, (0, 1000), (30, 25), ReservedEdges::default()));
    tree.render(&[]);
    assert_eq!(tree.get(bottom).rect, Rect::new(0, 575, 1000, 25));
    assert_eq!(tree.get(app).rect, Rect::new(0, 30, 1000, 545));

    // Dynamic _NET_WM_STRUT_PARTIAL change moves bottom dock to topdock.
    tree.update_dock_strut(bottom, ReservedEdges { top: 25, ..Default::default() });
    tree.render(&[]);
    assert_eq!(tree.get(top).rect, Rect::new(0, 0, 1000, 30));
    assert_eq!(tree.get(bottom).rect, Rect::new(0, 30, 1000, 25));
    assert_eq!(tree.get(app).rect, Rect::new(0, 55, 1000, 545));

    // Reconfiguring dock height updates both dock and workspace.
    assert!(tree.reconfigure_dock(top, None, None, Some(40)));
    tree.render(&[]);
    assert_eq!(tree.get(top).rect, Rect::new(0, 0, 1000, 40));
    assert_eq!(tree.get(bottom).rect, Rect::new(0, 40, 1000, 25));
    assert_eq!(tree.get(app).rect, Rect::new(0, 65, 1000, 535));

    // Layer-shell usable area coexists with X11 docks without overlap.
    tree.render(&[(out, Rect::new(0, 20, 1000, 560))]);
    assert_eq!(tree.get(top).rect, Rect::new(0, 20, 1000, 40));
    assert_eq!(tree.get(bottom).rect, Rect::new(0, 60, 1000, 25));
    assert_eq!(tree.get(app).rect, Rect::new(0, 85, 1000, 495));

    // Clicks pass through to the dock without focusing it; hover does not focus it.
    tree.render(&[]);
    let click = tree.click_at(100, 10).expect("hit dock");
    assert_eq!(click.con, top);
    assert_eq!(click.dest, crate::mouse::ClickDest::Inside);
    let outcome = tree.route_click(click, &crate::mouse::ClickInput { button: 1, ..Default::default() }, None, 100, 10);
    assert_eq!(outcome, crate::mouse::ClickOutcome::PassThrough);
    assert_eq!(tree.focused(&Owner::User), Some(app));
    assert_eq!(tree.hover_target(100, 10), tree.workspace_of(app));

    // Fullscreen hides docks and covers the whole output.
    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.render(&[]);
    assert_eq!(tree.get(app).rect, Rect::new(0, 0, 1000, 600));
    assert!(!tree.is_window_visible(top));
    assert!(!tree.is_window_visible(bottom));
    let snap = tree.snapshot(&[]);
    assert!(!snap.outputs[0].items.iter().any(|i| matches!(i, crate::snapshot::Item::Window { con, .. } if *con == top)));

    // Leaving fullscreen brings docks back.
    tree.run_command_str("fullscreen disable", &Owner::User);
    tree.render(&[]);
    assert!(tree.is_window_visible(top));
    assert!(tree.is_window_visible(bottom));

    // Closing one of multiple docks leaves the other intact.
    tree.close(bottom);
    tree.render(&[]);
    assert!(tree.exists(top));
    assert_eq!(tree.get(app).rect, Rect::new(0, 40, 1000, 560));

    // IPC get_tree shows dock windows inside dockarea.
    let dump = tree.dump_tree();
    let topdock = &dump["nodes"][1]["nodes"][0];
    assert_eq!(topdock["type"], "dockarea");
    assert_eq!(topdock["layout"], "dockarea");
    assert_eq!(topdock["name"], "topdock");
    assert_eq!(topdock["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(topdock["nodes"][0]["window_type"], "unknown");
    assert_eq!(topdock["nodes"][0]["focused"], false);
}

#[test]
fn dock_criteria_reconfigure_output_and_remove_output() {
    use ri3_config::criteria::{Criteria, Pattern};
    let settings = Settings {
        for_window: vec![(
            Criteria { class: Some(Pattern::Regex("dock2".into())), ..Criteria::default() },
            "move workspace current".into(),
        )],
        ..Settings::default()
    };
    let mut tree = Tree::new(settings);
    let out1 = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let out2 = tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
    let app = tree.manage(window(1));
    let mut info = dock_window(2, (0, 0), (1000, 30), ReservedEdges::default());
    info.transient_for = Some(WindowId(1)); // regression 102-dock.t: transient dock must not float
    let dock = tree.manage(info);
    assert!(tree.is_dock(dock));
    assert!(!tree.is_floating(dock));
    assert_eq!(tree.output_of(dock), Some(out1));

    // Command criteria must never match dock clients (264-dock-criteria.t).
    tree.run_command_str("[class=\"^dock2$\"] move workspace current", &Owner::User);
    tree.run_command_str("[class=\"^dock2$\"] fullscreen", &Owner::User);
    tree.run_command_str("[class=\"^dock2$\"] kill", &Owner::User);
    tree.run_command_str("[class=\"^dock2$\"] focus", &Owner::User);
    tree.run_command_str("[class=\"^dock2$\"] resize grow height 160 px", &Owner::User);
    assert!(tree.exists(dock));
    assert!(tree.is_dock(dock));
    assert_eq!(tree.focused(&Owner::User), Some(app));

    // Urgency on a dock does not crash (162-regress-dock-urgent.t).
    tree.set_urgent(dock, true);
    assert!(tree.get(dock).urgent);

    // Reconfiguring dock onto second output moves it there (526-reconfigure-dock.t).
    assert!(tree.reconfigure_dock(dock, Some(1000), Some(0), Some(30)));
    tree.render(&[]);
    assert_eq!(tree.output_of(dock), Some(out2));
    assert_eq!(tree.get(dock).rect, Rect::new(1000, 0, 1000, 30));

    // Removing the dock's output moves the dock to the surviving output, and waking it returns the dock.
    let dock1 = tree.manage(dock_window(3, (0, 0), (1000, 25), ReservedEdges::default()));
    tree.remove_output(out2);
    tree.render(&[]);
    assert!(tree.exists(dock));
    assert_eq!(tree.output_of(dock), Some(out1));
    assert_eq!(tree.get(dock1).rect, Rect::new(0, 0, 1000, 25));
    assert_eq!(tree.get(dock).rect, Rect::new(0, 25, 1000, 30));

    let out2_back = tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
    tree.render(&[]);
    assert_eq!(tree.output_of(dock), Some(out2_back), "displaced dock returns when its output comes back");
    assert_eq!(tree.output_of(dock1), Some(out1));
    assert_eq!(tree.get(dock1).rect, Rect::new(0, 0, 1000, 25));
    assert_eq!(tree.get(dock).rect, Rect::new(1000, 0, 1000, 30));
    assert_eq!(tree.get(app).rect, Rect::new(0, 25, 1000, 575));
    tree.close(dock1);
    tree.remove_output(out2_back);
    tree.render(&[]);

    // Save and restore preserves the dock in its dockarea.
    let saved = tree.save();
    let mut restored = Tree::new(Settings::default());
    restored.restore(saved).unwrap();
    let r_dock = restored.find_window(WindowId(2)).unwrap();
    assert!(restored.is_dock(r_dock));
    restored.render(&[]);
    assert_eq!(restored.get(r_dock).rect, Rect::new(0, 0, 1000, 30));
}

#[test]
fn tile_at_places_floating_window_next_to_tile_under_cursor() {
    let (mut tree, out) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    let c = tree.manage(window(3));
    tree.floating_enable(c, false, &Owner::User);
    tree.render(&[]);
    assert!(tree.is_floating(c));
    // Drop over window `a` (left half: x = 0..500): places `c` right after `a`.
    assert!(tree.tile_at(c, 100, 200, &Owner::User));
    assert!(!tree.is_floating(c));
    let ws = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws).nodes, vec![a, c, b]);
    assert_eq!(tree.focused(&Owner::User), Some(c));
}

#[test]
fn tile_back_returns_window_to_original_workspace_and_sibling() {
    let (mut tree, out) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    let c = tree.manage(window(3));
    tree.render(&[]);
    let (ws_name, neighbor) = tree.tiling_location(b);
    assert_eq!(ws_name.as_deref(), Some("1"));
    assert_eq!(neighbor, Some((a, true)));

    // Float `b` and move it onto workspace 2 (as during a cross-workspace drag).
    tree.floating_enable(b, false, &Owner::User);
    let ws2 = tree.get_or_create_workspace("2", &Owner::User);
    tree.show_workspace(ws2, &Owner::User);
    tree.floating_move_window_to(b, 100, 100, 120, 120, &Owner::User);
    assert_eq!(tree.workspace_of(b), Some(ws2));

    // Cancelling the drag puts `b` back on workspace 1 right between `a` and `c`.
    assert!(tree.tile_back(b, ws_name.as_deref(), neighbor, &Owner::User));
    assert!(!tree.is_floating(b));
    let ws1 = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws1).name(), "1");
    assert_eq!(tree.get(ws1).nodes, vec![a, b, c]);

    // Also test returning the first child (`a`, whose neighbor is `(b, false)`).
    let (ws_name_a, neighbor_a) = tree.tiling_location(a);
    assert_eq!(neighbor_a, Some((b, false)));
    tree.floating_enable(a, false, &Owner::User);
    let ws3 = tree.get_or_create_workspace("3", &Owner::User);
    tree.show_workspace(ws3, &Owner::User);
    tree.floating_move_window_to(a, 100, 100, 120, 120, &Owner::User);
    assert!(tree.tile_back(a, ws_name_a.as_deref(), neighbor_a, &Owner::User));
    assert_eq!(tree.get(ws1).nodes, vec![a, b, c]);
}

#[test]
fn floating_move_window_to_tracks_cursor_across_workspaces() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    tree.floating_enable(a, false, &Owner::User);
    tree.render(&[]);
    assert!(tree.floating_move_window_to(a, 120, 80, 160, 100, &Owner::User));
    tree.render(&[]);
    let r = tree.get(a).rect;
    let w = tree.get(a).window_rect;
    assert_eq!((r.x + w.x, r.y + w.y), (120, 80));
    let ws2 = tree.get_or_create_workspace("2", &Owner::User);
    tree.show_workspace(ws2, &Owner::User);
    assert!(tree.floating_move_window_to(a, 200, 150, 240, 170, &Owner::User));
    assert_eq!(tree.workspace_of(a), Some(ws2));
}

#[test]
fn restore_session_placement_restores_workspace_and_floating_rect() {
    let (mut tree, _) = tree_with_output();
    let con = tree.manage(window(1));
    tree.restore_session_placement(
        con,
        Some("3"),
        Some("OUT-1"),
        true,
        Some(Rect::new(100, 80, 420, 310)),
        true,
        false,
        &Owner::User,
    );
    tree.render(&[]);
    let ws = tree.workspace_of(con).unwrap();
    assert_eq!(tree.get(ws).name(), "3");
    assert!(tree.is_floating(con));
    assert!(tree.get(con).sticky);
    let fc = tree.floating_con_of(con).unwrap();
    assert_eq!(tree.get(fc).rect, Rect::new(100, 80, 420, 310));
}

#[test]
fn restore_session_placement_does_not_move_existing_workspace_between_outputs() {
    let (mut tree, out1) = tree_with_output();
    let out2 = tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 800), Owner::User);
    // Workspace "2" already lives on OUT-2.
    let ws2 = tree.workspace_named(&Owner::User, "2").expect("OUT-2 creates workspace 2");
    assert_eq!(tree.output_of(ws2), Some(out2));

    let con = tree.manage(window(1));
    // Saved session claims workspace "2" was on OUT-1: window goes to "2", but "2" stays on OUT-2.
    tree.restore_session_placement(con, Some("2"), Some("OUT-1"), false, None, false, false, &Owner::User);
    assert_eq!(tree.workspace_of(con), Some(ws2));
    assert_eq!(tree.output_of(ws2), Some(out2));

    // A brand-new workspace "9" is created on the saved output OUT-2.
    let con2 = tree.manage(window(2));
    tree.restore_session_placement(con2, Some("9"), Some("OUT-2"), false, None, false, false, &Owner::User);
    let ws9 = tree.workspace_of(con2).unwrap();
    assert_eq!(tree.get(ws9).name(), "9");
    assert_eq!(tree.output_of(ws9), Some(out2));
    assert_eq!(tree.output_of(tree.workspace_named(&Owner::User, "1").unwrap()), Some(out1));
}

#[test]
fn event_mask_and_direct_json_serialization() {
    use ri3_ipc::EventType;

    let (mut tree, _) = tree_with_output();
    tree.take_events();

    // Mask 0 records nothing while still updating announced_focus.
    tree.set_event_mask(0);
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    tree.run_command_str("workspace 2", &Owner::User);
    assert!(tree.take_events().is_empty());

    // Direct JSON serialization matches serde_json::Value dump_tree and preserves i3's dump_node key order.
    tree.render(&[]);
    let parsed: serde_json::Value = serde_json::from_slice(&tree.dump_tree_json()).unwrap();
    assert_eq!(parsed, tree.dump_tree());

    // Subscribing only to Window skips Workspace events and produces valid JSON matching dump_node.
    tree.set_event_mask(EventType::Window.bit());
    tree.run_command_str("workspace 1", &Owner::User);
    tree.run_command_str("focus left", &Owner::User);
    let events = tree.take_events();
    assert!(!events.is_empty());
    assert!(events.iter().all(|e| e.event_type == EventType::Window));
    let last: serde_json::Value = serde_json::from_slice(&events.last().unwrap().payload).unwrap();
    assert_eq!(last["change"], "focus");
    assert_eq!(last["container"]["id"], a.0);
    assert_eq!(last["container"]["output"], "OUT-1");
    assert_eq!(last["container"], tree.dump_node(a));
    let _ = b;
}

#[test]
fn dump_node_json_matches_golden_i3_key_order() {
    let (mut tree, _) = tree_with_output();
    let mut info = window(1);
    info.class = Some("App".into());
    info.instance = Some("app".into());
    info.title = Some("Hello".into());
    info.pid = Some(4242);
    let con = tree.manage(info);
    tree.run_command_str("title_format \"<b>%title</b>\"", &Owner::User);
    tree.render(&[]);

    // Exact golden JSON for a window node (asserts field names, values, and exact i3 dump_node key order).
    let win_json = String::from_utf8(tree.dump_node_json(con)).unwrap();
    let expected_win = format!(
        concat!(
            r#"{{"id":{id},"type":"con","orientation":"none","scratchpad_state":"none","#,
            r#""percent":1.0,"urgent":false,"marks":[],"focused":true,"output":"OUT-1","#,
            r#""layout":"splith","workspace_layout":"default","last_split_layout":"splith","#,
            r#""border":"normal","current_border_width":2,"#,
            r#""rect":{{"x":0,"y":0,"width":1000,"height":600}},"#,
            r#""deco_rect":{{"x":0,"y":0,"width":1000,"height":18}},"#,
            r#""actual_deco_rect":{{"x":0,"y":0,"width":1000,"height":18}},"#,
            r#""window_rect":{{"x":2,"y":18,"width":996,"height":580}},"#,
            r#""geometry":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""name":"Hello","title_format":"<b>%title</b>","window_icon_padding":-1,"#,
            r#""window":null,"window_type":"normal","#,
            r#""window_properties":{{"class":"App","instance":"app","title":"Hello","transient_for":null}},"#,
            r#""nodes":[],"floating_nodes":[],"focus":[],"fullscreen_mode":0,"sticky":false,"#,
            r#""floating":"auto_off","swallows":[],"app_id":"App","shell":"xdg_shell","pid":4242}}"#,
        ),
        id = con.0,
    );
    assert_eq!(win_json, expected_win);

    // Exact golden JSON for a workspace node (num and gaps after window_icon_padding, output after focused).
    let ws = tree.workspace_of(con).unwrap();
    let ws_json = String::from_utf8(tree.dump_node_json(ws)).unwrap();
    let expected_ws = format!(
        concat!(
            r#"{{"id":{ws_id},"type":"workspace","orientation":"horizontal","scratchpad_state":"none","#,
            r#""percent":null,"urgent":false,"marks":[],"focused":false,"output":"OUT-1","#,
            r#""layout":"splith","workspace_layout":"default","last_split_layout":"splith","#,
            r#""border":"normal","current_border_width":-1,"#,
            r#""rect":{{"x":0,"y":0,"width":1000,"height":600}},"#,
            r#""deco_rect":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""window_rect":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""geometry":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""name":"1","window_icon_padding":-1,"num":1,"#,
            r#""gaps":{{"inner":0,"outer":0,"top":0,"right":0,"bottom":0,"left":0}},"#,
            r#""window":null,"window_type":null,"nodes":[{win}],"floating_nodes":[],"#,
            r#""focus":[{win_id}],"fullscreen_mode":1,"sticky":false,"floating":"auto_off","swallows":[]}}"#,
        ),
        ws_id = ws.0,
        win = expected_win,
        win_id = con.0,
    );
    assert_eq!(ws_json, expected_ws);
}

#[test]
fn fullscreen_con_handles_large_tree_bfs() {
    let (mut tree, _) = tree_with_output();
    let mut last = ConId(0);
    for i in 1..=70u64 {
        last = tree.manage(window(i));
    }
    tree.run_command_str("fullscreen enable", &Owner::User);
    let ws = tree.workspace_of(last).unwrap();
    assert_eq!(tree.fullscreen_con(ws, FullscreenMode::Output), Some(last));
    assert_eq!(tree.fullscreen_con(last, FullscreenMode::Output), None);
}

#[test]
fn dump_node_matches_i3_orientation_last_split_border_and_outer_gap() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    tree.manage(window(2));
    let ws = tree.workspace_of(a).unwrap();
    // Split vertically, then switch to tabbed: i3 dumps `orientation` from navigation_orientation
    // ("horizontal" for tabbed, "vertical" for stacked, "none" for leaves) and `last_split_layout`
    // from current `layout` ("splith" unless currently splitv).
    tree.run_command_str("layout splitv", &Owner::User);
    let split = tree.get(a).parent.unwrap();
    assert_eq!(tree.dump_node(split)["orientation"], "vertical");
    assert_eq!(tree.dump_node(split)["last_split_layout"], "splitv");
    tree.run_command_str("layout tabbed", &Owner::User);
    assert_eq!(tree.dump_node(split)["orientation"], "horizontal");
    assert_eq!(tree.dump_node(split)["last_split_layout"], "splith");
    tree.run_command_str("layout stacking", &Owner::User);
    assert_eq!(tree.dump_node(split)["orientation"], "vertical");
    assert_eq!(tree.dump_node(split)["last_split_layout"], "splith");
    assert_eq!(tree.dump_node(a)["orientation"], "none");
    // Workspace and split have raw border_width -1, window has 2.
    assert_eq!(tree.dump_node(ws)["current_border_width"], -1);
    assert_eq!(tree.dump_node(split)["current_border_width"], -1);
    assert_eq!(tree.dump_node(a)["current_border_width"], 2);
    // `gaps.outer` mirrors `gaps.top`, like i3's `dump_gaps`.
    tree.run_command_str("gaps top current set 12", &Owner::User);
    let gaps = &tree.dump_node(ws)["gaps"];
    assert_eq!(gaps["top"], 12);
    assert_eq!(gaps["outer"], 12);
}

#[test]
fn manage_stores_requested_pos_in_geometry() {
    let (mut tree, _) = tree_with_output();
    let mut info = window(1);
    info.requested_size = Some((300, 200));
    info.requested_pos = Some((40, 60));
    let con = tree.manage(info);
    assert_eq!(tree.get(con).geometry, Rect::new(40, 60, 300, 200));
}

#[test]
fn for_window_moving_to_scratchpad_does_not_focus_scratchpad() {
    let mut criteria = ri3_config::criteria::Criteria::default();
    criteria.add("class", Some("^sc$"));
    let settings = Settings { for_window: vec![(criteria, "move scratchpad".into())], ..Settings::default() };
    let mut tree = Tree::new(settings);
    tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let a = tree.manage(window(1));
    let mut sc_info = window(2);
    sc_info.class = Some("sc".into());
    let sc = tree.manage(sc_info);
    assert_eq!(tree.workspace_of(sc), Some(tree.scratch_workspace));
    assert_eq!(tree.focused(&Owner::User), Some(a));
}

#[test]
fn update_window_remanages_on_title_role_machine_urgent() {
    let mut by_title = ri3_config::criteria::Criteria::default();
    by_title.add("title", Some("^late$"));
    let mut by_role = ri3_config::criteria::Criteria::default();
    by_role.add("window_role", Some("^pop-up$"));
    let mut by_machine = ri3_config::criteria::Criteria::default();
    by_machine.add("machine", Some("^box$"));
    let settings = Settings {
        for_window: vec![
            (by_title, "mark t".into()),
            (by_role, "mark r".into()),
            (by_machine, "mark m".into()),
        ],
        ..Settings::default()
    };
    let mut tree = Tree::new(settings);
    tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let con = tree.manage(window(1));
    tree.take_events();

    tree.update_window(con, |w| w.title = Some("late".into()));
    assert!(tree.get(con).marks.contains(&"t".to_string()));
    let events = tree.take_events();
    let mark_pos = events.iter().position(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "mark");
    let title_pos = events.iter().position(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "title");
    assert!(mark_pos.is_some() && title_pos.is_some() && mark_pos < title_pos);

    tree.update_window(con, |w| w.window_role = Some("pop-up".into()));
    assert!(tree.get(con).marks.contains(&"r".to_string()));

    tree.update_window(con, |w| w.machine = Some("box".into()));
    assert!(tree.get(con).marks.contains(&"m".to_string()));
}

#[test]
fn rect_sanitize_clamps_to_at_least_one() {
    assert_eq!(Rect::new(5, 6, 0, -10).sanitize(), Rect::new(5, 6, 1, 1));
    assert_eq!(Rect::new(5, 6, 10, 20).sanitize(), Rect::new(5, 6, 10, 20));
}

#[test]
fn empty_workspace_has_no_deco_into_frame_and_skips_inner_gaps() {
    let settings = Settings {
        gaps: Gaps { inner: 20, top: 0, right: 0, bottom: 0, left: 0 },
        ..Settings::default()
    };
    let mut tree = Tree::new(settings);
    let out = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let ws1 = tree.visible_workspace(out).unwrap();
    tree.render(&[]);
    assert_eq!(tree.effective_border_style(ws1), BorderStyle::None);
    assert!(!tree.draws_deco_into_frame(ws1));
    assert_eq!(tree.get(ws1).rect, Rect::new(0, 0, 1000, 600));

    // Also when hidden (switch to ws2 while ws1 has a tabbed layout): workspace itself is never inset by inner gaps.
    tree.manage(window(1));
    tree.run_command_str("layout tabbed", &Owner::User);
    tree.run_command_str("workspace 2", &Owner::User);
    tree.render(&[]);
    assert_eq!(tree.get(ws1).rect, Rect::new(0, 0, 1000, 600));
}

#[test]
fn floating_enable_renders_initial_geometry_behind_fullscreen() {
    let settings = Settings {
        popup_during_fullscreen: crate::settings::PopupDuringFullscreen::Ignore,
        ..Settings::default()
    };
    let mut tree = Tree::new(settings);
    tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    tree.manage(window(1));
    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.render(&[]);

    let mut dialog = window(2);
    dialog.window_type = Some("dialog".into());
    dialog.requested_size = Some((300, 200));
    let d = tree.manage(dialog);
    tree.render(&[]);

    assert!(!tree.get(d).mapped);
    assert_eq!(tree.get(d).window_rect.width, 300);
    assert_eq!(tree.get(d).window_rect.height, 200);
}

#[test]
fn fullscreen_workspace_keeps_outer_gaps_in_rect() {
    let settings = Settings {
        gaps: Gaps { inner: 0, top: 10, right: 10, bottom: 10, left: 10 },
        ..Settings::default()
    };
    let mut tree = Tree::new(settings);
    tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let a = tree.manage(window(1));
    let ws1 = tree.workspace_of(a).unwrap();
    tree.render(&[]);
    let before = tree.get(ws1).rect;
    assert_eq!(before, Rect::new(10, 10, 980, 580));

    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.render(&[]);
    assert_eq!(tree.get(ws1).rect, before);
    assert_eq!(tree.get(a).rect, Rect::new(0, 0, 1000, 600));

    // Also when ws1 is hidden (rendered via render_hidden_workspaces -> render_workspace).
    tree.run_command_str("workspace 2", &Owner::User);
    tree.render(&[]);
    assert_eq!(tree.get(ws1).rect, before);
}

#[test]
fn workspace_gaps_subtract_global_and_reapply_on_reload() {
    let config = ri3_config::Config::from_str(
        "gaps inner 10\ngaps outer 20\nworkspace 1 gaps inner 5\nworkspace 2 gaps top 30\n",
        "<test>",
    )
    .config;
    let settings = Settings::from_config(&config, 18);
    let mut tree = Tree::new(settings);
    let out = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let ws1 = tree.visible_workspace(out).unwrap();
    // Effective inner gap on ws 1 is 5, so stored delta is 5 - 10 = -5; outer stays at global 20 (delta 0).
    assert_eq!(tree.get(ws1).gaps, Gaps { inner: -5, top: 0, right: 0, bottom: 0, left: 0 });
    assert_eq!(tree.effective_gaps(ws1), Gaps { inner: 5, top: 20, right: 20, bottom: 20, left: 20 });

    // Workspace matched by number ("2: mail" matches "workspace 2 gaps top 30").
    tree.run_command_str("workspace \"2: mail\"", &Owner::User);
    let ws2 = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.get(ws2).gaps, Gaps { inner: 0, top: 10, right: 0, bottom: 0, left: 0 });
    assert_eq!(tree.effective_gaps(ws2), Gaps { inner: 10, top: 30, right: 20, bottom: 20, left: 20 });

    // Command changes gaps, then reload (apply_settings) resets them to the new config.
    tree.run_command_str("gaps inner current set 99", &Owner::User);
    assert_eq!(tree.effective_gaps(ws2).inner, 99);
    let reloaded = ri3_config::Config::from_str("gaps inner 4\n", "<test>").config;
    tree.apply_settings(Settings::from_config(&reloaded, 18));
    assert_eq!(tree.get(ws2).gaps, Gaps::default());
    assert_eq!(tree.effective_gaps(ws2).inner, 4);
}

#[test]
fn show_workspace_next_on_hidden_move_and_fullscreen() {
    let (mut tree, out) = tree_with_output();
    let content = tree.output_content(out);
    let a = tree.manage(window(1));
    let ws1 = tree.workspace_of(a).unwrap();
    tree.run_command_str("workspace 2", &Owner::User);
    let b = tree.manage(window(2));
    let ws2 = tree.workspace_of(b).unwrap();
    tree.run_command_str("workspace 3", &Owner::User);
    let c = tree.manage(window(3));
    let ws3 = tree.workspace_of(c).unwrap();
    // Order in content.focus is [ws3, ws2, ws1].
    assert_eq!(tree.get(content).focus, vec![ws3, ws2, ws1]);

    // Enabling fullscreen on a window in hidden ws1 puts ws1 second in content.focus.
    tree.run_command_str(&format!("[con_id={}] fullscreen enable", a.0), &Owner::User);
    assert_eq!(tree.get(content).focus, vec![ws3, ws1, ws2]);

    // Moving a window to hidden ws2 puts ws2 second in content.focus.
    tree.run_command_str("move container to workspace 2", &Owner::User);
    assert_eq!(tree.get(content).focus, vec![ws3, ws2, ws1]);
}

#[test]
fn focus_initial_output_uses_pointer_or_first_output() {
    let mut tree = Tree::new(Settings::default());
    let o1 = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let o2 = tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
    tree.set_pointer_position(&Owner::User, 1500, 300);
    tree.focus_initial_output(&Owner::User);
    assert_eq!(tree.focused_output(&Owner::User), Some(o2));

    tree.set_pointer_position(&Owner::User, 100, 100);
    tree.focus_initial_output(&Owner::User);
    assert_eq!(tree.focused_output(&Owner::User), Some(o1));
}

#[test]
fn announce_focus_emits_when_window_fills_empty_container() {
    let (mut tree, _) = tree_with_output();
    tree.run_command_str("open", &Owner::User);
    tree.take_events();
    let con = tree.manage(window(1));
    let events = tree.take_events();
    let has_focus = events.iter().any(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "focus");
    assert!(has_focus, "opening a window in a focused empty container must emit window::focus");
    assert_eq!(tree.focused(&Owner::User), Some(con));
}

#[test]
fn replacement_workspace_under_global_fullscreen_has_output_rect() {
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let o2 = tree.add_output("OUT-2", Rect::new(1280, 0, 1920, 1080), Owner::User);
    tree.run_command_str("focus right", &Owner::User);
    tree.run_command_str("workspace number 4: mail", &Owner::User);
    tree.manage(window(1));
    tree.run_command_str("fullscreen toggle global", &Owner::User);
    tree.run_command_str("move workspace to output primary", &Owner::User);
    tree.render(&[]);
    let ws = tree.visible_workspace(o2).unwrap();
    assert_eq!(tree.get(ws).rect, Rect::new(1280, 0, 1920, 1080));
}

#[test]
fn gaps_change_while_fullscreen_does_not_alter_workspace_rect() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let ws1 = tree.workspace_of(a).unwrap();
    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.render(&[]);
    let before = tree.get(ws1).rect;
    assert_eq!(before, Rect::new(0, 0, 1000, 600));

    tree.run_command_str("gaps vertical current toggle 20", &Owner::User);
    tree.render(&[]);
    // Like i3's `render_output`, workspace rect stays untouched while a window on it is fullscreen.
    assert_eq!(tree.get(ws1).rect, before);
}

#[test]
fn announce_focus_skips_fullscreen_covered_window_until_uncovered() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(window(1));
    tree.run_command_str("mark m1, fullscreen enable", &Owner::User);
    tree.take_events();

    // Open an empty container and a window behind fullscreen w1: focus moves to w2 in the tree,
    // but w2 is covered by fullscreen w1 so no window::focus event is emitted yet (like i3's x_push_changes).
    tree.run_command_str("open", &Owner::User);
    let w2 = tree.manage(window(2));
    assert_eq!(tree.focused(&Owner::User), Some(w2));
    let events = tree.take_events();
    assert!(!events.iter().any(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "focus"));

    // Swapping w2 with fullscreen w1 makes w2 fullscreen (uncovered): now window::focus fires for w2.
    tree.run_command_str("swap container with mark m1", &Owner::User);
    let events = tree.take_events();
    let focus_events: Vec<_> =
        events.iter().filter(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "focus").collect();
    assert_eq!(focus_events.len(), 1);
    let _ = w1;
}

#[test]
fn move_urgent_tiled_window_to_scratchpad_clears_workspace_urgency() {
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    let ws1 = tree.workspace_of(a).unwrap();
    tree.focus(a, &Owner::User);
    tree.set_urgent(b, true);
    assert!(tree.get(ws1).urgent);

    tree.run_command_str(&format!("[con_id={}] move scratchpad", b.0), &Owner::User);
    assert!(!tree.get(ws1).urgent);
}

#[test]
fn move_workspace_to_output_warps_pointer_to_destination_output() {
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(1280, 0, 1080, 1920), Owner::User);
    tree.render(&[]);
    tree.set_pointer_position(&Owner::User, 0, 0);
    let outcome = tree.run_command_str("move workspace to output OUT-2", &Owner::User);
    assert_eq!(outcome.effects, [crate::commands::Effect::WarpPointer { x: 1820, y: 960 }]);
}

#[test]
fn unfocused_sticky_window_does_not_steal_focus_and_follows_into_fullscreen_workspace() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    tree.run_command_str("sticky enable", &Owner::User);
    tree.run_command_str("[all] floating enable", &Owner::User);
    let w3 = tree.manage(window(3));
    assert_eq!(tree.focused(&Owner::User), Some(w3));

    // Switch to empty workspace 3: sticky w2 follows unfocused, workspace 3 itself stays focused.
    tree.run_command_str("workspace --no-auto-back-and-forth 3", &Owner::User);
    let ws3 = tree.workspace_named(&Owner::User, "3").unwrap();
    assert_eq!(tree.focused(&Owner::User), Some(ws3));
    assert_eq!(tree.workspace_of(w2), Some(ws3));

    // Switch back to workspace 1: unfocused sticky w2 follows back without stealing focus from w3.
    tree.run_command_str("workspace 1", &Owner::User);
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    assert_eq!(tree.workspace_of(w2), Some(ws1));
    assert_eq!(tree.focused(&Owner::User), Some(w3));

    // Same when workspace 1 has a fullscreen window: sticky w2 still follows back to workspace 1.
    tree.run_command_str("workspace --no-auto-back-and-forth 3", &Owner::User);
    tree.run_command_str(&format!("[con_id={}] fullscreen enable", w1.0), &Owner::User);
    tree.run_command_str("workspace 1", &Owner::User);
    assert_eq!(tree.workspace_of(w2), Some(ws1));
    assert_eq!(tree.focused(&Owner::User), Some(w1));
}

#[test]
fn move_scratchpad_on_focused_workspace_does_not_emit_internal_workspace_focus() {
    let (mut tree, _) = tree_with_output();
    tree.manage(window(1));
    tree.run_command_str("open", &Owner::User);
    tree.run_command_str("focus parent", &Owner::User);
    tree.take_events();

    tree.run_command_str("move scratchpad", &Owner::User);
    let events = tree.take_events();
    let ws_focus = events
        .iter()
        .any(|e| e.event_type == ri3_ipc::EventType::Workspace && e.change == "focus");
    assert!(!ws_focus, "moving a focused workspace's children to scratchpad must not emit workspace::focus");
}

#[test]
fn manage_pushes_sticky_windows_to_visible_workspace() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    tree.run_command_str("sticky enable", &Owner::User);
    tree.run_command_str("[all] floating enable", &Owner::User);
    tree.run_command_str("workspace --no-auto-back-and-forth 3", &Owner::User);
    assert_eq!(tree.focused(&Owner::User), Some(w2));
    tree.enable_fullscreen(w1, FullscreenMode::Output, &Owner::User);

    // Switching to workspace 1 with focused sticky w2 leaves w2 on workspace 3 because w1 is fullscreen.
    tree.run_command_str("workspace 1", &Owner::User);
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    let ws3 = tree.workspace_named(&Owner::User, "3").unwrap();
    assert_eq!(tree.workspace_of(w2), Some(ws3));

    // Managing a new window calls push_sticky_windows(focused), pulling sticky w2 onto visible ws1 and closing empty ws3.
    tree.manage(window(3));
    assert_eq!(tree.workspace_of(w2), Some(ws1));
    assert!(tree.workspace_named(&Owner::User, "3").is_none());
}

#[test]
fn close_raises_next_focused_floating_window() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(WindowInfo {
        id: Some(WindowId(1)),
        window_type: Some("dialog".into()),
        ..Default::default()
    });
    let w2 = tree.manage(window(2));
    tree.run_command_str("fullscreen enable global", &Owner::User);
    let w3 = tree.manage(WindowInfo {
        id: Some(WindowId(3)),
        window_type: Some("dialog".into()),
        ..Default::default()
    });
    let ws = tree.workspace_of(w1).unwrap();
    let fc1 = tree.floating_con_of(w1).unwrap();
    let fc3 = tree.floating_con_of(w3).unwrap();
    // Before closing w2, w3 was auto-floated behind fullscreen without raising, so fc3 is at index 0.
    assert_eq!(tree.get(ws).floating_nodes, vec![fc3, fc1]);

    // Closing w2 hands focus to w3 and must raise fc3 above fc1 (i3's con_activate in tree_close_internal).
    tree.close(w2);
    assert_eq!(tree.focused(&Owner::User), Some(w3));
    assert_eq!(tree.get(ws).floating_nodes, vec![fc1, fc3]);
}

#[test]
fn mode_event_preserves_command_order() {
    let cfg = ri3_config::Config::from_str("mode \"resize\" {\n    bindsym Escape mode default\n}\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.take_events();

    tree.run_command_str("workspace 10; mode default", &Owner::User);
    let types: Vec<_> = tree.take_events().into_iter().map(|e| e.event_type).collect();
    assert_eq!(types.last(), Some(&ri3_ipc::EventType::Mode));
    assert_eq!(types.first(), Some(&ri3_ipc::EventType::Workspace));

    tree.run_command_str("mode resize; workspace 11", &Owner::User);
    let types: Vec<_> = tree.take_events().into_iter().map(|e| e.event_type).collect();
    assert_eq!(types.first(), Some(&ri3_ipc::EventType::Mode));
    assert_eq!(types.last(), Some(&ri3_ipc::EventType::Workspace));
}

#[test]
fn float_automatically_respects_user_off() {
    let cfg = ri3_config::Config::from_str("for_window [all] floating disable\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let w = tree.manage(WindowInfo {
        id: Some(WindowId(1)),
        min_size: Some((200, 100)),
        max_size: Some((200, 100)),
        ..Default::default()
    });
    assert!(!tree.is_floating(w));
    assert_eq!(tree.get(w).floating, FloatingState::UserOff);
    // Late Wayland fixed-size commit must not override `for_window [all] floating disable`.
    assert!(!tree.float_automatically(w, &Owner::User));
    assert!(!tree.is_floating(w));
}

#[test]
fn move_workspace_to_output_clears_visibility_before_reattach() {
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(1280, 0, 1080, 1920), Owner::User);
    // ws1 (on OUT-1) sorts before ws2 (on OUT-2). Moving empty ws1 to OUT-2 must recognize ws2 as `old`
    // and close empty ws2, leaving ws1 as the sole visible workspace on OUT-2.
    tree.run_command_str("move workspace to output right", &Owner::User);
    assert!(tree.workspace_named(&Owner::User, "2").is_none());
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    let out2 = tree.output_named("OUT-2", &Owner::User).unwrap();
    assert_eq!(tree.visible_workspace(out2), Some(ws1));
}

#[test]
fn remanage_window_runs_new_for_window_rules_after_reload() {
    let (mut tree, _) = tree_with_output();
    let w = tree.manage(window(1));
    assert!(!tree.is_floating(w));

    let cfg = ri3_config::Config::from_str("for_window [all] floating enable\n", "<test>").config;
    tree.apply_settings(Settings::from_config(&cfg, 18));
    // Re-setting WM_HINTS with unchanged urgent=false must still run newly loaded `for_window` rules.
    tree.update_window(w, |info| info.urgent = false);
    tree.remanage_window(w);
    assert!(tree.is_floating(w));
}

#[test]
fn move_position_pointer_clamps_oversized_floating_window() {
    let (mut tree, out) = tree_with_output();
    let o = tree.get(out).rect;
    let w = tree.manage(WindowInfo {
        id: Some(WindowId(1)),
        window_type: Some("dialog".into()),
        requested_size: Some((1500, 900)),
        ..Default::default()
    });
    tree.set_pointer_position(&Owner::User, 0, 0);
    tree.run_command_str("move position pointer", &Owner::User);
    let fc = tree.floating_con_of(w).unwrap();
    let r = tree.get(fc).rect;
    assert_eq!(r.x, o.x + o.width - r.width);
    assert_eq!(r.y, o.y + o.height - r.height);
}

#[test]
fn assign_output_after_open_does_not_steal_focus_to_other_output() {
    let cfg = ri3_config::Config::from_str("assign [all] output OUT-2\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(0, 720, 1280, 600), Owner::User);
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    let ws2 = tree.workspace_named(&Owner::User, "2").unwrap();

    tree.run_command_str("open", &Owner::User);
    let w = tree.manage(window(1));
    assert_eq!(tree.workspace_of(w), Some(ws2));
    // Focus must remain on OUT-1 (ws1), not jump to OUT-2 with the assigned window.
    assert_eq!(tree.focused(&Owner::User), Some(ws1));
}

#[test]
fn for_window_move_into_fullscreen_workspace_does_not_steal_focus() {
    let cfg = ri3_config::Config::from_str(
        "workspace_auto_back_and_forth yes\nfor_window [tiling] move container to workspace mail; workspace mail\n",
        "<test>",
    )
    .config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let w1 = tree.manage(window(1));
    let _w2 = tree.manage(window(2));
    tree.enable_fullscreen(w1, FullscreenMode::Output, &Owner::User);

    // w3 opens on ws 1, `for_window` moves it to `mail` and switches to `mail` where w1 is fullscreen.
    // w3 must not steal focus from fullscreen w1.
    let w3 = tree.manage(window(3));
    let mail = tree.workspace_named(&Owner::User, "mail").unwrap();
    assert_eq!(tree.workspace_of(w3), Some(mail));
    assert_eq!(tree.focused(&Owner::User), Some(w1));
}

#[test]
fn move_workspace_with_sticky_floating_window_moves_all_floating_windows() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(window(1));
    tree.run_command_str("floating enable", &Owner::User);
    let w2 = tree.manage(window(2));
    tree.run_command_str("floating enable, sticky enable", &Owner::User);
    tree.run_command_str("focus parent", &Owner::User);
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    assert_eq!(tree.focused(&Owner::User), Some(ws1));

    tree.run_command_str("move container to workspace 2", &Owner::User);
    let ws2 = tree.workspace_named(&Owner::User, "2").unwrap();
    assert!(tree.get(ws1).floating_nodes.is_empty());
    assert_eq!(tree.workspace_of(w1), Some(ws2));
    assert_eq!(tree.workspace_of(w2), Some(ws2));
    assert_eq!(tree.focused(&Owner::User), Some(ws1));
}

#[test]
fn move_urgent_tiling_window_to_adjacent_output_updates_workspace_urgency() {
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(1280, 0, 1920, 1080), Owner::User);
    tree.run_command_str("move workspace to output OUT-2", &Owner::User);
    let ws1 = tree.workspace_named(&Owner::User, "1").unwrap();
    let ws3 = tree.workspace_named(&Owner::User, "3").unwrap();
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    tree.focus(w1, &Owner::User);
    tree.set_urgent(w2, true);
    assert!(tree.get(ws1).urgent);
    assert!(!tree.get(ws3).urgent);

    tree.run_command_str("floating enable", &Owner::User);
    tree.run_command_str(&format!("[con_id={}] move left", w2.0), &Owner::User);
    assert_eq!(tree.workspace_of(w2), Some(ws3));
    assert!(!tree.get(ws1).urgent);
    assert!(tree.get(ws3).urgent);
}

#[test]
fn smart_borders_counts_visible_children_inside_stacked_split() {
    let cfg = ri3_config::Config::from_str("smart_borders on\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let w1 = tree.manage(window(1));
    tree.run_command_str("layout stacking, split h", &Owner::User);
    let w2 = tree.manage(window(2));
    let ws1 = tree.workspace_of(w1).unwrap();
    assert_eq!(tree.num_visible_children(ws1), 2);
    tree.render(&[]);
    // With two visible windows side by side inside the stacked container, borders are NOT hidden.
    assert_eq!(tree.get(w1).window_rect.x, 2);
    assert_eq!(tree.get(w2).window_rect.x, 2);
}

#[test]
fn window_drew_centers_floating_window_on_moved_fullscreen_workspace_output() {
    let cfg = ri3_config::Config::from_str("popup_during_fullscreen all\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(0, 720, 1280, 600), Owner::User);
    tree.render(&[]);

    // Fullscreen w1 on ws 1, then move ws 1 to OUT-2 (so ws 1 keeps its pre-move rect from OUT-1).
    let _w1 = tree.manage(WindowInfo { id: Some(WindowId(1)), fullscreen: true, ..Default::default() });
    tree.render(&[]);
    tree.run_command_str("move workspace to output OUT-2", &Owner::User);
    tree.render(&[]);

    // Open a Wayland fixed-size floating window (no requested_size) on ws 1 and commit its first buffer.
    let w2 = tree.manage(WindowInfo {
        id: Some(WindowId(2)),
        min_size: Some((640, 480)),
        max_size: Some((640, 480)),
        ..Default::default()
    });
    tree.window_drew(w2, 640, 480);
    let fc = tree.floating_con_of(w2).unwrap();
    let r = tree.get(fc).rect;
    // Must be centered on OUT-2 (y >= 720), not teleported back to OUT-1 (y < 720).
    assert!(r.y >= 720, "floating window should stay on OUT-2, got rect {r:?}");
}


#[test]
fn dialog_of_a_scratchpad_window_opens_where_the_user_is() {
    // i3 opens every window where the user is (no assignment); ri3 opens a dialog on its window's workspace, but not in
    // the scratchpad, where nobody would see it.
    let (mut tree, out) = tree_with_output();
    tree.manage(window(1));
    tree.run_command_str("move scratchpad", &Owner::User);
    let mut info = window(2);
    info.transient_for = Some(WindowId(1));
    let d = tree.manage(info);
    let ws = tree.visible_workspace(out).unwrap();
    assert_eq!(tree.workspace_of(d), Some(ws));
    assert!(tree.is_floating(d));
    assert_eq!(tree.focused(&Owner::User), Some(d));
}

#[test]
fn only_an_automatic_orientation_gives_a_new_workspace_a_rect() {
    // i3's `_workspace_apply_default_orientation` (i3/src/workspace.c:59-70) sets the rectangle to the output's only
    // when it looks at the output for the orientation. It shows while a fullscreen window keeps the workspace from
    // being laid out (render.c:347-353), which leaves it as it is.
    for (config, expected) in [("", Rect::new(0, 0, 1000, 600)), ("default_orientation vertical\n", Rect::default())] {
        let cfg = ri3_config::Config::from_str(config, "<test>").config;
        let mut tree = Tree::new(Settings::from_config(&cfg, 18));
        let out = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
        tree.manage(window(2)); // Workspace 1 stays: closing it would lay out the tree (i3/src/workspace.c:535).
        let ws = tree.create_workspace("5", out);
        assert_eq!(tree.get(ws).rect, expected, "{config:?}");
        tree.run_command_str("workspace 5", &Owner::User);
        tree.manage(WindowInfo { fullscreen: true, ..window(1) });
        tree.render(&[]);
        assert_eq!(tree.get(ws).rect, expected, "{config:?}");
    }
}

#[test]
fn closing_a_window_lays_out_the_tree_at_once() {
    // i3's tree_close_internal renders before it goes on (i3/src/tree.c:286-296): what a later command of the same
    // line computes from rectangles starts from the new layout.
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    tree.render(&[]);
    assert_eq!(tree.get(a).rect.width, 500);
    tree.close(b);
    assert_eq!(tree.get(a).rect, Rect::new(0, 0, 1000, 600));
}

#[test]
fn resize_set_after_a_floating_move_in_the_same_command_uses_the_new_layout() {
    // Fuzzing seed 807: `move up` moves the tiling w2 above w5 and the floating w4 by 10 px; i3 lays out the tree when
    // a floating window moves (floating_reposition, i3/src/floating.c:771), so `resize set` starts from w2's new
    // height, not from the one before the move.
    let (mut tree, _) = tree_with_output();
    let w2 = tree.manage(window(2));
    let mut dialog = window(4);
    dialog.window_type = Some("dialog".into());
    dialog.requested_size = Some((300, 200));
    tree.manage(dialog);
    tree.manage(window(5));
    tree.render(&[]);
    let outcome = tree.run_command_str(r#"[title="[0-4]$"] move up, resize set 300 200"#, &Owner::User);
    tree.render(&[]);
    assert_eq!(tree.get(w2).rect.height, 200, "{outcome:?}");
    assert!((tree.get(w2).percent - 200.0 / 600.0).abs() < 1e-6);
}

#[test]
fn floating_window_on_a_workspace_moved_under_fullscreen_is_centered_like_i3() {
    // Fuzzing seed 184: a workspace that moved to another output while a fullscreen window kept it from being laid out
    // still has its old output's rectangle. i3 centers a new floating window there and then moves it to the right
    // output at the same relative place (floating_enable, i3/src/floating.c:372-402).
    let cfg = ri3_config::Config::from_str("gaps top 5\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let o2 = tree.add_output("OUT-2", Rect::new(1280, 0, 1920, 1080), Owner::User);
    tree.render(&[]);
    tree.manage(window(1));
    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.run_command_str("move workspace to output OUT-2", &Owner::User);
    tree.render(&[]);
    let ws = tree.visible_workspace(o2).unwrap();
    assert_eq!(tree.get(ws).rect, Rect::new(0, 5, 1280, 715));
    let mut dialog = window(2);
    dialog.window_type = Some("dialog".into());
    dialog.requested_size = Some((90, 60));
    let d = tree.manage(dialog);
    let fc = tree.floating_con_of(d).unwrap();
    let r = tree.get(fc).rect;
    // Centered over the old rectangle, then from OUT-1 to OUT-2 like i3's floating_fix_coordinates.
    let (x, y) = (640 - r.width / 2, 5 + 715 / 2 - r.height / 2);
    let fixed_x = 1280 + (x + r.width / 2) * 1920 / 1280 - r.width / 2;
    let fixed_y = (((y + r.height / 2) * 1080) as f64 / 720.0 - (r.height / 2) as f64) as i32;
    assert_eq!((r.x, r.y), (fixed_x, fixed_y));
}

#[test]
fn a_container_that_was_never_laid_out_is_not_resized() {
    // Fuzzing seed 1506: the split container `layout toggle` makes around a fullscreen window was never laid out, so
    // its size is 0; i3's percent_for_1px divides by it (i3/src/resize.c:131-136) and refuses to resize.
    let (mut tree, _) = tree_with_output();
    let a = tree.manage(window(1));
    let b = tree.manage(window(2));
    tree.run_command_str("focus left", &Owner::User);
    tree.render(&[]);
    tree.run_command_str("fullscreen enable", &Owner::User);
    tree.render(&[]);
    tree.run_command_str("layout toggle tabbed splith splitv", &Owner::User);
    tree.render(&[]);
    let outcome = tree.run_command_str("resize grow down 5 px or 5 ppt", &Owner::User);
    assert!(!outcome.results.iter().all(|r| r.success), "{outcome:?}");
    assert_eq!((tree.get(a).percent, tree.get(b).percent), (0.5, 0.5));
}

fn focus_events(tree: &mut Tree) -> Vec<String> {
    tree.take_events()
        .into_iter()
        .filter(|e| e.event_type == ri3_ipc::EventType::Window && e.change == "focus")
        .map(|e| String::from_utf8_lossy(&e.payload).split("\"name\":\"").nth(1).unwrap_or("").split('"').next().unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_window_that_gets_the_focus_back_is_announced_again() {
    // Fuzzing seed 1131: the focus goes to the empty workspace 1 when the stacked container w2 was in closes, which i3
    // lays out (tree_close_internal, i3/src/tree.c:294) and pushes to X11 without a window to announce; back on w2 at
    // the end, i3 announces it again (x_push_changes, i3/src/x.c:1440).
    let cfg = ri3_config::Config::from_str("workspace_layout stacking\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    tree.render(&[]);
    tree.manage(window(2));
    tree.take_events();
    tree.run_command_str("move container to workspace Web, workspace Web", &Owner::User);
    assert_eq!(focus_events(&mut tree), ["w2"]);
}

#[test]
fn a_window_floating_enable_moves_is_not_announced() {
    // Fuzzing seed 1432: floating_enable detaches w8 and closes its old parent, which lays out the tree; i3 gives w8
    // the X11 focus then but sends no event, as it is not attached (i3/src/x.c:1440), and none later either.
    let (mut tree, _) = tree_with_output();
    tree.render(&[]);
    tree.manage(window(7));
    tree.manage(window(8));
    tree.run_command_str("split v", &Owner::User);
    tree.manage(window(9));
    tree.render(&[]);
    tree.take_events();
    // H[w7 V[w8 w9]]: w9 goes, the focus to w8, which leaves V empty when it floats.
    tree.run_command_str("move scratchpad; floating enable", &Owner::User);
    assert_eq!(focus_events(&mut tree), Vec::<String>::new());
}

#[test]
fn a_window_asking_for_fullscreen_in_a_fullscreen_container_keeps_its_mode() {
    // Fuzzing seed 2231: an empty container made fullscreen globally takes the new window, which asks for fullscreen
    // too; i3 leaves the container as it is (`if (fs != nc)`, i3/src/manage.c:409).
    let (mut tree, _) = tree_with_output();
    tree.run_command_str("open", &Owner::User);
    tree.run_command_str("fullscreen toggle global", &Owner::User);
    let w = tree.manage(WindowInfo { fullscreen: true, ..window(3) });
    assert_eq!(tree.get(w).fullscreen, FullscreenMode::Global);
}

#[test]
fn a_window_transient_for_an_unknown_one_floats() {
    // Fuzzing seed 2469: its WM_TRANSIENT_FOR names a window that was withdrawn; i3 floats it all the same
    // (i3/src/manage.c:492).
    let (mut tree, _) = tree_with_output();
    let w = tree.manage(WindowInfo { transient: true, requested_size: Some((300, 200)), ..window(4) });
    assert!(tree.is_floating(w));
}

#[test]
fn a_dialog_of_a_window_on_no_output_is_centered_on_its_workspace() {
    // Fuzzing seed 2405: `move absolute position center` put w2 where no output is (between a wide and a tall one);
    // its dialog goes in the middle of the workspace, as in i3, not after it.
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.add_output("OUT-2", Rect::new(1280, 0, 1080, 1920), Owner::User);
    tree.render(&[]);
    let w2 = tree.manage(WindowInfo { min_size: Some((90, 60)), max_size: Some((90, 60)), requested_size: Some((90, 60)), ..window(2) });
    tree.run_command_str("move absolute position center", &Owner::User);
    tree.render(&[]);
    assert!(tree.is_window_visible(w2));
    let fc = tree.floating_con_of(w2).unwrap();
    let (x, y) = tree.get(fc).rect.center();
    assert!(tree.output_containing(x, y, &Owner::User).is_none());
    let d = tree.manage(WindowInfo { transient_for: Some(WindowId(2)), requested_size: Some((300, 200)), ..window(9) });
    let ws = tree.workspace_of(d).unwrap();
    let r = tree.get(tree.floating_con_of(d).unwrap()).rect;
    assert_eq!(r.center(), tree.workspace_area(ws).center());
}

#[test]
fn a_window_that_takes_an_empty_container_and_floats_is_announced() {
    // Fuzzing seed 745: w3 takes the empty container `open` left in V[] and floats, which closes V in the middle of
    // manage; i3 had that container unmapped, as it had no window (x_push_node, i3/src/x.c:965-970), so it gives no
    // focus then (x.c:1405-1408) and announces w3 with the next layout.
    let mut tree = Tree::new(Settings::default());
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.manage(window(2));
    tree.run_command_str("open", &Owner::User);
    tree.run_command_str(r#"[workspace="__focused__"] move up 40 px"#, &Owner::User);
    tree.render(&[]);
    tree.take_events();
    tree.manage(WindowInfo { window_type: Some("toolbar".into()), requested_size: Some((640, 480)), ..window(3) });
    assert_eq!(focus_events(&mut tree), ["w3"]);
}

#[test]
fn a_fullscreen_split_container_made_floating_gets_no_border_in_its_size() {
    // Fuzzing seed 3420: con_descend_focused stops at the focused container (i3/src/con.c), here the fullscreen stack
    // itself, whose border style is none: floating_check_size adds no border to floating_minimum_size.
    let cfg = ri3_config::Config::from_str("workspace_layout stacking\nfloating_minimum_size 200 x 150\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    tree.manage(WindowInfo { requested_size: Some((90, 60)), ..window(1) });
    tree.render(&[]);
    tree.run_command_str("focus parent; fullscreen", &Owner::User);
    tree.run_command_str("floating enable", &Owner::User);
    let fc = tree.get(tree.focused(&Owner::User).unwrap()).parent.unwrap();
    assert_eq!(tree.get(fc).kind, ConKind::FloatingCon);
    assert_eq!(tree.get(fc).rect, Rect::new(540, 285, 200, 150));
}

#[test]
fn a_window_assigned_to_the_workspace_opens_next_to_its_focused_parent() {
    // Fuzzing seed 2722: con_descend_tiling_focused stops at the focused container (i3/src/con.c:1709-1728), here the
    // split container `focus parent` chose, so the assigned window opens next to it (i3/src/manage.c:305-310), as an
    // unassigned one does; not inside it.
    let cfg = ri3_config::Config::from_str("assign [class=\"app4\"] 1\nassign [class=\"app5\"] 1\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    let out = tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let w1 = tree.manage(window(1));
    tree.manage(window(2));
    tree.run_command_str("split v", &Owner::User);
    tree.manage(window(3));
    tree.run_command_str("focus parent", &Owner::User);
    let ws = tree.visible_workspace(out).unwrap();
    let split = tree.get(ws).nodes[1];
    assert_eq!(tree.focused(&Owner::User), Some(split));
    let w4 = tree.manage(window(4));
    assert_eq!(tree.get(ws).nodes, vec![w1, split, w4]);

    // The same with the workspace itself focused (the seed), the split container first in its focus stack.
    tree.run_command_str("focus left; focus parent; focus parent", &Owner::User);
    assert_eq!(tree.focused(&Owner::User), Some(ws));
    let w5 = tree.manage(window(5));
    assert_eq!(tree.get(ws).nodes, vec![w1, split, w5, w4]);
}

#[test]
fn a_monitor_turned_to_portrait_splits_its_workspaces_with_one_child_vertically() {
    // Found by tests/fuzz/outputs.py: i3's output_change_mode gives a workspace with at most one tiling child the
    // orientation of the output's new shape, and its child too if that is a split container (i3/src/randr.c:562-579).
    let mut tree = Tree::new(Settings::default());
    let out = tree.add_output("OUT-1", Rect::new(0, 0, 1920, 1080), Owner::User);
    let one = tree.visible_workspace(out).unwrap();
    let w1 = tree.manage(window(1));
    tree.manage(window(5));
    // The workspace's children go into one split container (workspace_encapsulate), its only child.
    tree.run_command_str("focus parent; split v", &Owner::User);
    let split = tree.get(w1).parent.unwrap();
    assert_eq!(tree.get(one).nodes, vec![split]);
    assert_eq!((tree.get(one).layout, tree.get(split).layout), (Layout::SplitV, Layout::SplitH));
    tree.run_command_str("workspace 2", &Owner::User);
    let two = tree.visible_workspace(out).unwrap();
    tree.manage(window(2));
    tree.manage(window(3));

    tree.add_output("OUT-1", Rect::new(0, 0, 1080, 1920), Owner::User);
    assert_eq!((tree.get(one).layout, tree.get(split).layout), (Layout::SplitV, Layout::SplitV));
    // Two children: the layout the user has stays.
    assert_eq!(tree.get(two).layout, Layout::SplitH);

    tree.add_output("OUT-1", Rect::new(0, 0, 800, 600), Owner::User);
    assert_eq!((tree.get(one).layout, tree.get(split).layout), (Layout::SplitH, Layout::SplitH));
}

#[test]
fn monitors_that_come_together_are_all_there_before_their_workspaces_are_made() {
    // Found by tests/fuzz/outputs.py: i3 makes a con for every output before any gets a workspace (randr_query_outputs,
    // i3/src/randr.c:1004-1061), so a workspace assigned to the second one is made there, portrait, and the first one
    // takes the next free number; not made on the first, landscape, and moved.
    let cfg = ri3_config::Config::from_str("workspace 1 output OUT-2 OUT-1\nworkspace 3 output OUT-3\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    let outputs = [("OUT-1", Rect::new(0, 0, 1024, 768)), ("OUT-2", Rect::new(1024, 0, 1080, 1920))];
    tree.set_outputs(&outputs.map(|(n, r)| (n.to_string(), r)), &Owner::User);
    let shown = |tree: &Tree, name: &str| {
        let ws = tree.visible_workspace(tree.output_by_name(name).unwrap()).unwrap();
        (tree.get(ws).name().to_string(), tree.get(ws).layout)
    };
    assert_eq!(shown(&tree, "OUT-1"), ("2".to_string(), Layout::SplitH));
    assert_eq!(shown(&tree, "OUT-2"), ("1".to_string(), Layout::SplitV));
    assert_eq!(tree.workspaces().len(), 2);

    // A dock with two more: OUT-1 goes, OUT-3 comes with the workspace assigned to it.
    let outputs = [("OUT-2", Rect::new(1024, 0, 1080, 1920)), ("OUT-3", Rect::new(2104, 0, 800, 600))];
    tree.set_outputs(&outputs.map(|(n, r)| (n.to_string(), r)), &Owner::User);
    assert_eq!(shown(&tree, "OUT-3"), ("3".to_string(), Layout::SplitH));
    assert!(tree.output_by_name("OUT-1").is_none());
}

#[test]
fn the_output_that_gets_the_focused_workspace_is_first_in_the_roots_focus() {
    // Found by tests/fuzz/outputs.py: a monitor that comes takes the focused workspace assigned to it; i3 shows it there
    // (init_ws_for_output, i3/src/randr.c:533-535), so that output is the focused one in the root's focus stack too.
    let cfg = ri3_config::Config::from_str("workspace 1 output OUT-3 OUT-2\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    let outputs = [("OUT-1", Rect::new(0, 0, 1280, 720)), ("OUT-2", Rect::new(1280, 0, 1024, 768))];
    tree.set_outputs(&outputs.map(|(n, r)| (n.to_string(), r)), &Owner::User);
    tree.run_command_str("focus output OUT-2", &Owner::User);
    let one = tree.workspace_named(&Owner::User, "1").unwrap();
    assert_eq!(tree.focused(&Owner::User), Some(one));
    let three = tree.add_output("OUT-3", Rect::new(2304, 0, 800, 600), Owner::User);
    assert_eq!(tree.output_of(one), Some(three));
    assert_eq!(tree.get(tree.root).focus.first(), Some(&three));

    // And the one that takes it from a monitor that goes.
    tree.run_command_str("focus output OUT-2; focus output OUT-3", &Owner::User);
    let first = tree.output_by_name("OUT-1").unwrap();
    tree.remove_output(three);
    assert_eq!(tree.output_of(one), Some(first));
    assert_eq!(tree.get(tree.root).focus.first(), Some(&first));
}

#[test]
fn a_monitor_that_takes_two_shown_workspaces_keeps_no_empty_one_hidden() {
    // Found by tests/fuzz/outputs.py: i3 shows each shown workspace that moves to a new output in turn and closes the one
    // shown before if it is empty (workspace_move_to_output, i3/src/workspace.c:1133-1159); ri3 kept workspace 1 hidden
    // and empty. The workspace the old output gets instead comes before the move, as in i3 (workspace.c:1083-1112).
    let cfg = ri3_config::Config::from_str(
        "workspace mail output OUT-1\nworkspace 2 output OUT-3\nworkspace 1 output OUT-3 OUT-2\n",
        "<test>",
    )
    .config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    let outputs = [("OUT-1", Rect::new(0, 0, 800, 600)), ("OUT-2", Rect::new(800, 0, 800, 600))];
    tree.set_outputs(&outputs.map(|(n, r)| (n.to_string(), r)), &Owner::User);
    tree.add_output("OUT-4", Rect::new(1600, 0, 800, 600), Owner::User);
    let names = |tree: &Tree, output: &str| -> Vec<String> {
        let content = tree.output_content(tree.output_by_name(output).unwrap());
        tree.get(content).nodes.iter().map(|&w| tree.get(w).name().to_string()).collect()
    };
    assert_eq!(names(&tree, "OUT-2"), ["1"]);
    assert_eq!(names(&tree, "OUT-4"), ["2"]);
    tree.take_events();
    let three = tree.add_output("OUT-3", Rect::new(0, 600, 800, 600), Owner::User);
    assert_eq!(names(&tree, "OUT-3"), ["2"]);
    assert_eq!(tree.get(tree.visible_workspace(three).unwrap()).name(), "2");
    let changes: Vec<&str> = tree.take_events().iter().filter(|e| e.change != "focus").map(|e| e.change).collect();
    assert_eq!(changes, ["init", "move", "init", "move", "empty", "unspecified"]);
}

#[test]
fn the_workspace_an_output_gets_for_its_last_one_has_a_number_of_its_own() {
    // Found by tests/fuzz/outputs.py: `4: mail` goes to a monitor that comes; the old output gets a workspace in its
    // place, and i3 skips the one assigned to it whose number is taken already (workspace_move_to_output,
    // i3/src/workspace.c:1083-1107); ri3 made a second workspace 4.
    let cfg = ri3_config::Config::from_str("workspace \"4: mail\" output OUT-2 OUT-1\nworkspace 4 output OUT-1\n", "<test>").config;
    let mut tree = Tree::new(Settings::from_config(&cfg, 18));
    let one = tree.add_output("OUT-1", Rect::new(0, 0, 800, 600), Owner::User);
    assert_eq!(tree.get(tree.visible_workspace(one).unwrap()).name(), "4: mail");
    tree.add_output("OUT-2", Rect::new(800, 0, 1080, 1920), Owner::User);
    assert_eq!(tree.get(tree.visible_workspace(one).unwrap()).name(), "1");
}

#[test]
fn a_floating_window_in_a_stacked_container_keeps_its_size_when_it_draws_it() {
    // Found by tests/fuzz/outputs.py: the floating container followed what the window drew plus its border, without the
    // stack's header above it, so each answer to a size made it one header smaller (40 configures within a step).
    let (mut tree, _) = tree_with_output();
    let w = tree.manage(window(1));
    tree.manage(window(2));
    tree.run_command_str("[title=\"^w1$\"] focus", &Owner::User);
    // It has drawn already, so it keeps the size it had (not one it chooses).
    tree.window_drew(w, 500, 600);
    tree.run_command_str("floating toggle", &Owner::User);
    tree.render(&[]);
    tree.run_command_str("layout toggle", &Owner::User);
    tree.render(&[]);
    let fc = tree.get(w).parent.unwrap();
    assert_eq!(tree.get(fc).layout, Layout::Stacked);
    let before = tree.get(fc).rect;
    for _ in 0..3 {
        let drawn = tree.get(w).window_rect;
        tree.window_drew(w, drawn.width, drawn.height);
        tree.render(&[]);
        assert_eq!(tree.get(fc).rect, before);
    }
}

#[test]
fn a_window_in_the_scratchpad_that_rounds_its_size_keeps_it_when_it_draws_it_again() {
    // A terminal (whole characters) lost a few pixels at every restart, when each window draws once more.
    let (mut tree, _) = tree_with_output();
    let w = tree.manage(window(1));
    tree.window_drew(w, 500, 600);
    tree.run_command_str("floating enable, resize set 500 600", &Owner::User);
    tree.render(&[]);
    tree.run_command_str("move scratchpad", &Owner::User);
    tree.render(&[]);
    let laid_out = tree.get(w).window_rect;
    let drawn = (laid_out.width - 4, laid_out.height - 7);
    let fc = tree.floating_con_of(w).unwrap();
    assert!(tree.window_drew(w, drawn.0, drawn.1));
    let after = tree.get(fc).rect;
    for _ in 0..3 {
        tree.render(&[]);
        assert!(!tree.window_drew(w, drawn.0, drawn.1));
        assert_eq!(tree.get(fc).rect, after);
        assert_eq!((tree.get(w).window_rect.width, tree.get(w).window_rect.height), drawn);
    }
}

#[test]
fn a_command_that_sizes_and_places_a_window_that_has_not_drawn_yet_is_not_undone_by_its_first_picture() {
    // A Wayland window made floating before it drew anything chooses its size with its first picture, and is centered
    // then. A size and a place a command gave it meanwhile stay: e2e session-management (once in 13 full runs: a window
    // shown again got `floating enable, resize set, move position` before its next picture) and
    // `for_window [...] floating enable, resize set 500 350, move position 200 120`.
    let (mut tree, _) = tree_with_output();
    // What a Wayland window draws next: the size the layout asks for, or 300x200 where it leaves the choice to it.
    let draws = |tree: &mut Tree, con: ConId| {
        tree.render(&[]);
        let id = tree.get(con).window.as_ref().and_then(|w| w.id).unwrap();
        let p = tree.snapshot(&[]).placement(id).unwrap().clone();
        let (width, height) = if p.natural_size { (300, 200) } else { (p.rect.width, p.rect.height) };
        tree.window_drew(con, width, height);
        tree.render(&[]);
    };
    let rect = |tree: &Tree, con: ConId| {
        let r = tree.get(tree.floating_con_of(con).unwrap()).rect;
        (r.x, r.y, r.width, r.height)
    };

    let w = tree.manage(window(1));
    tree.render(&[]);
    tree.run_command_str("floating enable, resize set 500 350, move position 200 120", &Owner::User);
    draws(&mut tree, w);
    assert_eq!(rect(&tree, w), (200, 120, 500, 350));

    // Given only a place, it chooses its size, and stays where it was put.
    let w = tree.manage(window(2));
    tree.render(&[]);
    tree.run_command_str("floating enable, move position 100 50", &Owner::User);
    draws(&mut tree, w);
    let border = tree.border_rect(w);
    assert_eq!(rect(&tree, w), (100, 50, 300 - border.width, 200 - border.height));

    // Given only a size, it keeps it, and is centered with it.
    let w = tree.manage(window(3));
    tree.render(&[]);
    tree.run_command_str("floating enable, resize set 400 300", &Owner::User);
    draws(&mut tree, w);
    assert_eq!(rect(&tree, w), (300, 150, 400, 300));

    // Given neither, it chooses its size and is centered, as before.
    let w = tree.manage(window(4));
    tree.render(&[]);
    tree.run_command_str("floating enable", &Owner::User);
    draws(&mut tree, w);
    let (width, height) = (300 - border.width, 200 - border.height);
    assert_eq!(rect(&tree, w), ((1000 - width) / 2, (600 - height) / 2, width, height));
}

fn layout_state(tree: &Tree) -> Vec<(ConId, Rect, Rect, Rect, bool, bool)> {
    let mut rows: Vec<_> = tree
        .all()
        .map(|c| (c.id, c.rect, c.window_rect, c.deco_rect, c.mapped, c.shown_with_window))
        .collect();
    rows.sort_by_key(|r| r.0);
    rows
}

fn assert_render_matches_full(tree: &mut Tree, usable: &[(ConId, Rect)]) {
    tree.render(usable);
    let cached_state = layout_state(tree);
    let cached_snap = tree.snapshot(&[]);
    tree.layout_dirty = true;
    tree.mapped_dirty = true;
    tree.render(usable);
    let full_state = layout_state(tree);
    let full_snap = tree.snapshot(&[]);
    assert_eq!(cached_state, full_state, "cached render diverged from full render");
    assert_eq!(cached_snap, full_snap, "cached snapshot diverged from full snapshot");
}

#[test]
fn incremental_render_matches_full_on_focus_and_workspace_switches() {
    let mut tree = Tree::new(Settings::default());
    let o1 = tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
    let o2 = tree.add_output("OUT-2", Rect::new(1000, 0, 800, 600), Owner::User);
    let usable = [(o1, Rect::new(0, 0, 1000, 576)), (o2, Rect::new(1000, 0, 800, 576))];

    // Populate ws 1 with splits + tabbed + stacked + floating.
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    tree.run_command_str("split v", &Owner::User);
    let w3 = tree.manage(window(3));
    tree.run_command_str("layout tabbed", &Owner::User);
    let w4 = tree.manage(window(4));
    let mut f_info = window(5);
    f_info.window_type = Some("dialog".into());
    f_info.requested_size = Some((250, 180));
    let wf = tree.manage(f_info);
    assert!(tree.is_floating(wf));

    // Populate ws 3 on OUT-1 with stacked windows (OUT-2 automatically got ws 2).
    tree.run_command_str("workspace 3", &Owner::User);
    let w6 = tree.manage(window(6));
    tree.run_command_str("layout stacking", &Owner::User);
    let w7 = tree.manage(window(7));
    let w8 = tree.manage(window(8));

    // Populate ws 2 on OUT-2.
    tree.run_command_str("focus output OUT-2", &Owner::User);
    let w9 = tree.manage(window(9));
    let w10 = tree.manage(window(10));
    tree.render(&usable);
    assert!(!tree.layout_dirty && !tree.mapped_dirty);

    // Focus switches match a full render; those within splits lay nothing out.
    for cmd in [
        "focus left",
        "focus right",
        "focus output OUT-1",
        "focus down",
        "focus up",
        "focus down",
        "focus output OUT-2",
        "focus left",
    ] {
        tree.run_command_str(cmd, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }
    tree.run_command_str("focus output OUT-2", &Owner::User);
    tree.render(&usable);
    tree.focus(w9, &Owner::User);
    tree.render(&usable);
    tree.focus(w10, &Owner::User);
    assert!(!tree.layout_dirty, "a focus change within a split laid the tree out");
    assert_render_matches_full(&mut tree, &usable);

    // Pure workspace switches between populated workspaces on OUT-1 must take the mapped-only fast path.
    for cmd in ["workspace 1", "workspace 3", "workspace 1", "workspace 3", "workspace 2", "workspace 1"] {
        tree.run_command_str(cmd, &Owner::User);
        assert!(!tree.layout_dirty, "command `{cmd}` unexpectedly dirtied layout");
        assert_render_matches_full(&mut tree, &usable);
    }

    // Floating focus toggle raises the floating container (conservative dirty) and matches full render.
    tree.run_command_str("workspace 1", &Owner::User);
    for cmd in ["focus mode_toggle", "focus mode_toggle"] {
        tree.run_command_str(cmd, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }

    // Direct Tree::focus across windows in tabbed/stacked/floating containers.
    tree.run_command_str("workspace 1", &Owner::User);
    for target in [w1, w2, w3, w4, wf, w1, w9, w10] {
        tree.focus(target, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }

    // Sticky floating window moves across workspaces on the same output and must dirty layout.
    tree.focus(wf, &Owner::User);
    tree.run_command_str("sticky enable", &Owner::User);
    assert!(tree.get(wf).sticky);
    tree.render(&usable);
    tree.run_command_str("workspace 3", &Owner::User);
    assert!(tree.layout_dirty, "sticky window transfer must invalidate layout");
    assert_eq!(tree.workspace_of(wf), tree.workspace_named(&Owner::User, "3"));
    assert_render_matches_full(&mut tree, &usable);

    // Keep unused locals live for clarity.
    let _ = (w6, w7, w8);
}

#[test]
fn layout_cache_invalidates_on_every_layout_affecting_change() {
    let (mut tree, o1) = tree_with_output();
    let usable = [(o1, Rect::new(0, 0, 1000, 576))];
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    let mut f_info = window(3);
    f_info.window_type = Some("dialog".into());
    f_info.requested_size = Some((300, 200));
    let wf = tree.manage(f_info);
    tree.render(&usable);

    // 1. Client-driven window size / hints / title changes.
    tree.window_drew(wf, 360, 240);
    assert_render_matches_full(&mut tree, &usable);

    tree.update_window(wf, |w| {
        w.title = Some("longer title".into());
        w.min_size = Some((420, 260));
        w.max_size = Some((500, 350));
    });
    assert_render_matches_full(&mut tree, &usable);

    let fc = tree.floating_con_of(wf).unwrap();
    tree.floating_check_size(fc);
    assert_render_matches_full(&mut tree, &usable);

    tree.floating_resize_window(wf, 460, 300);
    assert_render_matches_full(&mut tree, &usable);

    // 2. Titlebar height & border changes (both via commands, apply_settings, and direct settings edits).
    tree.settings.deco_height = 28;
    assert_render_matches_full(&mut tree, &usable);

    tree.focus(w1, &Owner::User);
    for cmd in ["border pixel 4", "border none", "border normal 3"] {
        tree.run_command_str(cmd, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }
    tree.settings.default_border_width = 5;
    assert_render_matches_full(&mut tree, &usable);
    tree.settings.hide_edge_borders = crate::settings::HideEdgeBorders::Both;
    assert_render_matches_full(&mut tree, &usable);

    // 3. Gaps (commands + direct settings edit + apply_settings).
    for cmd in ["gaps inner all set 12", "gaps outer current set 6", "gaps inner current plus 4"] {
        tree.run_command_str(cmd, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }
    tree.settings.gaps.inner = 2;
    tree.settings.smart_gaps = crate::settings::SmartGaps::On;
    assert_render_matches_full(&mut tree, &usable);
    let mut reloaded = tree.settings.clone();
    reloaded.deco_height = 20;
    tree.apply_settings(reloaded);
    assert_render_matches_full(&mut tree, &usable);

    // 4. Moves (tiling, cross-workspace, floating).
    tree.focus(w1, &Owner::User);
    for cmd in ["move right", "move container to workspace 2", "workspace 2", "workspace 1"] {
        tree.run_command_str(cmd, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
    }
    tree.focus(wf, &Owner::User);
    tree.run_command_str("move position 10 20", &Owner::User);
    assert_render_matches_full(&mut tree, &usable);

    // 5. Direct get_mut changes (as compositor / callers may do).
    tree.get_mut(w2).percent = 0.7;
    assert_render_matches_full(&mut tree, &usable);

    // 6. Fullscreen (output & global) + popup_during_fullscreen = Smart focus switch inside floating container.
    tree.focus(w2, &Owner::User);
    tree.run_command_str("fullscreen enable", &Owner::User);
    assert_render_matches_full(&mut tree, &usable);
    tree.focus(wf, &Owner::User);
    assert_render_matches_full(&mut tree, &usable);
    tree.focus(w2, &Owner::User);
    tree.run_command_str("fullscreen enable global", &Owner::User);
    assert_render_matches_full(&mut tree, &usable);
    tree.run_command_str("fullscreen disable", &Owner::User);
    assert_render_matches_full(&mut tree, &usable);

    // 7. Output changes & usable area changes.
    let o2 = tree.add_output("OUT-2", Rect::new(1000, 0, 800, 600), Owner::User);
    let usable2 = [(o1, Rect::new(0, 24, 1000, 552)), (o2, Rect::new(1000, 0, 800, 600))];
    assert_render_matches_full(&mut tree, &usable2);
    tree.add_output("OUT-1", Rect::new(0, 0, 1280, 720), Owner::User);
    let usable3 = [(o1, Rect::new(0, 24, 1280, 696)), (o2, Rect::new(1280, 0, 800, 600))];
    assert_render_matches_full(&mut tree, &usable3);
    tree.remove_output(o2);
    assert_render_matches_full(&mut tree, &[(o1, Rect::new(0, 24, 1280, 696))]);

    // 8. Save & restore after restart.
    tree.focus(w2, &Owner::User);
    tree.run_command_str("fullscreen enable", &Owner::User);
    let saved = tree.save();
    let mut restored = Tree::new(tree.settings.clone());
    restored.restore(saved).unwrap();
    assert_eq!(restored.find_window(WindowId(1)), Some(w1));
    assert_eq!(restored.find_window(WindowId(2)), Some(w2));
    assert_eq!(restored.find_window(WindowId(3)), Some(wf));
    assert_eq!(restored.fullscreen_con(restored.workspace_of(w2).unwrap(), FullscreenMode::Output), Some(w2));
    assert_render_matches_full(&mut restored, &[(o1, Rect::new(0, 24, 1280, 696))]);
}

#[test]
fn window_index_and_fullscreen_counts_stay_in_sync() {
    let (mut tree, _) = tree_with_output();
    let w1 = tree.manage(window(1));
    let w2 = tree.manage(window(2));
    assert_eq!(tree.find_window(WindowId(1)), Some(w1));
    assert_eq!(tree.find_window(WindowId(2)), Some(w2));
    assert_eq!(tree.find_window(WindowId(99)), None);

    // Output fullscreen count tracks enable, switch to global, disable, and close.
    tree.focus(w1, &Owner::User);
    let ws = tree.workspace_of(w1).unwrap();
    assert_eq!(tree.fullscreen_con(ws, FullscreenMode::Output), None);
    assert_eq!(tree.fullscreen_con(tree.root, FullscreenMode::Global), None);

    tree.run_command_str("fullscreen enable", &Owner::User);
    assert_eq!(tree.fullscreen_con(ws, FullscreenMode::Output), Some(w1));
    assert_eq!(tree.fullscreen_con(tree.root, FullscreenMode::Global), None);

    tree.run_command_str("fullscreen enable global", &Owner::User);
    assert_eq!(tree.fullscreen_con(ws, FullscreenMode::Output), None);
    assert_eq!(tree.fullscreen_con(tree.root, FullscreenMode::Global), Some(w1));

    // Closing a global-fullscreen window decrements the counter and clears window_index.
    tree.close(w1);
    assert_eq!(tree.find_window(WindowId(1)), None);
    assert_eq!(tree.fullscreen_con(tree.root, FullscreenMode::Global), None);
    assert_eq!(tree.find_window(WindowId(2)), Some(w2));
}

/// The tab in front decides how many windows a workspace shows, and so smart borders and gaps: a tab holding a split
/// with two windows has borders and gaps, one with a single window none. Bringing a tab to the front is a change of
/// focus, which lays out nothing else.
#[test]
fn switching_tabs_lays_out_smart_borders_and_gaps_again() {
    use crate::settings::{HideEdgeBorders, SmartGaps};
    for (hide, smart_gaps) in [
        (HideEdgeBorders::Smart, SmartGaps::Off),
        (HideEdgeBorders::SmartNoGaps, SmartGaps::Off),
        (HideEdgeBorders::None, SmartGaps::On),
    ] {
        let (mut tree, o1) = tree_with_output();
        tree.settings.hide_edge_borders = hide;
        tree.settings.smart_gaps = smart_gaps;
        tree.settings.gaps.inner = 10;
        let usable = [(o1, Rect::new(0, 0, 1000, 576))];
        // workspace [split v [tabbed [a, split v [d, e]]]]: smart gaps treat tabs right below the workspace as one
        // window whatever is in front, so they are one level further down.
        let a = tree.manage(window(1));
        let b = tree.manage(window(2));
        tree.focus(a, &Owner::User);
        tree.run_command_str("split v", &Owner::User);
        let c = tree.manage(window(3));
        tree.focus(a, &Owner::User);
        tree.run_command_str("split h", &Owner::User);
        tree.run_command_str("layout tabbed", &Owner::User);
        let d = tree.manage(window(4));
        tree.run_command_str("split v", &Owner::User);
        let e = tree.manage(window(5));
        tree.close(b);
        tree.close(c);
        let ws = tree.workspace_of(a).unwrap();
        assert_eq!(tree.get(ws).nodes.len(), 1, "{hide:?} {smart_gaps:?}");
        assert_eq!(tree.get(tree.get(tree.get(a).parent.unwrap()).parent.unwrap()).parent, Some(ws));
        assert_eq!(tree.get(d).parent, tree.get(e).parent);

        tree.focus(a, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
        let alone = tree.get(a).window_rect;
        tree.focus(d, &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
        let split = (tree.get(d).rect, tree.get(d).window_rect);
        tree.run_command_str("focus parent, focus left", &Owner::User);
        assert_eq!(tree.focused(&Owner::User), Some(a), "{hide:?} {smart_gaps:?}");
        assert_render_matches_full(&mut tree, &usable);
        assert_eq!(tree.get(a).window_rect, alone, "{hide:?} {smart_gaps:?}");
        tree.run_command_str("focus right", &Owner::User);
        assert_render_matches_full(&mut tree, &usable);
        assert_eq!((tree.get(d).rect, tree.get(d).window_rect), split, "{hide:?} {smart_gaps:?}");
    }
}
