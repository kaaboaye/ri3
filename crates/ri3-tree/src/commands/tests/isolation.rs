//! Agent sessions and the user share the tree but never see or change each other's containers, workspaces,
//! outputs, marks or focus through commands.

use super::{Fixture, agent};
use crate::con::{FullscreenMode, Owner};

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.add_agent_output();
    f.open("u1");
    f.open("u2");
    f.open_as("a1", &agent());
    f.open_as("a2", &agent());
    f
}

fn agent_focused_name(f: &Fixture) -> String {
    f.name(f.tree.focused(&agent()).unwrap())
}

#[test]
fn criteria_only_match_the_owners_containers() {
    let mut f = setup();
    assert!(Fixture::kills(&f.ok("[class=^a] kill")).is_empty());
    assert_eq!(f.ok("[class=.] exec true").effects.len(), 2);
    assert_eq!(f.error("[class=a1] focus"), "No window matches given criteria");
    let a1 = f.tree.cons_of(&agent()).into_iter().find(|&c| f.name(c) == "a1").unwrap();
    assert_eq!(f.ok(&format!("[con_id={}] exec true", a1.0)).effects.len(), 0);

    let outcome = f.cmd_as(&agent(), "[class=.] kill");
    assert_eq!(Fixture::kills(&outcome).len(), 2);
    assert_eq!(
        f.cmd_as(&agent(), "[class=u1] focus").results[0].error.as_deref(),
        Some("No window matches given criteria")
    );
}

#[test]
fn agent_commands_do_not_move_the_users_focus() {
    let mut f = setup();
    let user_focus = f.focused();
    for command in ["focus left", "move left", "layout tabbed", "split v", "floating toggle", "fullscreen", "kill"] {
        f.cmd_as(&agent(), command);
        assert_eq!(f.focused(), user_focus, "after agent `{command}`");
    }
    assert_eq!(f.layout(), "u1 u2*");
    f.ok("focus left");
    assert_eq!(f.focused_name(), "u1");
    assert_eq!(agent_focused_name(&f), "a1");
}

#[test]
fn agent_workspaces_have_their_own_names() {
    let mut f = setup();
    let outcome = f.cmd_as(&agent(), "workspace 1");
    assert!(outcome.results[0].success);
    let agent_ws = f.tree.workspace_of(f.tree.focused(&agent()).unwrap()).unwrap();
    assert_eq!(f.tree.get(agent_ws).name(), "1");
    assert_eq!(f.tree.get(agent_ws).owner, agent());
    assert_ne!(Some(agent_ws), f.tree.workspace_named(&Owner::User, "1"));
    assert_eq!(f.layout(), "u1 u2*");

    // Moving windows only reaches the agent's own workspaces (the empty one was closed meanwhile).
    f.cmd_as(&agent(), "workspace 11; move to workspace 1");
    let agent_ws = f.tree.workspace_named(&agent(), "1").unwrap();
    assert_eq!(f.layout_of(agent_ws), "a2");
    assert_eq!(f.layout_of(f.ws_named("1")), "u1 u2*");
    // Workspace switching through the user's workspaces never lands on the agent's.
    f.ok("workspace next");
    assert_eq!(f.tree.get(f.ws()).owner, Owner::User);
}

#[test]
fn agents_only_see_their_outputs() {
    let mut f = setup();
    let outcome = f.cmd_as(&agent(), "focus output OUT-1");
    assert_eq!(outcome.results[0].error.as_deref(), Some("No output matched"));
    let outcome = f.cmd_as(&agent(), "move container to output OUT-1");
    assert_eq!(outcome.results[0].error.as_deref(), Some("No output matched"));
    // `AGENT-1` is not one of the user's outputs.
    assert_eq!(f.error("move container to output AGENT-1"), "No output matched");
    assert_eq!(f.layout(), "u1 u2*");
    // Directional focus does not cross into the agent's outputs either.
    f.ok("focus output right");
    assert_eq!(f.tree.get(f.ws()).owner, Owner::User);
}

#[test]
fn marks_are_per_owner() {
    let mut f = setup();
    f.ok("mark m");
    f.cmd_as(&agent(), "mark m");
    let u2 = f.focused();
    assert_eq!(f.tree.get(u2).marks, ["m"]);
    f.ok("unmark");
    let a2 = f.tree.focused(&agent()).unwrap();
    assert_eq!(f.tree.get(a2).marks, ["m"]);
    assert_eq!(f.error("swap with mark m"), "Could not find container for mark = m");
}

#[test]
fn agent_global_fullscreen_stays_on_its_output() {
    let mut f = setup();
    f.cmd_as(&agent(), "fullscreen global");
    let a2 = f.tree.focused(&agent()).unwrap();
    assert_eq!(f.tree.get(a2).fullscreen, FullscreenMode::Output);
    f.ok("fullscreen");
    assert_eq!(f.tree.get(a2).fullscreen, FullscreenMode::Output);
}

#[test]
fn agent_window_events_do_not_announce_focus() {
    let mut f = Fixture::new();
    f.add_agent_output();
    f.open("u");
    f.events();
    f.open_as("a", &agent());
    f.cmd_as(&agent(), "workspace 12");
    let events = f.events();
    assert!(events.iter().all(|(_, change)| change != "focus"), "{events:?}");
}
