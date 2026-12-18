//! `xdg-session-management-v1`: lets applications persist and restore their windows' placement across app restarts
//! and logins, integrated with ri3's own restart restoration (`crate::restart`).
//!
//! Sessions are stored in `$XDG_STATE_HOME/ri3/xdg-sessions.json`. For every toplevel added to an active session,
//! ri3 remembers its workspace, output, floating state and rectangle, sticky flag and app-requested fullscreen state.
//!
//! When an application restarts and calls `restore_toplevel` before its initial commit:
//! - Across a `ri3-session` hot restart, `crate::restart` matches the returning window by `(session_id, name)` first
//!   and puts it directly back into its container in the saved tree.
//! - Across an application restart or login, `Ri3::apply_session_restore` restores its saved placement onto the new
//!   container before emitting `xdg_toplevel_session_v1.restored` and sending the initial `xdg_toplevel.configure`.
//!   `recover` and `session_restore` also restore the saved workspace and output; `launch` keeps the window on the
//!   active workspace while restoring floating geometry and fullscreen state.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use ri3_tree::con::{AppFullscreen, FullscreenMode};
use ri3_tree::{ConId, Owner, Rect};
use serde::{Deserialize, Serialize};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

mod protocol {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use smithay::reexports::wayland_protocols::xdg::shell::server::*;
    use smithay::reexports::wayland_server;
    use smithay::reexports::wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_protocols::xdg::shell::server::__interfaces::*;
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/xdg-session-management-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("../../protocols/xdg-session-management-v1.xml");
}

use protocol::{
    xdg_session_manager_v1::{self, Reason, XdgSessionManagerV1},
    xdg_session_v1::{self, XdgSessionV1},
    xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
};

use crate::state::Ri3;
use crate::windows::Windows;

const MAX_NAME_LEN: usize = 4096;

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, XdgSessionManagerV1, _>(1, ManagerGlobal);
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStore {
    /// Persistent sessions by `session_id`.
    #[serde(default)]
    pub sessions: BTreeMap<String, StoredSession>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSession {
    /// Remembered toplevel placements by `name`.
    #[serde(default)]
    pub toplevels: BTreeMap<String, SavedPlacement>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPlacement {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub floating_rect: Option<Rect>,
    #[serde(default)]
    pub sticky: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

impl SessionStore {
    pub fn path() -> PathBuf {
        crate::agent::state_dir().join("xdg-sessions.json")
    }

    pub fn load(path: &Path) -> SessionStore {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(path = %path.display(), %err, "cannot read xdg sessions");
                }
                return SessionStore::default();
            }
        };
        serde_json::from_str(&text).unwrap_or_else(|err| {
            let aside = path.with_extension("json.broken");
            tracing::warn!(%err, "cannot understand xdg sessions, starting anew; the old file is {}", aside.display());
            let _ = std::fs::rename(path, aside);
            SessionStore::default()
        })
    }

    pub fn save(&self, path: &Path) {
        let write = || {
            std::fs::create_dir_all(path.parent().unwrap_or(Path::new("/")))?;
            let new = path.with_extension("json.new");
            let mut file =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
            file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
            file.write_all(b"\n")?;
            std::fs::rename(new, path)
        };
        if let Err(err) = write() {
            tracing::warn!(path = %path.display(), %err, "cannot save xdg sessions");
        }
    }
}

pub struct SessionManagement {
    store_path: PathBuf,
    store: SessionStore,
    dirty: bool,
    /// Active sessions, keyed by `XdgSessionV1` object id.
    sessions: HashMap<ObjectId, ActiveSession>,
    /// Currently active `session_id` -> `XdgSessionV1` object id.
    in_use: HashMap<String, ObjectId>,
    /// Active toplevel handles, keyed by `XdgToplevelSessionV1` object id.
    handle_to_surface: HashMap<ObjectId, ObjectId>,
    /// Live tracked toplevels, keyed by `wl_surface` object id (survives `xdg_toplevel_session_v1.destroy`).
    tracked: HashMap<ObjectId, TrackedToplevel>,
    /// Toplevels waiting for their initial commit to restore placement and emit `restored`.
    pending_restore: HashMap<ObjectId, PendingRestore>,
}

struct ActiveSession {
    resource: XdgSessionV1,
    client_id: ClientId,
    session_id: String,
    reason: Reason,
    inert: bool,
    /// Active `name` -> `wl_surface` object id (present while the toplevel is alive in this session).
    active_names: HashMap<String, ObjectId>,
}

struct TrackedToplevel {
    session_obj: ObjectId,
    session_id: String,
    name: String,
    surface: WlSurface,
    inert: bool,
}

struct PendingRestore {
    resource: XdgToplevelSessionV1,
    reason: Reason,
    placement: SavedPlacement,
}

impl SessionManagement {
    pub fn load() -> SessionManagement {
        let store_path = SessionStore::path();
        let store = SessionStore::load(&store_path);
        SessionManagement {
            store_path,
            store,
            dirty: false,
            sessions: HashMap::new(),
            in_use: HashMap::new(),
            handle_to_surface: HashMap::new(),
            tracked: HashMap::new(),
            pending_restore: HashMap::new(),
        }
    }

    pub fn save_if_dirty(&mut self) {
        if std::mem::take(&mut self.dirty) {
            self.store.save(&self.store_path);
        }
    }

    /// `(session_id, name)` of `window`, if it is tracked in an active session.
    pub fn window_session(&self, window: &Window) -> Option<(String, String)> {
        let surface = window.toplevel()?.wl_surface();
        let entry = self.tracked.get(&surface.id())?;
        (!entry.inert).then(|| (entry.session_id.clone(), entry.name.clone()))
    }

    fn make_session_inert(&mut self, session_obj: &ObjectId) {
        let Some(session) = self.sessions.get_mut(session_obj) else { return };
        if self.in_use.get(&session.session_id) == Some(session_obj) {
            self.in_use.remove(&session.session_id);
        }
        session.inert = true;
        let surfaces: Vec<ObjectId> = session.active_names.drain().map(|(_, id)| id).collect();
        for surface_id in surfaces {
            if let Some(entry) = self.tracked.remove(&surface_id) {
                self.pending_restore.remove(&entry.surface.id());
            }
        }
    }

    fn remove_session_handle(&mut self, session_obj: &ObjectId) {
        self.make_session_inert(session_obj);
        self.sessions.remove(session_obj);
    }

    fn detach_surface(&mut self, surface: &WlSurface) {
        self.pending_restore.remove(&surface.id());
        if let Some(entry) = self.tracked.remove(&surface.id())
            && let Some(session) = self.sessions.get_mut(&entry.session_obj)
            && session.active_names.get(&entry.name) == Some(&surface.id())
        {
            session.active_names.remove(&entry.name);
        }
    }
}

impl Ri3 {
    /// Applies any pending `xdg-session-management-v1` restore for `con` and emits `xdg_toplevel_session_v1.restored`
    /// right before `apply_layout()` sends the initial `xdg_toplevel.configure`.
    pub fn apply_session_restore(&mut self, con: ConId, surface: &WlSurface, from_hot_restart: bool) {
        let Some(pending) = self.session_management.pending_restore.remove(&surface.id()) else { return };
        if !from_hot_restart {
            let restore_ws = matches!(pending.reason, Reason::Recover | Reason::SessionRestore);
            let p = &pending.placement;
            self.tree.restore_session_placement(
                con,
                restore_ws.then_some(p.workspace.as_deref()).flatten(),
                restore_ws.then_some(p.output.as_deref()).flatten(),
                p.floating,
                p.floating_rect,
                p.sticky,
                p.fullscreen,
                &Owner::User,
            );
        }
        if pending.resource.is_alive() {
            pending.resource.restored();
        }
    }

    /// Snapshots the current tree placement of every managed window tracked by an active `xdg_session_v1`.
    pub fn sync_xdg_sessions(&mut self) {
        let tracked: Vec<(String, String, WlSurface)> = self
            .session_management
            .tracked
            .values()
            .filter(|h| !h.inert && h.surface.is_alive())
            .map(|h| (h.session_id.clone(), h.name.clone(), h.surface.clone()))
            .collect();
        for (session_id, name, surface) in tracked {
            let Some(placement) = self.current_placement_of(&surface) else { continue };
            if let Some(stored) = self.session_management.store.sessions.get_mut(&session_id)
                && stored.toplevels.get(&name) != Some(&placement)
            {
                stored.toplevels.insert(name, placement);
                self.session_management.dirty = true;
            }
        }
    }

    /// Records the final placement of a closing/unmapped toplevel and releases its active name slot.
    pub fn xdg_session_unmanaged(&mut self, surface: &WlSurface) {
        if let Some(entry) = self.session_management.tracked.get(&surface.id())
            && !entry.inert
            && let Some(placement) = self.current_placement_of(surface)
        {
            let (session_id, name) = (entry.session_id.clone(), entry.name.clone());
            if let Some(stored) = self.session_management.store.sessions.get_mut(&session_id)
                && stored.toplevels.get(&name) != Some(&placement)
            {
                stored.toplevels.insert(name, placement);
                self.session_management.dirty = true;
            }
        }
        self.session_management.detach_surface(surface);
        self.session_management.save_if_dirty();
    }

    fn current_placement_of(&self, surface: &WlSurface) -> Option<SavedPlacement> {
        let window = self.windows.find_by_surface(surface)?;
        let id = Windows::id_of(&window)?;
        let con = self.tree.find_window(id)?;
        let c = self.tree.get(con);
        let ws = self.tree.workspace_of(con)?;
        let workspace = (!self.tree.get(ws).is_internal()).then(|| self.tree.get(ws).name().to_string());
        let output = self.tree.output_of(con).map(|o| self.tree.get(o).name().to_string());
        let floating = self.tree.is_floating(con);
        let floating_rect = floating.then(|| self.tree.floating_con_of(con).map(|fc| self.tree.get(fc).rect)).flatten();
        let fullscreen = c.fullscreen != FullscreenMode::None && c.app_fullscreen != AppFullscreen::No;
        Some(SavedPlacement { workspace, output, floating, floating_rect, sticky: c.sticky, fullscreen })
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_NAME_LEN && !value.contains('\0')
}

fn generate_session_id(existing: &BTreeMap<String, StoredSession>) -> String {
    loop {
        let mut bytes = [0u8; 16];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = std::io::Read::read_exact(&mut f, &mut bytes);
        } else {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            bytes.copy_from_slice(&nanos.to_le_bytes());
        }
        // RFC 4122 v4 formatting.
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let id = format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3],
            bytes[4], bytes[5],
            bytes[6], bytes[7],
            bytes[8], bytes[9],
            bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        );
        if !existing.contains_key(&id) {
            return id;
        }
    }
}

pub struct ManagerGlobal;
pub struct ManagerData;
pub struct SessionData;
pub struct ToplevelSessionData;

impl GlobalDispatch2<XdgSessionManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgSessionManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, ManagerData);
    }
}

impl Dispatch2<XdgSessionManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        client: &Client,
        manager: &XdgSessionManagerV1,
        request: xdg_session_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let xdg_session_manager_v1::Request::GetSession { id, reason, session_id } = request else { return };
        let WEnum::Value(reason) = reason else {
            manager.post_error(xdg_session_manager_v1::Error::InvalidReason, "invalid session reason");
            return;
        };
        if let Some(ref sid) = session_id
            && !valid_id(sid)
        {
            manager.post_error(xdg_session_manager_v1::Error::InvalidSessionId, "invalid session_id");
            return;
        }

        let client_id = client.id();
        if let Some(ref sid) = session_id
            && let Some(holder_obj) = state.session_management.in_use.get(sid).cloned()
            && let Some(holder) = state.session_management.sessions.get(&holder_obj)
        {
            if holder.client_id == client_id {
                manager.post_error(xdg_session_manager_v1::Error::InUse, "session is already in use by this client");
                return;
            }
            let old_res = holder.resource.clone();
            state.session_management.make_session_inert(&holder_obj);
            if old_res.is_alive() {
                old_res.replaced();
            }
        }

        let session_res = data_init.init(id, SessionData);
        let obj_id = session_res.id();

        let (resolved_id, existed) = match session_id {
            Some(sid) if state.session_management.store.sessions.contains_key(&sid) => (sid, true),
            _ => {
                let new_id = generate_session_id(&state.session_management.store.sessions);
                state.session_management.store.sessions.insert(new_id.clone(), StoredSession::default());
                state.session_management.dirty = true;
                (new_id, false)
            }
        };

        state.session_management.in_use.insert(resolved_id.clone(), obj_id.clone());
        state.session_management.sessions.insert(
            obj_id,
            ActiveSession {
                resource: session_res.clone(),
                client_id,
                session_id: resolved_id.clone(),
                reason,
                inert: false,
                active_names: HashMap::new(),
            },
        );

        if existed {
            session_res.restored();
        } else {
            session_res.created(resolved_id);
        }
        state.session_management.save_if_dirty();
    }
}

impl Dispatch2<XdgSessionV1, Ri3> for SessionData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        session_res: &XdgSessionV1,
        request: xdg_session_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let obj_id = session_res.id();
        let inert = state.session_management.sessions.get(&obj_id).is_none_or(|s| s.inert);
        match request {
            xdg_session_v1::Request::Destroy => {
                state.sync_xdg_sessions();
                state.session_management.remove_session_handle(&obj_id);
                state.session_management.save_if_dirty();
            }
            xdg_session_v1::Request::Remove => {
                if !inert
                    && let Some(sid) = state.session_management.sessions.get(&obj_id).map(|s| s.session_id.clone())
                {
                    state.session_management.store.sessions.remove(&sid);
                    state.session_management.dirty = true;
                }
                state.session_management.remove_session_handle(&obj_id);
                state.session_management.save_if_dirty();
            }
            xdg_session_v1::Request::AddToplevel { id, toplevel, name } => {
                if inert {
                    let _ = data_init.init(id, ToplevelSessionData);
                    return;
                }
                if !valid_id(&name) {
                    session_res.post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }
                let Some(ts) = state
                    .xdg_shell_state
                    .toplevel_surfaces()
                    .iter()
                    .find(|t| t.xdg_toplevel() == &toplevel)
                    .cloned()
                else {
                    let _ = data_init.init(id, ToplevelSessionData);
                    return;
                };
                let surface = ts.wl_surface().clone();
                if state.session_management.tracked.contains_key(&surface.id()) {
                    session_res.post_error(xdg_session_v1::Error::AlreadyAdded, "toplevel already added to a session");
                    return;
                }
                let session_id = state.session_management.sessions[&obj_id].session_id.clone();
                let name_taken = state.session_management.sessions[&obj_id].active_names.contains_key(&name)
                    || state
                        .session_management
                        .store
                        .sessions
                        .get(&session_id)
                        .is_some_and(|s| s.toplevels.contains_key(&name));
                if name_taken {
                    session_res.post_error(xdg_session_v1::Error::NameInUse, "toplevel name already in use");
                    return;
                }
                let handle_res = data_init.init(id, ToplevelSessionData);
                let surface_id = surface.id();
                state
                    .session_management
                    .sessions
                    .get_mut(&obj_id)
                    .unwrap()
                    .active_names
                    .insert(name.clone(), surface_id.clone());
                state.session_management.handle_to_surface.insert(handle_res.id(), surface_id.clone());
                state.session_management.tracked.insert(
                    surface_id,
                    TrackedToplevel {
                        session_obj: obj_id,
                        session_id: session_id.clone(),
                        name: name.clone(),
                        surface: surface.clone(),
                        inert: false,
                    },
                );
                let placement = state.current_placement_of(&surface).unwrap_or_default();
                if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    stored.toplevels.insert(name, placement);
                    state.session_management.dirty = true;
                }
                state.session_management.save_if_dirty();
            }
            xdg_session_v1::Request::RestoreToplevel { id, toplevel, name } => {
                if inert {
                    let _ = data_init.init(id, ToplevelSessionData);
                    return;
                }
                if !valid_id(&name) {
                    session_res.post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }
                let Some(ts) = state
                    .xdg_shell_state
                    .toplevel_surfaces()
                    .iter()
                    .find(|t| t.xdg_toplevel() == &toplevel)
                    .cloned()
                else {
                    let _ = data_init.init(id, ToplevelSessionData);
                    return;
                };
                let surface = ts.wl_surface().clone();
                if state.session_management.tracked.contains_key(&surface.id()) {
                    session_res.post_error(xdg_session_v1::Error::AlreadyAdded, "toplevel already added to a session");
                    return;
                }
                let already_committed = state.windows.announced(&ts).is_some()
                    || ts.is_initial_configure_sent()
                    || state.windows.find_by_surface(&surface).and_then(|w| Windows::id_of(&w)).is_some();
                if already_committed {
                    session_res.post_error(
                        xdg_session_v1::Error::AlreadyMapped,
                        "restore_toplevel must be called before the initial commit",
                    );
                    return;
                }
                if state.session_management.sessions[&obj_id].active_names.contains_key(&name) {
                    session_res.post_error(xdg_session_v1::Error::NameInUse, "toplevel name already in use");
                    return;
                }
                let session_id = state.session_management.sessions[&obj_id].session_id.clone();
                let reason = state.session_management.sessions[&obj_id].reason;
                let existing = state
                    .session_management
                    .store
                    .sessions
                    .get(&session_id)
                    .and_then(|s| s.toplevels.get(&name))
                    .cloned();

                let handle_res = data_init.init(id, ToplevelSessionData);
                let surface_id = surface.id();
                state
                    .session_management
                    .sessions
                    .get_mut(&obj_id)
                    .unwrap()
                    .active_names
                    .insert(name.clone(), surface_id.clone());
                state.session_management.handle_to_surface.insert(handle_res.id(), surface_id.clone());
                state.session_management.tracked.insert(
                    surface_id.clone(),
                    TrackedToplevel {
                        session_obj: obj_id,
                        session_id: session_id.clone(),
                        name: name.clone(),
                        surface: surface.clone(),
                        inert: false,
                    },
                );

                if let Some(placement) = existing {
                    state.session_management.pending_restore.insert(
                        surface_id,
                        PendingRestore { resource: handle_res, reason, placement },
                    );
                } else if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    stored.toplevels.insert(name, SavedPlacement::default());
                    state.session_management.dirty = true;
                    state.session_management.save_if_dirty();
                }
            }
            xdg_session_v1::Request::RemoveToplevel { name } => {
                if inert {
                    return;
                }
                if !valid_id(&name) {
                    session_res.post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }
                let session_id = state.session_management.sessions[&obj_id].session_id.clone();
                if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id)
                    && stored.toplevels.remove(&name).is_some()
                {
                    state.session_management.dirty = true;
                }
                if let Some(surface_id) =
                    state.session_management.sessions.get_mut(&obj_id).and_then(|s| s.active_names.remove(&name))
                {
                    state.session_management.tracked.remove(&surface_id);
                    state.session_management.pending_restore.remove(&surface_id);
                }
                state.session_management.save_if_dirty();
            }
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, session_res: &XdgSessionV1) {
        let obj_id = session_res.id();
        state.sync_xdg_sessions();
        state.session_management.remove_session_handle(&obj_id);
        state.session_management.save_if_dirty();
    }
}

impl Dispatch2<XdgToplevelSessionV1, Ri3> for ToplevelSessionData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &XdgToplevelSessionV1,
        request: xdg_toplevel_session_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        let handle_id = resource.id();
        match request {
            xdg_toplevel_session_v1::Request::Destroy => {}
            xdg_toplevel_session_v1::Request::Rename { name } => {
                let Some(surface_id) = state.session_management.handle_to_surface.get(&handle_id).cloned() else {
                    return;
                };
                let Some((session_obj, session_id, old_name, inert)) = state
                    .session_management
                    .tracked
                    .get(&surface_id)
                    .map(|h| (h.session_obj.clone(), h.session_id.clone(), h.name.clone(), h.inert))
                else {
                    return;
                };
                if inert {
                    return;
                }
                let Some(session_res) = state.session_management.sessions.get(&session_obj).map(|s| s.resource.clone())
                else {
                    return;
                };
                if !valid_id(&name) {
                    session_res.post_error(xdg_session_v1::Error::InvalidName, "invalid toplevel name");
                    return;
                }
                if name == old_name {
                    return;
                }
                let name_taken = state.session_management.sessions[&session_obj].active_names.contains_key(&name)
                    || state
                        .session_management
                        .store
                        .sessions
                        .get(&session_id)
                        .is_some_and(|s| s.toplevels.contains_key(&name));
                if name_taken {
                    session_res.post_error(xdg_session_v1::Error::NameInUse, "toplevel name already in use");
                    return;
                }
                if let Some(session) = state.session_management.sessions.get_mut(&session_obj) {
                    session.active_names.remove(&old_name);
                    session.active_names.insert(name.clone(), surface_id.clone());
                }
                if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    let placement = stored.toplevels.remove(&old_name).unwrap_or_default();
                    stored.toplevels.insert(name.clone(), placement);
                    state.session_management.dirty = true;
                }
                if let Some(entry) = state.session_management.tracked.get_mut(&surface_id) {
                    entry.name = name;
                }
                state.session_management.save_if_dirty();
            }
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, resource: &XdgToplevelSessionV1) {
        // Destroying the handle does not remove the toplevel from the session; it only ends this handle.
        state.session_management.handle_to_surface.remove(&resource.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_store_round_trip() {
        let dir = std::env::temp_dir().join(format!("ri3-xdg-sessions-{}", std::process::id()));
        let path = dir.join("state/xdg-sessions.json");
        assert_eq!(SessionStore::load(&path), SessionStore::default());
        let mut store = SessionStore::default();
        store.sessions.entry("sess-1".into()).or_default().toplevels.insert(
            "main".into(),
            SavedPlacement {
                workspace: Some("2".into()),
                output: Some("HEADLESS-1".into()),
                floating: true,
                floating_rect: Some(Rect::new(100, 80, 500, 400)),
                sticky: true,
                fullscreen: false,
            },
        );
        store.save(&path);
        let loaded = SessionStore::load(&path);
        assert_eq!(loaded, store);

        std::fs::write(&path, "not valid json").unwrap();
        assert_eq!(SessionStore::load(&path), SessionStore::default());
        assert!(path.with_extension("json.broken").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
