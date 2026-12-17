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
