use super::Fixture;
use crate::con::Gaps;
use crate::rect::Rect;

#[test]
fn gaps_on_the_current_workspace() {
    // 319-gaps.t
    let mut f = Fixture::new();
    let a = f.open("a");
    f.ok("gaps inner current set 10");
    f.tree.render(&[]);
    assert_eq!(f.tree.get(a).rect, Rect::new(10, 10, 980, 580));
    f.ok("gaps inner current plus 5");
    assert_eq!(f.tree.get(f.ws()).gaps.inner, 15);
    // Inner gaps never go below zero.
    f.ok("gaps inner current minus 20");
    assert_eq!(f.tree.get(f.ws()).gaps.inner, 0);
    f.ok("gaps outer current set 5");
    assert_eq!(f.tree.get(f.ws()).gaps, Gaps { inner: 0, top: 5, right: 5, bottom: 5, left: 5 });
    f.ok("gaps horizontal current plus 5");
    assert_eq!(f.tree.get(f.ws()).gaps, Gaps { inner: 0, top: 5, right: 10, bottom: 5, left: 10 });
    f.ok("gaps vertical current toggle 7");
    assert_eq!(f.tree.get(f.ws()).gaps, Gaps { inner: 0, top: 0, right: 10, bottom: 0, left: 10 });
    f.ok("gaps vertical current toggle 7");
    assert_eq!((f.tree.get(f.ws()).gaps.top, f.tree.get(f.ws()).gaps.bottom), (7, 7));
    // Outer gaps can go negative, down to compensating the inner gaps.
    f.ok("gaps inner current set 4, gaps top current set -10");
    assert_eq!(f.tree.get(f.ws()).gaps.top, -4);
}

#[test]
fn gaps_on_all_workspaces() {
    let mut f = Fixture::new();
    f.open("a");
    f.ok("gaps inner current set 10");
    f.ok("gaps inner all set 8");
    // The global value changes and the workspace's own offset is reset.
    assert_eq!(f.tree.settings.gaps.inner, 8);
    assert_eq!(f.tree.get(f.ws()).gaps.inner, 0);
    f.ok("gaps outer all plus 3");
    assert_eq!(f.tree.settings.gaps.top, 3);
    assert_eq!(f.tree.effective_gaps(f.focused()).top, 3);
}

#[test]
fn agents_cannot_change_the_global_gaps() {
    let mut f = Fixture::new();
    f.add_agent_output();
    let agent = super::agent();
    let x = f.open_as("x", &agent);
    f.cmd_as(&agent, "gaps inner all set 8");
    assert_eq!(f.tree.settings.gaps, Gaps::default());
    assert_eq!(f.tree.effective_gaps(x).inner, 8);
    f.cmd_as(&agent, "gaps outer all plus 3");
    assert_eq!(f.tree.effective_gaps(x).top, 3);
    assert_eq!(f.tree.settings.gaps, Gaps::default());
}
