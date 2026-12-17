//! IPC replies built from the tree: `GET_TREE`, `GET_WORKSPACES`, `GET_OUTPUTS`, `GET_MARKS`.
//! Field names and values follow i3's `dump_node`; Wayland windows also get sway's `app_id`, `pid` and
//! `shell`, and `window` is null for them (it is an X11 id).

use ri3_ipc::reply;
use serde_json::{Value, json};

use crate::con::{ConId, ConKind, Owner};
use crate::rect::Rect;
use crate::tree::Tree;

fn rect(r: Rect) -> Value {
    json!({ "x": r.x, "y": r.y, "width": r.width, "height": r.height })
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

    pub fn dump_node(&self, id: ConId) -> Value {
        let con = self.get(id);
        let user_focus = self.focused(&Owner::User);
        let output_name = match con.kind {
            ConKind::Root | ConKind::Output => None,
            _ => self.output_of(id).map(|o| self.get(o).name().to_string()),
        };
        let mut node = json!({
            "id": id.0,
            "type": con.kind.ipc_name(),
            "orientation": con.layout.orientation().ipc_name(),
            "scratchpad_state": con.scratchpad.ipc_name(),
            "percent": if con.percent == 0.0 { Value::Null } else { json!(con.percent) },
            "urgent": con.urgent,
            "marks": con.marks,
            "focused": user_focus == Some(id),
            "layout": con.layout.ipc_name(),
            "workspace_layout": con.workspace_layout.ipc_name(),
            "last_split_layout": if con.last_split_layout == crate::con::Layout::SplitV { "splitv" } else { "splith" },
            "border": con.border_style.ipc_name(),
            "current_border_width": self.effective_border_width(id),
            "rect": rect(con.rect),
            "window_rect": rect(con.window_rect),
            "geometry": rect(con.geometry),
            "name": con.window.as_ref().and_then(|w| w.title.clone()).or_else(|| con.name.clone()),
            "window_icon_padding": con.window_icon_padding,
            "window": con.window.as_ref().and_then(|w| w.x11_id),
            "window_type": con.window.as_ref().map(|w| w.window_type.clone().unwrap_or_else(|| "normal".into())),
            "nodes": con.nodes.iter().map(|&c| self.dump_node(c)).collect::<Vec<_>>(),
            "floating_nodes": con.floating_nodes.iter().map(|&c| self.dump_node(c)).collect::<Vec<_>>(),
            "focus": con.focus.iter().map(|c| c.0).collect::<Vec<_>>(),
            "fullscreen_mode": self.fullscreen_mode(id).ipc_value(),
            "sticky": con.sticky,
            "floating": con.floating.ipc_name(),
            "swallows": [],
        });
        let obj = node.as_object_mut().unwrap();
        if let Some(o) = output_name {
            obj.insert("output".into(), json!(o));
        }
        if self.draws_deco_into_frame(id) {
            let parent_rect = con.parent.map(|p| self.get(p).rect).unwrap_or_default();
            let mut simulated = con.deco_rect;
            simulated.x = con.rect.x - parent_rect.x;
            simulated.y = con.rect.y - parent_rect.y;
            obj.insert("deco_rect".into(), rect(simulated));
            obj.insert("actual_deco_rect".into(), rect(con.deco_rect));
        } else {
            obj.insert("deco_rect".into(), rect(con.deco_rect));
        }
        if let Some(f) = &con.title_format {
            obj.insert("title_format".into(), json!(f));
        }
        if con.kind == ConKind::Workspace {
            obj.insert("num".into(), json!(con.num));
            let g = con.gaps;
            obj.insert(
                "gaps".into(),
                json!({ "inner": g.inner, "top": g.top, "right": g.right, "bottom": g.bottom, "left": g.left }),
            );
        }
        if let Some(w) = &con.window {
            let mut props = serde_json::Map::new();
            for (key, value) in [
                ("class", &w.class),
                ("instance", &w.instance),
                ("window_role", &w.window_role),
                ("machine", &w.machine),
                ("title", &w.title),
            ] {
                if let Some(v) = value {
                    props.insert(key.into(), json!(v));
                }
            }
            props.insert(
                "transient_for".into(),
                w.transient_for.and_then(|t| self.find_window(t)).map_or(Value::Null, |c| json!(c.0)),
            );
            obj.insert("window_properties".into(), Value::Object(props));
            if w.x11_id.is_none() {
                obj.insert("app_id".into(), json!(w.class));
                obj.insert("shell".into(), json!("xdg_shell"));
            } else {
                obj.insert("shell".into(), json!("xwayland"));
            }
            obj.insert("pid".into(), json!(w.pid));
        }
        if let Owner::Agent(session) = &con.owner {
            obj.insert("ri3_agent_session".into(), json!(session));
        }
        node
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
