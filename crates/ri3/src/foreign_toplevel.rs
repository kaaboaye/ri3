//! The list of open windows for launchers, taskbars and window switchers (`rofi -show window`, waybar):
//! `wlr-foreign-toplevel-management-unstable-v1`, which can also focus, close and fullscreen windows, and the newer
//! read-only `ext-foreign-toplevel-list-v1`.
//!
//! What clients ask for runs as i3 commands on the window. i3 has no maximized windows, so those requests do
//! nothing; a window in the scratchpad counts as minimized. An agent session is one window here, the session
//! itself: the windows in it belong to another ri3 process.

use std::collections::HashMap;

use ri3_tree::con::FullscreenMode;
use ri3_tree::{ConId, Owner, WindowId};
use smithay::output::Output;
use smithay::reexports::wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, State, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::wayland::foreign_toplevel_list::{
    ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

pub struct ForeignToplevels {
    list: ForeignToplevelListState,
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    /// What clients were told about every window.
    toplevels: HashMap<WindowId, Toplevel>,
    generation: u64,
}

struct Toplevel {
    title: String,
    app_id: String,
    state: ToplevelState,
    /// The output its workspace is on, shown or not; none for the scratchpad.
    output: Option<Output>,
    parent: Option<WindowId>,
    list_handle: ForeignToplevelHandle,
    /// One object for every manager.
    handles: Vec<(ZwlrForeignToplevelManagerV1, ZwlrForeignToplevelHandleV1)>,
    seen: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToplevelState {
    activated: bool,
    fullscreen: bool,
    minimized: bool,
}

impl ToplevelState {
    /// The protocol's array of native-endian state numbers.
    fn to_array(self, version: u32) -> Vec<u8> {
        let states = [
            (self.minimized, State::Minimized),
            (self.activated, State::Activated),
            (self.fullscreen && version >= 2, State::Fullscreen),
        ];
        states.into_iter().filter(|(on, _)| *on).flat_map(|(_, state)| (state as u32).to_ne_bytes()).collect()
    }
}

impl ForeignToplevels {
    pub fn new(dh: &DisplayHandle) -> ForeignToplevels {
        dh.create_global::<Ri3, ZwlrForeignToplevelManagerV1, _>(3, ManagerGlobal);
        let list = ForeignToplevelListState::new_with_filter::<Ri3>(dh, |c| crate::security::may(c, crate::security::Capability::Windows));
        ForeignToplevels { list, managers: Vec::new(), toplevels: HashMap::new(), generation: 0 }
    }
}

impl Toplevel {
    fn send_output(&self, handle: &ZwlrForeignToplevelHandleV1, output: &Output, entered: bool) {
        let Some(client) = handle.client() else { return };
        for wl_output in output.client_outputs(&client) {
            if entered { handle.output_enter(&wl_output) } else { handle.output_leave(&wl_output) }
        }
    }
}

impl Ri3 {
    /// The window an `ext-foreign-toplevel-list` handle stands for.
    pub fn window_of_list_handle(&self, handle: &ForeignToplevelHandle) -> Option<WindowId> {
        let id = handle.identifier();
        self.foreign_toplevels.toplevels.iter().find(|(_, t)| t.list_handle.identifier() == id).map(|(&w, _)| w)
    }

    /// Fast path when only focus changed: updates the `activated` flag of affected handles without walking the tree.
    pub fn update_foreign_toplevel_focus(&mut self) {
        let focused = self.tree.focused(&Owner::User).and_then(|con| self.user_window(con));
        for (&id, toplevel) in &mut self.foreign_toplevels.toplevels {
            let activated = focused == Some(id);
            if toplevel.state.activated != activated {
                toplevel.state.activated = activated;
                for (_, handle) in &toplevel.handles {
                    handle.state(toplevel.state.to_array(handle.version()));
                    handle.done();
                }
            }
        }
    }

    /// Tells clients what changed about the windows since the last call. Called whenever the tree changed.
    pub fn update_foreign_toplevels(&mut self) {
        let focused = self.tree.focused(&Owner::User);
        self.foreign_toplevels.generation = self.foreign_toplevels.generation.wrapping_add(1);
        let stamp = self.foreign_toplevels.generation;
        let mut open_count = 0usize;
        for con in self.tree.all_windows() {
            let Some(id) = self.user_window(con) else { continue };
            open_count += 1;
            let c = self.tree.get(con);
            let window = c.window.as_ref().expect("a window container");
            let title = window.title.as_deref().unwrap_or("");
            let app_id = window.class.as_deref().or(window.instance.as_deref()).unwrap_or("");
            let output = self.output_of_con(con);
            let state = ToplevelState {
                activated: focused == Some(con),
                fullscreen: c.fullscreen != FullscreenMode::None,
                minimized: output.is_none(),
            };
            let parent = window.transient_for;
            let Some(toplevel) = self.foreign_toplevels.toplevels.get_mut(&id) else {
                let list_handle = self.foreign_toplevels.list.new_toplevel::<Ri3>(title, app_id);
                let (title, app_id) = (title.to_string(), app_id.to_string());
                let toplevel =
                    Toplevel { title, app_id, state, output, parent, list_handle, handles: Vec::new(), seen: stamp };
                self.foreign_toplevels.toplevels.insert(id, toplevel);
                for manager in self.foreign_toplevels.managers.clone() {
                    self.announce_toplevel(&manager, id);
                    self.describe_toplevel(&manager, id);
                }
                continue;
            };
            toplevel.seen = stamp;

            let mut changed = false;
            if toplevel.title != title || toplevel.app_id != app_id {
                for (_, handle) in &toplevel.handles {
                    handle.title(title.to_string());
                    handle.app_id(app_id.to_string());
                }
                toplevel.list_handle.send_title(title);
                toplevel.list_handle.send_app_id(app_id);
                toplevel.list_handle.send_done();
                (toplevel.title, toplevel.app_id) = (title.to_string(), app_id.to_string());
                changed = true;
            }
            if toplevel.state != state {
                for (_, handle) in &toplevel.handles {
                    handle.state(state.to_array(handle.version()));
                }
                toplevel.state = state;
                changed = true;
            }
            if toplevel.output != output {
                for (_, handle) in &toplevel.handles {
                    if let Some(old) = &toplevel.output {
                        toplevel.send_output(handle, old, false);
                    }
                    if let Some(new) = &output {
                        toplevel.send_output(handle, new, true);
                    }
                }
                toplevel.output = output;
                changed = true;
            }
            if changed {
                for (_, handle) in &toplevel.handles {
                    handle.done();
                }
            }
        }

        let toplevels = &mut self.foreign_toplevels;
        if open_count < toplevels.toplevels.len() {
            for (_, closed) in toplevels.toplevels.extract_if(|_, t| t.seen != stamp) {
                for (_, handle) in &closed.handles {
                    handle.closed();
                }
                toplevels.list.remove_toplevel(&closed.list_handle);
            }
        }
    }

    /// The id of the window in `con`, if it is the user's (excluding dock panels).
    fn user_window(&self, con: ConId) -> Option<WindowId> {
        let c = self.tree.get(con);
        c.window.as_ref().and_then(|w| w.id).filter(|_| c.owner == Owner::User && !self.tree.is_dock(con))
    }

    /// Creates the object for a window for one client.
    fn announce_toplevel(&mut self, manager: &ZwlrForeignToplevelManagerV1, id: WindowId) {
        let Some(toplevel) = self.foreign_toplevels.toplevels.get_mut(&id) else { return };
        let Some(client) = manager.client() else { return };
        let handle = client.create_resource::<ZwlrForeignToplevelHandleV1, _, Ri3>(
            &self.display_handle,
            manager.version(),
            HandleData(id),
        );
        if let Ok(handle) = handle {
            manager.toplevel(&handle);
            toplevel.handles.push((manager.clone(), handle));
        }
    }

    /// Sends one client everything about a window.
    fn describe_toplevel(&self, manager: &ZwlrForeignToplevelManagerV1, id: WindowId) {
        let handle_of = |id: &WindowId| {
            let handles = &self.foreign_toplevels.toplevels.get(id)?.handles;
            handles.iter().find(|(m, _)| m == manager).map(|(_, handle)| handle)
        };
        let (Some(toplevel), Some(handle)) = (self.foreign_toplevels.toplevels.get(&id), handle_of(&id)) else { return };
        handle.title(toplevel.title.clone());
        handle.app_id(toplevel.app_id.clone());
        if let Some(output) = &toplevel.output {
            toplevel.send_output(handle, output, true);
        }
        handle.state(toplevel.state.to_array(handle.version()));
        if handle.version() >= 3
            && let Some(parent) = toplevel.parent.as_ref().and_then(handle_of)
        {
            handle.parent(Some(parent));
        }
        handle.done();
    }

    /// The user's windows, most recently used first.
    fn windows_by_last_use(&self) -> Vec<WindowId> {
        let mut windows = Vec::new();
        let mut stack = vec![self.tree.root];
        while let Some(con) = stack.pop() {
            windows.extend(self.user_window(con));
            stack.extend(self.tree.get(con).focus.iter().rev());
        }
        windows
    }

    /// A client learned about an output: tells it which windows are there.
    pub fn foreign_toplevels_output_bound(&self, output: &Output, wl_output: &WlOutput) {
        for toplevel in self.foreign_toplevels.toplevels.values().filter(|t| t.output.as_ref() == Some(output)) {
            for (_, handle) in &toplevel.handles {
                if handle.client().is_some_and(|c| Some(c.id()) == wl_output.client().map(|c| c.id())) {
                    handle.output_enter(wl_output);
                    handle.done();
                }
            }
        }
    }
}

impl ForeignToplevelListHandler for Ri3 {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevels.list
    }
}

pub struct ManagerGlobal;
pub struct ManagerData;
/// The window a handle stands for.
pub struct HandleData(WindowId);

impl GlobalDispatch2<ZwlrForeignToplevelManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let manager = data_init.init(resource, ManagerData);
        state.foreign_toplevels.managers.push(manager.clone());
        // Switchers list windows in the order they are announced.
        let windows = state.windows_by_last_use();
        for &id in &windows {
            state.announce_toplevel(&manager, id);
        }
        for id in windows {
            state.describe_toplevel(&manager, id);
        }
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Windows)
    }
}

impl Dispatch2<ZwlrForeignToplevelManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.foreign_toplevels.managers.retain(|m| m != manager);
            manager.finished();
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, manager: &ZwlrForeignToplevelManagerV1) {
        state.foreign_toplevels.managers.retain(|m| m != manager);
    }
}

impl Dispatch2<ZwlrForeignToplevelHandleV1, Ri3> for HandleData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        // The window may be gone already.
        let Some(con) = state.tree.find_window(self.0) else { return };
        let command = match request {
            // Also gets windows out of the scratchpad.
            Request::Activate { .. } | Request::UnsetMinimized => "focus",
            Request::Close => "kill",
            Request::SetFullscreen { output } => {
                return state.fullscreen_request(con, true, output.as_ref().and_then(Output::from_resource).as_ref());
            }
            Request::UnsetFullscreen => return state.fullscreen_request(con, false, None),
            Request::SetMinimized => "move scratchpad",
            _ => return,
        };
        state.run_on_con(con, command);
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, handle: &ZwlrForeignToplevelHandleV1) {
        if let Some(toplevel) = state.foreign_toplevels.toplevels.get_mut(&self.0) {
            toplevel.handles.retain(|(_, h)| h != handle);
        }
    }
}
