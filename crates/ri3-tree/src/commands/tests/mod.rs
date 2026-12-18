//! Command tests. Expected trees, focus and replies are ported from i3's testsuite (`i3/testcases/t/*.t`)
//! where a test applies; the test name or comment names the testcase.
//!
//! Layouts are written like i3's `cmp_tree`: the workspace's children, split containers as `H[…]`, `V[…]`,
//! `T[…]` (tabbed) and `S[…]` (stacked), windows by name, empty containers as `_`, and `*` after the
//! focused container. Floating containers follow as `F[…]`.

mod criteria;
mod drag;
mod focus;
mod fullscreen;
mod gaps;
mod groups;
mod isolation;
mod layout;
mod manage;
mod marks;
mod mouse;
mod movement;
mod resize;
mod scratchpad;
mod state;
mod transfer;
mod workspace;

use ri3_ipc::EventType;

use crate::commands::{CommandOutcome, Effect};
use crate::con::*;
use crate::rect::Rect;
use crate::settings::Settings;
use crate::tree::Tree;

pub(super) const AGENT: &str = "agent-1";

pub(super) fn agent() -> Owner {
    Owner::Agent(AGENT.into())
}

/// A tree with one 1000×600 user output, `OUT-1`.
pub(super) struct Fixture {
    pub tree: Tree,
    next_window: u64,
}

impl Fixture {
    pub fn new() -> Fixture {
        Fixture::with_settings(Settings::default())
    }

    pub fn with_settings(settings: Settings) -> Fixture {
        let mut tree = Tree::new(settings);
        tree.add_output("OUT-1", Rect::new(0, 0, 1000, 600), Owner::User);
        tree.take_events();
        Fixture { tree, next_window: 1 }
    }

    /// Adds a second user output to the right of the first.
    pub fn with_two_outputs() -> Fixture {
        let mut f = Fixture::new();
        f.tree.add_output("OUT-2", Rect::new(1000, 0, 1000, 600), Owner::User);
        f.tree.take_events();
        f
    }

    /// Adds an agent output far away from the user's.
    pub fn add_agent_output(&mut self) -> ConId {
        let output = self.tree.add_output("AGENT-1", Rect::new(10_000, 0, 1280, 720), agent());
        self.tree.take_events();
        output
    }

    pub fn window_info(&mut self, name: &str) -> WindowInfo {
        let id = self.next_window;
        self.next_window += 1;
        WindowInfo {
            id: Some(WindowId(id)),
            class: Some(name.into()),
            instance: Some(name.into()),
            title: Some(name.into()),
            ..Default::default()
        }
    }

    /// Opens a user window called `name` (class, instance and title).
    pub fn open(&mut self, name: &str) -> ConId {
        let info = self.window_info(name);
        self.tree.manage(info)
    }

    pub fn open_as(&mut self, name: &str, owner: &Owner) -> ConId {
        let mut info = self.window_info(name);
        info.owner = owner.clone();
        self.tree.manage(info)
    }

    /// Builds a layout in `cmp_tree` notation on the focused workspace, like i3's `create_layout`: windows
    /// open in the order they are written (so the last one is the most recently focused in every container),
    /// then the starred one gets the focus.
    pub fn build(&mut self, layout: &str) {
        let ws = self.ws();
        let mut stack = vec![ws];
        let mut windows = Vec::new();
        let mut containers = vec![ws];
        let mut last = None;
        let mut starred = None;
        for ch in layout.chars() {
            let parent = *stack.last().unwrap();
            match ch {
                'H' | 'V' | 'S' | 'T' => {
                    let con = self.tree.new_con(ConKind::Con);
                    self.tree.get_mut(con).layout = match ch {
                        'H' => Layout::SplitH,
                        'V' => Layout::SplitV,
                        'S' => Layout::Stacked,
                        _ => Layout::Tabbed,
                    };
                    self.tree.attach(con, parent, true);
                    stack.push(con);
                    containers.push(con);
                    last = Some(con);
                }
                ']' => last = stack.pop(),
                '*' => starred = last,
                '[' | ' ' => {}
                name => {
                    let con = self.tree.new_con(ConKind::Con);
                    let info = self.window_info(&name.to_string());
                    self.tree.get_mut(con).window = Some(info);
                    self.tree.attach(con, parent, true);
                    windows.push(con);
                    last = Some(con);
                }
            }
        }
        for c in containers {
            self.tree.fix_percent(c);
        }
        for w in windows {
            self.tree.focus(w, &Owner::User);
        }
        if let Some(con) = starred {
            self.tree.focus(con, &Owner::User);
        }
        self.tree.take_events();
    }

    /// Opens a floating user window of the given size.
    pub fn open_floating(&mut self, name: &str, size: (i32, i32)) -> ConId {
        let mut info = self.window_info(name);
        info.window_type = Some("dialog".into());
        info.requested_size = Some(size);
        self.tree.manage(info)
    }

    pub fn cmd(&mut self, command: &str) -> CommandOutcome {
        self.tree.run_command_str(command, &Owner::User)
    }

    pub fn cmd_as(&mut self, owner: &Owner, command: &str) -> CommandOutcome {
        self.tree.run_command_str(command, owner)
    }

    /// Runs a user command and checks that every operation succeeded.
    #[track_caller]
    pub fn ok(&mut self, command: &str) -> CommandOutcome {
        let outcome = self.cmd(command);
        assert!(outcome.results.iter().all(|r| r.success), "`{command}` failed: {:?}", outcome.results);
        outcome
    }

    /// Runs a user command and returns its single error message.
    #[track_caller]
    pub fn error(&mut self, command: &str) -> String {
        let outcome = self.cmd(command);
        assert_eq!(outcome.results.len(), 1, "`{command}`: {:?}", outcome.results);
        assert!(!outcome.results[0].success, "`{command}` succeeded");
        outcome.results[0].error.clone().unwrap_or_default()
    }

    pub fn focused(&self) -> ConId {
        self.tree.focused(&Owner::User).expect("nothing focused")
    }

    /// The name of the focused window (`_` for containers without a window).
    pub fn focused_name(&self) -> String {
        self.name(self.focused())
    }

    pub fn name(&self, con: ConId) -> String {
        let c = self.tree.get(con);
        match (&c.window, c.kind) {
            (Some(w), _) => w.title.clone().unwrap_or_default(),
            (None, ConKind::Workspace) => c.name().to_string(),
            (None, _) => "_".into(),
        }
    }

    /// The focused workspace.
    pub fn ws(&self) -> ConId {
        self.tree.workspace_of(self.focused()).unwrap()
    }

    pub fn ws_name(&self) -> String {
        self.tree.get(self.ws()).name().to_string()
    }

    pub fn ws_named(&self, name: &str) -> ConId {
        self.tree.workspace_named(&Owner::User, name).unwrap_or_else(|| panic!("no workspace {name}"))
    }

    /// The layout of the focused workspace in `cmp_tree` notation.
    pub fn layout(&self) -> String {
        self.layout_of(self.ws())
    }

    pub fn layout_of(&self, ws: ConId) -> String {
        let focused = self.tree.focused(&Owner::User);
        let c = self.tree.get(ws);
        let mut parts: Vec<String> = c.nodes.iter().map(|&n| self.repr(n, focused)).collect();
        parts.extend(c.floating_nodes.iter().map(|&n| {
            let inner: Vec<String> = self.tree.get(n).nodes.iter().map(|&w| self.repr(w, focused)).collect();
            format!("F[{}]", inner.join(" "))
        }));
        parts.join(" ")
    }

    fn repr(&self, con: ConId, focused: Option<ConId>) -> String {
        let c = self.tree.get(con);
        let star = if focused == Some(con) { "*" } else { "" };
        if c.window.is_some() || c.nodes.is_empty() {
            return format!("{}{star}", self.name(con));
        }
        let letter = match c.layout {
            Layout::SplitH => "H",
            Layout::SplitV => "V",
            Layout::Tabbed => "T",
            Layout::Stacked => "S",
            other => panic!("unexpected layout {other:?}"),
        };
        let inner: Vec<String> = c.nodes.iter().map(|&n| self.repr(n, focused)).collect();
        format!("{letter}[{}]{star}", inner.join(" "))
    }

    /// Names of the user's workspaces in tree order.
    pub fn workspace_names(&self) -> Vec<String> {
        self.tree.workspaces().into_iter().map(|w| self.tree.get(w).name().to_string()).collect()
    }

    /// `(type, change)` of the events since the last call.
    pub fn events(&mut self) -> Vec<(EventType, String)> {
        self.tree
            .take_events()
            .into_iter()
            .map(|e| {
                let payload: serde_json::Value = serde_json::from_slice(&e.payload).unwrap();
                (e.event_type, payload["change"].as_str().unwrap_or_default().to_string())
            })
            .collect()
    }

    /// The window events with `change`, as container names.
    pub fn window_events(&mut self, change: &str) -> Vec<String> {
        self.tree
            .take_events()
            .into_iter()
            .filter_map(|e| {
                if e.event_type != EventType::Window {
                    return None;
                }
                let payload: serde_json::Value = serde_json::from_slice(&e.payload).unwrap();
                (payload["change"] == change).then(|| payload["container"]["name"].as_str().unwrap_or("_").to_string())
            })
            .collect()
    }

    pub fn kills(outcome: &CommandOutcome) -> Vec<WindowId> {
        outcome
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::Kill { window, .. } => Some(*window),
                _ => None,
            })
            .collect()
    }

    pub fn percents(&self, con: ConId) -> Vec<f64> {
        self.tree.get(con).nodes.iter().map(|&n| self.tree.get(n).percent).collect()
    }
}

#[track_caller]
pub(super) fn assert_percents(actual: &[f64], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < 1e-9, "{actual:?} vs {expected:?}");
    }
}
