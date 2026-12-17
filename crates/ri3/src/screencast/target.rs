//! What a screen cast shows and what the picker offers: outputs, windows and groups (any container of the tree
//! holding windows, typically a tabbed or split container, or a whole workspace).

use ri3_tree::{ConId, ConKind, Owner, Rect, Tree};
use serde_json::{Value, json};

/// What a cast shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// All outputs together. For screenshots only.
    Screen,
    /// An output by name, as the user sees it.
    Output(String),
    /// A window or a container (group), followed live wherever it goes.
    Con(ConId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Screen,
    Output,
    Workspace,
    Group,
    Window,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Screen => "screen",
            Kind::Output => "output",
            Kind::Workspace => "workspace",
            Kind::Group => "group",
            Kind::Window => "window",
        }
    }
}

/// One choice in the picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub target: Target,
    pub kind: Kind,
    /// The keys that choose it.
    pub hint: String,
    /// What it is: `HEADLESS-1`, `workspace 1`, `T[firefox foot]`, `foot — ~/src`.
    pub label: String,
    /// Where it is or what it holds: the output size, `on workspace 1`.
    pub detail: String,
    /// Nesting below its output: the output is 0, a workspace 1, containers and windows deeper.
    pub depth: usize,
    /// The output it is on (the scratchpad has none).
    pub output: Option<String>,
    /// Where it is on screen right now (absolute logical coordinates), if it is visible.
    pub on_screen: Option<Rect>,
}

impl Candidate {
    /// All outputs together.
    pub fn screen(outputs: &[&str]) -> Candidate {
        Candidate {
            target: Target::Screen,
            kind: Kind::Screen,
            hint: String::new(),
            label: "all monitors".into(),
            detail: outputs.join(" + "),
            depth: 0,
            output: None,
            on_screen: None,
        }
    }

    pub fn to_json(&self) -> Value {
        let (con, output) = match &self.target {
            Target::Screen => (None, Some("*".to_string())),
            Target::Output(name) => (None, Some(name.clone())),
            Target::Con(con) => (Some(con.0), self.output.clone()),
        };
        json!({
            "hint": self.hint,
            "kind": self.kind.name(),
            "label": self.label,
            "detail": self.detail,
            "con_id": con,
            "output": output,
            "visible": self.on_screen.is_some(),
        })
    }
}

/// An output as the picker lists it.
pub struct OutputInfo {
    pub name: String,
    /// Logical rectangle.
    pub rect: Rect,
    /// Physical size of the picture.
    pub pixels: (i32, i32),
}

/// Hints for `n` choices: single letters while they last, then two letters, like a keyboard-driven link hinter.
pub fn hints(n: usize) -> Vec<String> {
    const KEYS: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
    if n <= KEYS.len() {
        return KEYS[..n].iter().map(|&k| (k as char).to_string()).collect();
    }
    KEYS.iter().flat_map(|&a| KEYS.iter().map(move |&b| format!("{}{}", a as char, b as char))).take(n).collect()
}

/// The text of a window entry: `class — title`.
fn window_label(tree: &Tree, con: ConId) -> String {
    let Some(w) = &tree.get(con).window else { return String::new() };
    let class = w.class.clone().unwrap_or_default();
    match w.title.as_deref() {
        Some(title) if !title.is_empty() && title != class => format!("{class} — {title}"),
        _ => class,
    }
}

/// Whether a container is on screen: mapped and the selected tab of every tabbed or stacked ancestor.
fn on_screen(tree: &Tree, con: ConId) -> Option<Rect> {
    tree.is_window_visible(con).then(|| tree.get(con).rect)
}

/// Everything the user may share, in the order the picker lists it: each output, then its workspaces, each
/// followed by its containers and windows in tree order. `types` is the portal's bitmask (1 monitors,
/// 2 windows); groups count as windows.
pub fn candidates(tree: &Tree, outputs: &[OutputInfo], types: u32) -> Vec<Candidate> {
    let monitors = types & super::portal::SOURCE_MONITOR != 0 || types & super::portal::SOURCE_WINDOW == 0;
    let windows = types & super::portal::SOURCE_WINDOW != 0;
    let groups = tree.shareable_groups(&Owner::User);
    let mut out = Vec::new();
    for output in tree.outputs_of(&Owner::User) {
        let name = tree.get(output).name().to_string();
        let info = outputs.iter().find(|o| o.name == name);
        if monitors && let Some(info) = info {
            out.push(Candidate {
                target: Target::Output(name.clone()),
                kind: Kind::Output,
                hint: String::new(),
                label: name.clone(),
                detail: format!("{}×{}", info.pixels.0, info.pixels.1),
                depth: 0,
                output: Some(name.clone()),
                on_screen: Some(info.rect),
            });
        }
        if !windows {
            continue;
        }
        for ws in tree.get(tree.output_content(output)).nodes.clone() {
            let ws_name = tree.get(ws).name().to_string();
            let mut stack = vec![(ws, 1usize)];
            while let Some((con, depth)) = stack.pop() {
                let c = tree.get(con);
                let (kind, label, detail) = if c.window.is_some() {
                    (Kind::Window, window_label(tree, con), format!("on workspace {ws_name}"))
                } else if !groups.contains(&con) {
                    continue;
                } else if c.kind == ConKind::Workspace {
                    (Kind::Workspace, format!("workspace {ws_name}"), tree.layout_summary(con))
                } else {
                    (Kind::Group, tree.layout_summary(con), format!("on workspace {ws_name}"))
                };
                out.push(Candidate {
                    target: Target::Con(con),
                    kind,
                    hint: String::new(),
                    label,
                    detail,
                    depth,
                    output: Some(name.clone()),
                    on_screen: on_screen(tree, con),
                });
                let children: Vec<ConId> = c.nodes.iter().chain(c.floating_nodes.iter()).copied().collect();
                for child in children.into_iter().rev() {
                    // Floating containers only wrap their window: list the window at the same depth.
                    let child_depth = if tree.get(child).kind == ConKind::FloatingCon { depth } else { depth + 1 };
                    stack.push((child, child_depth));
                }
            }
        }
    }
    assign_hints(&mut out);
    out
}

/// Gives every choice the keys that choose it.
pub fn assign_hints(candidates: &mut [Candidate]) {
    let hints = hints(candidates.len());
    for (candidate, hint) in candidates.iter_mut().zip(hints) {
        candidate.hint = hint;
    }
}

/// What `restore_data` remembers of a choice, to share the same thing again next time without asking.
pub fn restore_data(tree: &Tree, target: &Target, instance: &str) -> String {
    let value = match target {
        Target::Screen => json!({}),
        Target::Output(name) => json!({ "kind": "output", "output": name }),
        Target::Con(con) => {
            let c = tree.get(*con);
            let workspace = tree.workspace_of(*con).map(|ws| tree.get(ws).name().to_string());
            match &c.window {
                Some(w) => json!({
                    "kind": "window", "instance": instance, "con": con.0,
                    "app_id": w.class, "title": w.title, "workspace": workspace,
                }),
                None => json!({
                    "kind": if c.kind == ConKind::Workspace { "workspace" } else { "group" },
                    "instance": instance, "con": con.0,
                    "summary": tree.layout_summary(*con), "workspace": workspace,
                }),
            }
        }
    };
    value.to_string()
}

/// The target `restore_data` points at, if it still exists: in the same ri3 the very container; after a
/// restart an output by name, a window by app id (by title if there are several), a workspace by name, a group
/// by its workspace and layout summary.
pub fn restore_target(tree: &Tree, data: &str, instance: &str, outputs: &[OutputInfo]) -> Option<Target> {
    let v: Value = serde_json::from_str(data).ok()?;
    let kind = v["kind"].as_str()?;
    if kind == "output" {
        let name = v["output"].as_str()?;
        return outputs.iter().any(|o| o.name == name).then(|| Target::Output(name.to_string()));
    }
    let workspace = v["workspace"].as_str();
    if v["instance"].as_str() == Some(instance)
        && let Some(con) = v["con"].as_u64().map(ConId)
        && tree.exists(con)
    {
        let c = tree.get(con);
        let same_kind = match kind {
            "window" => c.window.is_some(),
            "workspace" => c.kind == ConKind::Workspace,
            _ => c.window.is_none() && c.kind == ConKind::Con,
        };
        if same_kind {
            return Some(Target::Con(con));
        }
    }
    let ws_name = |con: ConId| tree.workspace_of(con).map(|ws| tree.get(ws).name().to_string());
    match kind {
        "window" => {
            let app_id = v["app_id"].as_str()?;
            let matching: Vec<ConId> = tree
                .all_windows()
                .into_iter()
                .filter(|&c| tree.get(c).window.as_ref().is_some_and(|w| w.class.as_deref() == Some(app_id)))
                .collect();
            let by_title = matching
                .iter()
                .copied()
                .find(|&c| tree.get(c).window.as_ref().and_then(|w| w.title.as_deref()) == v["title"].as_str());
            // Never guess between several windows of the app: the wrong one could show something private.
            by_title.or(matching.first().copied().filter(|_| matching.len() == 1)).map(Target::Con)
        }
        "workspace" => tree.workspace_named(&Owner::User, workspace?).map(Target::Con),
        _ => {
            let summary = v["summary"].as_str()?;
            tree.shareable_groups(&Owner::User)
                .into_iter()
                .find(|&g| {
                    tree.get(g).kind == ConKind::Con
                        && tree.layout_summary(g) == summary
                        && ws_name(g).as_deref() == workspace
                })
                .map(Target::Con)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ri3_tree::{Settings, WindowId, WindowInfo};

    fn window(tree: &mut Tree, n: u64, class: &str) -> ConId {
        tree.manage(WindowInfo {
            id: Some(WindowId(n)),
            class: Some(class.into()),
            instance: Some(class.into()),
            title: Some(format!("{class} {n}")),
            ..Default::default()
        })
    }

    /// One output; workspace 1 is two tabbed halves `T[firefox foot] T[foot]`.
    fn setup() -> (Tree, Vec<OutputInfo>, ConId) {
        let mut tree = Tree::new(Settings::default());
        tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
        let a = window(&mut tree, 1, "firefox");
        tree.run_command_str("split h, layout tabbed", &Owner::User);
        window(&mut tree, 2, "foot");
        let group = tree.get(a).parent.unwrap();
        tree.run_command_str("focus parent, focus right", &Owner::User);
        window(&mut tree, 3, "foot");
        tree.render(&[]);
        let outputs = vec![OutputInfo { name: "OUT-1".into(), rect: Rect::new(0, 0, 1000, 600), pixels: (2000, 1200) }];
        (tree, outputs, group)
    }

    #[test]
    fn hints_are_letters_then_pairs() {
        assert_eq!(hints(3), ["a", "b", "c"]);
        let many = hints(30);
        assert_eq!(many.len(), 30);
        assert_eq!(&many[..2], ["aa", "ab"]);
        assert_eq!(many[29], "bd");
    }

    #[test]
    fn lists_outputs_workspaces_groups_and_windows() {
        let (tree, outputs, group) = setup();
        let list = candidates(&tree, &outputs, 3);
        let rows: Vec<(String, &str, &str, usize)> =
            list.iter().map(|c| (c.hint.clone(), c.kind.name(), c.label.as_str(), c.depth)).collect();
        let row = |h: &str, k, l, d| (h.to_string(), k, l, d);
        assert_eq!(
            rows,
            [
                row("a", "output", "OUT-1", 0),
                row("b", "workspace", "workspace 1", 1),
                row("c", "group", "T[firefox foot]", 2),
                row("d", "window", "firefox — firefox 1", 3),
                row("e", "window", "foot — foot 2", 3),
                row("f", "window", "foot — foot 3", 2),
            ]
        );
        assert_eq!(list[2].target, Target::Con(group));
        assert_eq!(list[0].detail, "2000×1200");
        assert_eq!(list[2].detail, "on workspace 1");
        // The background tab is not on screen, the selected one is.
        assert!(list[3].on_screen.is_none());
        assert!(list[4].on_screen.is_some());
    }

    #[test]
    fn types_filter_the_list() {
        let (tree, outputs, _) = setup();
        let monitors = candidates(&tree, &outputs, 1);
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].kind, Kind::Output);
        let windows = candidates(&tree, &outputs, 2);
        assert!(windows.iter().all(|c| c.kind != Kind::Output));
        assert_eq!(windows[0].hint, "a");
    }

    #[test]
    fn restores_in_the_same_session_and_after_a_restart() {
        let (tree, outputs, group) = setup();
        let data = restore_data(&tree, &Target::Con(group), "pid-1");
        assert_eq!(restore_target(&tree, &data, "pid-1", &outputs), Some(Target::Con(group)));
        // Another ri3: found again by workspace and layout.
        assert_eq!(restore_target(&tree, &data, "pid-2", &outputs), Some(Target::Con(group)));
        let output = restore_data(&tree, &Target::Output("OUT-1".into()), "pid-1");
        assert_eq!(restore_target(&tree, &output, "x", &outputs), Some(Target::Output("OUT-1".into())));
        assert_eq!(restore_target(&tree, &output, "x", &[]), None);
        assert_eq!(restore_target(&tree, "garbage", "x", &outputs), None);
    }

    #[test]
    fn restores_a_window_by_app_id_and_title() {
        let (tree, outputs, _) = setup();
        let foot3 = tree.all_windows().into_iter().find(|&c| tree.get(c).window.as_ref().unwrap().title.as_deref() == Some("foot 3")).unwrap();
        let data = restore_data(&tree, &Target::Con(foot3), "old");
        assert_eq!(restore_target(&tree, &data, "new", &outputs), Some(Target::Con(foot3)));
    }
}
