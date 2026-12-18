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
            r#"{{"id":{id},"type":"con","orientation":"horizontal","scratchpad_state":"none","#,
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
            r#""border":"normal","current_border_width":2,"#,
            r#""rect":{{"x":0,"y":0,"width":1000,"height":600}},"#,
            r#""deco_rect":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""window_rect":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""geometry":{{"x":0,"y":0,"width":0,"height":0}},"#,
            r#""name":"1","window_icon_padding":-1,"num":1,"#,
            r#""gaps":{{"inner":0,"top":0,"right":0,"bottom":0,"left":0}},"#,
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
