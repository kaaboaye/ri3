//! IPC replies built from the tree: `GET_TREE`, `GET_WORKSPACES`, `GET_OUTPUTS`, `GET_MARKS`.
//! Field names and values follow i3's `dump_node`; Wayland windows also get sway's `app_id`, `pid` and
//! `shell`, and `window` is null for them (it is an X11 id).

use ri3_ipc::reply;
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::con::{ConId, ConKind, Gaps, Orientation, Owner, WindowInfo};
use crate::rect::Rect;
use crate::tree::Tree;

struct RectSer(Rect);

impl Serialize for RectSer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(4))?;
        map.serialize_entry("x", &self.0.x)?;
        map.serialize_entry("y", &self.0.y)?;
        map.serialize_entry("width", &self.0.width)?;
        map.serialize_entry("height", &self.0.height)?;
        map.end()
    }
}

struct GapsSer(Gaps);

impl Serialize for GapsSer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(6))?;
        map.serialize_entry("inner", &self.0.inner)?;
        // Like i3's `dump_gaps`: `outer` mirrors `top` for compatibility with older i3ipc clients.
        map.serialize_entry("outer", &self.0.top)?;
        map.serialize_entry("top", &self.0.top)?;
        map.serialize_entry("right", &self.0.right)?;
        map.serialize_entry("bottom", &self.0.bottom)?;
        map.serialize_entry("left", &self.0.left)?;
        map.end()
    }
}

struct FocusIds<'a>(&'a [ConId]);

impl Serialize for FocusIds<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for c in self.0 {
            seq.serialize_element(&c.0)?;
        }
        seq.end()
    }
}

struct WindowPropsSer<'a> {
    tree: &'a Tree,
    w: &'a WindowInfo,
}

impl Serialize for WindowPropsSer<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in [
            ("class", &self.w.class),
            ("instance", &self.w.instance),
            ("window_role", &self.w.window_role),
            ("machine", &self.w.machine),
            ("title", &self.w.title),
        ] {
            if let Some(v) = value {
                map.serialize_entry(key, v)?;
            }
        }
        let transient_for = self.w.transient_for.and_then(|t| self.tree.find_window(t)).map(|c| c.0);
        map.serialize_entry("transient_for", &transient_for)?;
        map.end()
    }
}

struct DumpNodes<'a> {
    tree: &'a Tree,
    ids: &'a [ConId],
    user_focus: Option<ConId>,
    output_name: Option<&'a str>,
}

impl Serialize for DumpNodes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.ids.len()))?;
        for &id in self.ids {
            seq.serialize_element(&DumpNode {
                tree: self.tree,
                id,
                user_focus: self.user_focus,
                output_name: self.output_name,
            })?;
        }
        seq.end()
    }
}

/// Direct `serde::Serialize` view of a container node, matching i3's `dump_node` key order
/// (followed by Wayland/ri3 extensions `app_id`, `shell`, `pid`, `ri3_agent_session`) without
/// building an intermediate `serde_json::Value`.
pub struct DumpNode<'a> {
    tree: &'a Tree,
    id: ConId,
    user_focus: Option<ConId>,
    output_name: Option<&'a str>,
}

impl Serialize for DumpNode<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let con = self.tree.get(self.id);
        let (node_output, child_output) = match con.kind {
            ConKind::Root => (None, None),
            ConKind::Output => (None, Some(con.name())),
            _ => (self.output_name, self.output_name),
        };
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id.0)?;
        map.serialize_entry("type", con.kind.ipc_name())?;
        // Like in i3, only containers that split something have an orientation.
        let orientation = if con.is_split() { con.layout.navigation_orientation() } else { Orientation::None };
        map.serialize_entry("orientation", orientation.ipc_name())?;
        map.serialize_entry("scratchpad_state", con.scratchpad.ipc_name())?;
        let percent = if con.percent == 0.0 { None } else { Some(con.percent) };
        map.serialize_entry("percent", &percent)?;
        map.serialize_entry("urgent", &con.urgent)?;
        map.serialize_entry("marks", &con.marks)?;
        map.serialize_entry("focused", &(self.user_focus == Some(self.id)))?;
        if let Some(o) = node_output {
            map.serialize_entry("output", o)?;
        }
        map.serialize_entry("layout", con.layout.ipc_name())?;
        map.serialize_entry("workspace_layout", con.workspace_layout.ipc_name())?;
        // What i3's `dump_node` writes here: it inspects `con->layout`, not `con->last_split_layout`.
        let last_split = if con.layout == crate::con::Layout::SplitV { "splitv" } else { "splith" };
        map.serialize_entry("last_split_layout", last_split)?;
        map.serialize_entry("border", con.border_style.ipc_name())?;
        map.serialize_entry("current_border_width", &con.border_width)?;
        map.serialize_entry("rect", &RectSer(con.rect))?;
        if self.tree.draws_deco_into_frame(self.id) {
            let parent_rect = con.parent.map(|p| self.tree.get(p).rect).unwrap_or_default();
            let mut simulated = con.deco_rect;
            simulated.x = con.rect.x - parent_rect.x;
            simulated.y = con.rect.y - parent_rect.y;
            map.serialize_entry("deco_rect", &RectSer(simulated))?;
            map.serialize_entry("actual_deco_rect", &RectSer(con.deco_rect))?;
        } else {
            map.serialize_entry("deco_rect", &RectSer(con.deco_rect))?;
        }
        map.serialize_entry("window_rect", &RectSer(con.window_rect))?;
        map.serialize_entry("geometry", &RectSer(con.geometry))?;
        let name = con.window.as_ref().and_then(|w| w.title.as_deref()).or(con.name.as_deref());
        map.serialize_entry("name", &name)?;
        if let Some(f) = &con.title_format {
            map.serialize_entry("title_format", f)?;
        }
        map.serialize_entry("window_icon_padding", &con.window_icon_padding)?;
        if con.kind == ConKind::Workspace {
            map.serialize_entry("num", &con.num)?;
            map.serialize_entry("gaps", &GapsSer(con.gaps))?;
        }
        let window_id = con.window.as_ref().and_then(|w| w.x11_id);
        map.serialize_entry("window", &window_id)?;
        let window_type = con.window.as_ref().map(|w| w.window_type.as_deref().unwrap_or("normal"));
        map.serialize_entry("window_type", &window_type)?;
        if let Some(w) = &con.window {
            map.serialize_entry("window_properties", &WindowPropsSer { tree: self.tree, w })?;
        }
        map.serialize_entry(
            "nodes",
            &DumpNodes {
                tree: self.tree,
                ids: &con.nodes,
                user_focus: self.user_focus,
                output_name: child_output,
            },
        )?;
        map.serialize_entry(
            "floating_nodes",
            &DumpNodes {
                tree: self.tree,
                ids: &con.floating_nodes,
                user_focus: self.user_focus,
                output_name: child_output,
            },
        )?;
        map.serialize_entry("focus", &FocusIds(&con.focus))?;
        map.serialize_entry("fullscreen_mode", &self.tree.fullscreen_mode(self.id).ipc_value())?;
        map.serialize_entry("sticky", &con.sticky)?;
        map.serialize_entry("floating", con.floating.ipc_name())?;
        map.serialize_entry("swallows", &[(); 0])?;
        if let Some(w) = &con.window {
            if w.x11_id.is_none() {
                map.serialize_entry("app_id", &w.class)?;
                map.serialize_entry("shell", "xdg_shell")?;
            } else {
                map.serialize_entry("shell", "xwayland")?;
            }
            map.serialize_entry("pid", &w.pid)?;
        }
        if let Owner::Agent(session) = &con.owner {
            map.serialize_entry("ri3_agent_session", session)?;
        }
        map.end()
    }
}

impl Tree {
    /// Whether the container should draw its titlebar into its own frame (i3's
    /// `con_draw_decoration_into_frame`).
    pub fn draws_deco_into_frame(&self, id: ConId) -> bool {
        let con = self.get(id);
        con.is_leaf()
            && self.effective_border_style(id) == crate::con::BorderStyle::Normal
            && con.parent.is_none_or(|p| {
                !matches!(self.get(p).layout, crate::con::Layout::Tabbed | crate::con::Layout::Stacked)
            })
    }

    pub fn node_serializer(&self, id: ConId) -> DumpNode<'_> {
        let con = self.get(id);
        let output_name = match con.kind {
            ConKind::Root | ConKind::Output => None,
            _ => self.output_of(id).map(|o| self.get(o).name()),
        };
        DumpNode { tree: self, id, user_focus: self.focused(&Owner::User), output_name }
    }

    pub fn dump_node_json(&self, id: ConId) -> Vec<u8> {
        let mut out = Vec::with_capacity(512);
        serde_json::to_writer(&mut out, &self.node_serializer(id)).expect("node serializes");
        out
    }

    pub fn dump_tree_json(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4096);
        serde_json::to_writer(&mut out, &self.node_serializer(self.root)).expect("tree serializes");
        out
    }

    pub fn dump_node(&self, id: ConId) -> Value {
        serde_json::to_value(self.node_serializer(id)).expect("node serializes")
    }

    pub fn dump_tree(&self) -> Value {
        self.dump_node(self.root)
    }

    pub fn workspaces_reply(&self) -> Vec<reply::Workspace> {
        let focused_ws = self.focused(&Owner::User).and_then(|f| self.workspace_of(f));
        self.workspaces()
            .into_iter()
            .map(|ws| {
                let con = self.get(ws);
                let output = self.output_of(ws).unwrap();
                reply::Workspace {
                    id: ws.0,
                    num: con.num,
                    name: con.name().to_string(),
                    visible: self.is_visible_workspace(ws),
                    focused: focused_ws == Some(ws),
                    urgent: con.urgent,
                    rect: con.rect.to_ipc(),
                    output: self.get(output).name().to_string(),
                }
            })
            .collect()
    }

    pub fn outputs_reply(&self) -> Vec<reply::Output> {
        let first_user_output = self.outputs_of(&Owner::User).first().copied();
        self.outputs()
            .into_iter()
            .map(|o| {
                let con = self.get(o);
                reply::Output {
                    name: con.name().to_string(),
                    active: true,
                    primary: Some(o) == first_user_output,
                    rect: con.rect.to_ipc(),
                    current_workspace: self.visible_workspace(o).map(|w| self.get(w).name().to_string()),
                }
            })
            .collect()
    }

    pub fn marks_reply(&self) -> Vec<String> {
        let mut marks = Vec::new();
        let mut stack = vec![self.root];
        while let Some(c) = stack.pop() {
            let con = self.get(c);
            marks.extend(con.marks.iter().cloned());
            stack.extend(con.floating_nodes.iter().rev());
            stack.extend(con.nodes.iter().rev());
        }
        marks
    }
}
