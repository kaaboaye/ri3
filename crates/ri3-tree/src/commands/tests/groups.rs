//! Screen-cast groups: which containers can be shared, what they show, hidden workspaces laid out.

use super::Fixture;
use crate::con::*;
use crate::rect::Rect;

fn window_named(f: &Fixture, name: &str) -> ConId {
    f.tree.all_windows().into_iter().find(|&c| f.name(c) == name).unwrap_or_else(|| panic!("no window {name}"))
}

/// The names of the windows a group shows, front to back.
fn shown(f: &Fixture, group: ConId) -> Vec<String> {
    let name = |id| f.name(f.tree.find_window(id).unwrap()).to_string();
    f.tree.group(group).unwrap().windows.iter().map(|(id, _)| name(*id)).collect()
}

/// The developer's screen: one workspace, two tabbed halves (Chrome, Slack, a terminal | SMS, VS Code, mail).
fn two_tabbed_halves(f: &mut Fixture) -> (ConId, ConId) {
    f.build("T[c s t*] T[m v e]");
    let ws = f.ws();
    let nodes = f.tree.get(ws).nodes.clone();
    f.tree.render(&[]);
    (nodes[0], nodes[1])
}

#[test]
fn summary_names_windows_by_class() {
    let mut f = Fixture::new();
    let (left, _) = two_tabbed_halves(&mut f);
    assert_eq!(f.tree.layout_summary(left), "T[c s t]");
    assert_eq!(f.tree.layout_summary(f.ws()), "H[T[c s t] T[m v e]]");
}

#[test]
fn groups_are_workspaces_and_containers_with_windows() {
    let mut f = Fixture::new();
    let (left, right) = two_tabbed_halves(&mut f);
    let ws = f.ws();
    assert_eq!(f.tree.shareable_groups(&Owner::User), vec![ws, left, right]);
    // Empty workspaces are no groups; neither is the agent's tree.
    f.cmd("workspace 2");
    f.add_agent_output();
    assert_eq!(f.tree.shareable_groups(&Owner::User), vec![ws, left, right]);
}

#[test]
fn a_tabbed_group_shows_its_selected_tab() {
    let mut f = Fixture::new();
    let (left, right) = two_tabbed_halves(&mut f);
    assert_eq!(shown(&f, left), ["t"]);
    // The right half's selected tab is its last opened window, though the user's focus is elsewhere.
    assert_eq!(shown(&f, right), ["e"]);
    // The workspace shows one window per half.
    assert_eq!(shown(&f, f.ws()), ["t", "e"]);
}

#[test]
fn content_rect_is_the_selected_window_without_decorations() {
    let mut f = Fixture::new();
    let (left, _) = two_tabbed_halves(&mut f);
    let d = f.tree.settings.deco_height;
    // The left half is 500×600; tabs take the top, 2px borders the sides and the bottom.
    assert_eq!(f.tree.group(left).unwrap().rect, Rect::new(2, d, 496, 600 - d - 2));
    // Switching tabs keeps the size.
    let slack = window_named(&f, "s");
    f.tree.focus(slack, &Owner::User);
    f.tree.render(&[]);
    assert_eq!(shown(&f, left), ["s"]);
    assert_eq!(f.tree.group(left).unwrap().rect, Rect::new(2, d, 496, 600 - d - 2));
}

#[test]
fn hidden_workspaces_are_laid_out_but_unmapped() {
    let mut f = Fixture::new();
    let (left, _) = two_tabbed_halves(&mut f);
    f.cmd("workspace 2");
    f.open("o");
    f.tree.render(&[]);
    let term = window_named(&f, "t");
    assert!(!f.tree.get(left).mapped);
    assert!(!f.tree.is_window_visible(term));
    let d = f.tree.settings.deco_height;
    assert_eq!(f.tree.group(left).unwrap().rect, Rect::new(2, d, 496, 600 - d - 2));

    // A window moved into the hidden group is laid out there right away.
    let other = window_named(&f, "o");
    f.tree.focus(other, &Owner::User);
    f.cmd(&format!("[con_id={}] mark share", left.0));
    f.cmd("move container to mark share");
    f.tree.render(&[]);
    assert!(f.tree.has_ancestor(other, left));
    assert!(!f.tree.get(other).mapped);
    assert_eq!(f.tree.get(other).rect, f.tree.get(term).rect);
    assert_eq!(f.tree.layout_summary(left), "T[c s t o]");
}

#[test]
fn hidden_workspace_follows_its_output_size() {
    let mut f = Fixture::new();
    f.open("a");
    let ws1 = f.ws();
    f.cmd("workspace 2");
    f.open("b");
    let out = f.tree.output_of(ws1).unwrap();
    f.tree.set_output_rect(out, Rect::new(0, 0, 800, 400));
    f.tree.render(&[(out, Rect::new(0, 20, 800, 380))]);
    assert_eq!(f.tree.get(ws1).rect, Rect::new(0, 20, 800, 380));
    assert_eq!(f.tree.get(window_named(&f, "a")).rect, Rect::new(0, 20, 800, 380));
    assert!(!f.tree.get(ws1).mapped);
}
