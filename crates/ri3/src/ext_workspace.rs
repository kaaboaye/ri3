//! `ext-workspace-v1`: workspaces for other bars, docks and pagers (waybar's `ext/workspaces`, …), as i3 has them.
//!
//! Every output of the user is a group; its workspaces are in it, in i3's order (their coordinates count them), with
//! their names. A workspace is active while its output shows it, urgent while a window on it is. What clients may ask
//! for is what i3 can do:
//! - activate: shows the workspace on its output, like clicking it in i3bar;
//! - assign: moves it to another output (`move workspace to output`);
//! - create (on a group): `workspace NAME` on that output, which shows it, as an empty i3 workspace exists only while
//!   it is shown.
//!
//! i3 cannot hide a workspace without showing another one, nor remove one that has windows: those are not offered.
//! Requests wait for `commit` and then run in order, as commands of the user.
//!
//! The id of a workspace is its name when it first appeared to the client, so it stays when the workspace is renamed.

use ri3_tree::{ConId, Owner};
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::workspace::v1::server::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1, State, WorkspaceCapabilities},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

#[derive(Default)]
pub struct ExtWorkspaces {
    managers: Vec<Manager>,
}

struct Manager {
    resource: ExtWorkspaceManagerV1,
    groups: Vec<Group>,
    workspaces: Vec<Workspace>,
    /// What the client asked for since its last commit.
    pending: Vec<Action>,
}

struct Group {
    output: String,
    resource: ExtWorkspaceGroupHandleV1,
    /// The client's `wl_output`s it was told about.
    entered: Vec<WlOutput>,
}

struct Workspace {
    con: ConId,
    resource: ExtWorkspaceHandleV1,
    /// What the client was told.
    name: String,
    coordinates: u32,
    state: State,
    group: Option<String>,
    /// The client destroyed its handle: it hears no more of this workspace.
    dropped: bool,
}

#[derive(Debug, Clone)]
enum Action {
    Activate(ConId),
    Assign(ConId, String),
    Create(String, String),
}

/// What the tree says about one workspace.
struct Now {
    con: ConId,
    name: String,
    output: String,
    coordinates: u32,
    state: State,
}

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, ExtWorkspaceManagerV1, _>(1, ManagerGlobal);
}

/// A string as the command language reads it.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Ri3 {
    fn workspaces_now(&self) -> (Vec<(String, Output)>, Vec<Now>) {
        let tree = &self.tree;
        let outputs: Vec<(String, Output)> = tree
            .outputs_of(&Owner::User)
            .into_iter()
            .filter_map(|o| {
                let name = tree.get(o).name().to_string();
                let output = self.space.outputs().find(|out| out.name() == name)?.clone();
                Some((name, output))
            })
            .collect();
        let mut now = Vec::new();
        for o in tree.outputs_of(&Owner::User) {
            let output = tree.get(o).name().to_string();
            for (i, &ws) in tree.get(tree.output_content(o)).nodes.iter().enumerate() {
                let c = tree.get(ws);
                if c.is_internal() {
                    continue;
                }
                let mut state = State::empty();
                state.set(State::Active, tree.is_visible_workspace(ws));
                state.set(State::Urgent, c.urgent);
                now.push(Now { con: ws, name: c.name().to_string(), output: output.clone(), coordinates: i as u32, state });
            }
        }
        (outputs, now)
    }

    /// Tells every client what changed about the workspaces. Runs after every change of the tree.
    pub fn update_ext_workspaces(&mut self) {
        if self.ext_workspaces.managers.is_empty() {
            return;
        }
        let (outputs, now) = self.workspaces_now();
        let dh = self.display_handle.clone();
        for manager in &mut self.ext_workspaces.managers {
            manager.update(&dh, &outputs, &now);
        }
    }

    fn run_workspace_actions(&mut self, actions: Vec<Action>) {
        for action in actions {
            let command = match action {
                Action::Activate(ws) if self.tree.exists(ws) => format!("[con_id={}] focus workspace", ws.0),
                Action::Assign(ws, output) if self.tree.exists(ws) => {
                    format!("[con_id={}] move workspace to output {}", ws.0, quoted(&output))
                }
                Action::Create(output, name) => format!("focus output {}; workspace {}", quoted(&output), quoted(&name)),
                _ => continue,
            };
            self.run_user_command(&command);
        }
    }
}

impl Manager {
    fn group(&self, output: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.output == output)
    }

    /// Brings the client in line with `now`; says `done` if anything changed.
    fn update(&mut self, dh: &DisplayHandle, outputs: &[(String, Output)], now: &[Now]) {
        let Some(client) = self.resource.client() else { return };
        let mut changed = false;
        // New groups, and outputs the client bound since.
        for (name, output) in outputs {
            if self.group(name).is_none() {
                let Ok(resource) = client.create_resource::<ExtWorkspaceGroupHandleV1, _, Ri3>(dh, 1, GroupData {
                    manager: self.resource.clone(),
                    output: name.clone(),
                }) else {
                    continue;
                };
                self.resource.workspace_group(&resource);
                resource.capabilities(GroupCapabilities::CreateWorkspace);
                self.groups.push(Group { output: name.clone(), resource, entered: Vec::new() });
                changed = true;
            }
            let group = self.groups.iter_mut().find(|g| g.output == *name).expect("just made");
            for wl_output in output.client_outputs(&client) {
                if !group.entered.contains(&wl_output) {
                    group.resource.output_enter(&wl_output);
                    group.entered.push(wl_output);
                    changed = true;
                }
            }
            group.entered.retain(|o| o.is_alive());
        }
        // Workspaces: new ones, changes, and ones that are gone.
        for ws in now {
            let known = self.workspaces.iter().position(|w| w.con == ws.con);
            let index = match known {
                Some(i) => i,
                None => {
                    let Ok(resource) = client.create_resource::<ExtWorkspaceHandleV1, _, Ri3>(dh, 1, WorkspaceData {
                        manager: self.resource.clone(),
                        con: ws.con,
                    }) else {
                        continue;
                    };
                    self.resource.workspace(&resource);
                    resource.id(ws.name.clone());
                    resource.name(ws.name.clone());
                    resource.coordinates(ws.coordinates.to_ne_bytes().to_vec());
                    resource.state(ws.state);
                    resource.capabilities(WorkspaceCapabilities::Activate | WorkspaceCapabilities::Assign);
                    let state = ws.state;
                    self.workspaces.push(Workspace {
                        con: ws.con,
                        resource,
                        name: ws.name.clone(),
                        coordinates: ws.coordinates,
                        state,
                        group: None,
                        dropped: false,
                    });
                    changed = true;
                    self.workspaces.len() - 1
                }
            };
            let told = &mut self.workspaces[index];
            if told.dropped {
                continue;
            }
            if told.name != ws.name {
                told.resource.name(ws.name.clone());
                told.name = ws.name.clone();
                changed = true;
            }
            if told.coordinates != ws.coordinates {
                told.resource.coordinates(ws.coordinates.to_ne_bytes().to_vec());
                told.coordinates = ws.coordinates;
                changed = true;
            }
            if told.state != ws.state {
                told.resource.state(ws.state);
                told.state = ws.state;
                changed = true;
            }
            if told.group.as_deref() != Some(ws.output.as_str()) {
                let groups = &self.groups;
                let group = |name: &str| groups.iter().find(|g| g.output == name);
                if let Some(old) = told.group.as_deref().and_then(group) {
                    old.resource.workspace_leave(&told.resource);
                }
                if let Some(new) = group(&ws.output) {
                    new.resource.workspace_enter(&told.resource);
                }
                told.group = Some(ws.output.clone());
                changed = true;
            }
        }
        let gone: Vec<Workspace> = self.workspaces.extract_if(.., |w| !now.iter().any(|n| n.con == w.con)).collect();
        for ws in gone.into_iter().filter(|w| !w.dropped) {
            if let Some(group) = ws.group.as_deref().and_then(|g| self.group(g)) {
                group.resource.workspace_leave(&ws.resource);
            }
            ws.resource.removed();
            changed = true;
        }
        let gone: Vec<Group> = self.groups.extract_if(.., |g| !outputs.iter().any(|(name, _)| *name == g.output)).collect();
        for group in gone {
            for wl_output in group.entered.iter().filter(|o| o.is_alive()) {
                group.resource.output_leave(wl_output);
            }
            group.resource.removed();
            changed = true;
        }
        if changed {
            self.resource.done();
        }
    }
}

pub struct ManagerGlobal;
pub struct ManagerData;
pub struct GroupData {
    manager: ExtWorkspaceManagerV1,
    output: String,
}
pub struct WorkspaceData {
    manager: ExtWorkspaceManagerV1,
    con: ConId,
}

impl GlobalDispatch2<ExtWorkspaceManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        state: &mut Ri3,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let resource = data_init.init(resource, ManagerData);
        let mut manager = Manager { resource, groups: Vec::new(), workspaces: Vec::new(), pending: Vec::new() };
        let (outputs, now) = state.workspaces_now();
        manager.update(dh, &outputs, &now);
        state.ext_workspaces.managers.push(manager);
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Windows)
    }
}

impl Ri3 {
    fn workspace_manager(&mut self, resource: &ExtWorkspaceManagerV1) -> Option<&mut Manager> {
        self.ext_workspaces.managers.iter_mut().find(|m| m.resource == *resource)
    }
}

impl Dispatch2<ExtWorkspaceManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let actions = state.workspace_manager(resource).map(|m| std::mem::take(&mut m.pending)).unwrap_or_default();
                state.run_workspace_actions(actions);
            }
            ext_workspace_manager_v1::Request::Stop => {
                state.ext_workspaces.managers.retain(|m| m.resource != *resource);
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, resource: &ExtWorkspaceManagerV1) {
        state.ext_workspaces.managers.retain(|m| m.resource != *resource);
    }
}

impl Dispatch2<ExtWorkspaceGroupHandleV1, Ri3> for GroupData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _resource: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let ext_workspace_group_handle_v1::Request::CreateWorkspace { workspace } = request
            && let Some(manager) = state.workspace_manager(&self.manager)
        {
            manager.pending.push(Action::Create(self.output.clone(), workspace));
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, resource: &ExtWorkspaceGroupHandleV1) {
        if let Some(manager) = state.workspace_manager(&self.manager) {
            manager.groups.retain(|g| g.resource != *resource);
        }
    }
}

impl Dispatch2<ExtWorkspaceHandleV1, Ri3> for WorkspaceData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _resource: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        let action = match request {
            ext_workspace_handle_v1::Request::Activate => Action::Activate(self.con),
            ext_workspace_handle_v1::Request::Assign { workspace_group } => {
                let Some(group) = workspace_group.data::<GroupData>() else { return };
                Action::Assign(self.con, group.output.clone())
            }
            // Not offered: i3 cannot.
            _ => return,
        };
        if let Some(manager) = state.workspace_manager(&self.manager) {
            manager.pending.push(action);
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, resource: &ExtWorkspaceHandleV1) {
        if let Some(manager) = state.workspace_manager(&self.manager)
            && let Some(ws) = manager.workspaces.iter_mut().find(|w| w.resource == *resource)
        {
            ws.dropped = true;
        }
    }
}
