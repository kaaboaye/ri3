//! Criteria matching, counted through `[…] exec` (which runs once per matched container).

use super::Fixture;
use crate::con::Owner;

fn count(f: &mut Fixture, criteria: &str) -> usize {
    let outcome = f.ok(&format!("{criteria} exec true"));
    outcome.effects.len()
}

fn setup() -> Fixture {
    let mut f = Fixture::new();
    f.open("firefox");
    let mut info = f.window_info("Term");
    info.instance = Some("urxvt".into());
    info.window_role = Some("main".into());
    info.machine = Some("host".into());
    info.x11_id = Some(0x400001);
    f.tree.manage(info);
    let mut dialog = f.window_info("dialog");
    dialog.window_type = Some("dialog".into());
    f.tree.manage(dialog);
    f
}

#[test]
fn window_properties() {
    // 119-match.t
    let mut f = setup();
    assert_eq!(count(&mut f, "[class=^firefox$]"), 1);
    assert_eq!(count(&mut f, "[class=fire]"), 1);
    assert_eq!(count(&mut f, "[class=FIRE]"), 0);
    assert_eq!(count(&mut f, "[class=(?i)FIRE]"), 1);
    assert_eq!(count(&mut f, "[instance=urxvt]"), 1);
    assert_eq!(count(&mut f, "[window_role=main]"), 1);
    assert_eq!(count(&mut f, "[machine=host]"), 1);
    // Unset properties match as empty strings.
    assert_eq!(count(&mut f, "[window_role=^$]"), 2);
    assert_eq!(count(&mut f, "[id=0x400001]"), 1);
    assert_eq!(count(&mut f, "[window_type=dialog]"), 1);
    assert_eq!(count(&mut f, "[window_type=normal]"), 2);
    assert_eq!(count(&mut f, "[class=. title=^Term$]"), 1);
    assert_eq!(count(&mut f, "[all]"), 3);
}

#[test]
fn container_criteria() {
    // 261-match-con_id-con_mark-combinations.t
    let mut f = setup();
    let ws = f.ws();
    assert_eq!(count(&mut f, &format!("[con_id={}]", ws.0)), 1);
    assert_eq!(count(&mut f, "[con_id=__focused__]"), 1);
    assert_eq!(count(&mut f, "[workspace=^1$]"), 3);
    assert_eq!(count(&mut f, "[workspace=__focused__]"), 3);
    assert_eq!(count(&mut f, "[tiling]"), 2);
    assert_eq!(count(&mut f, "[floating]"), 1);
    assert_eq!(count(&mut f, "[floating_from=auto]"), 1);
    assert_eq!(count(&mut f, "[tiling_from=auto]"), 2);
    f.ok("[class=firefox] floating toggle");
    assert_eq!(count(&mut f, "[floating_from=user]"), 1);
    f.ok("[class=firefox] floating toggle");
    assert_eq!(count(&mut f, "[tiling_from=user]"), 1);
    f.ok("[class=firefox] mark --add web; [class=firefox] mark --add browser");
    assert_eq!(count(&mut f, "[con_mark=^web$]"), 1);
    assert_eq!(count(&mut f, "[con_mark=^nope$]"), 0);
}

#[test]
fn focused_values() {
    // 251-command-criteria-focused.t
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    f.ok("workspace 2");
    f.open("a");
    assert_eq!(count(&mut f, "[class=__focused__]"), 2);
    assert_eq!(count(&mut f, "[class=__focused__ workspace=__focused__]"), 1);
    // Without a focused window, `__focused__` is only the literal text.
    f.ok("focus parent");
    assert_eq!(count(&mut f, "[class=__focused__]"), 0);
}

#[test]
fn urgency_criteria() {
    let mut f = Fixture::new();
    let a = f.open("a");
    let b = f.open("b");
    f.open("c");
    f.tree.update_window(b, |w| w.urgent = true);
    f.tree.update_window(a, |w| w.urgent = true);
    f.ok("[urgent=oldest] mark old; [urgent=latest] mark new");
    assert_eq!((f.tree.get(b).marks.clone(), f.tree.get(a).marks.clone()), (vec!["old".into()], vec!["new".into()]));
}

#[test]
fn invalid_criteria() {
    // 260-invalid-criteria.t, 322-match-error-crash.t
    let mut f = setup();
    assert_eq!(f.error("[con_id=abc] kill"), "Invalid match: invalid con_id");
    assert_eq!(f.error("[window_type=desktop] kill"), "Invalid match: unknown window_type value");
    let error = f.error("[title=^(?!foo)] kill");
    assert!(error.starts_with("Invalid match: regular expression \"^(?!foo)\" is not supported: "), "{error}");
    assert!(f.cmd("[title=(] kill").effects.is_empty());
}

#[test]
fn matches_are_in_creation_order() {
    let mut f = Fixture::new();
    f.open("a");
    f.open("b");
    // The last match wins for `focus`.
    f.ok("[class=.] focus");
    assert_eq!(f.focused_name(), "b");
    f.ok("[class=a] focus");
    assert_eq!(f.tree.focused(&Owner::User).map(|c| f.name(c)).as_deref(), Some("a"));
}
