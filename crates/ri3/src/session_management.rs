//! `xdg-session-management-v1`: lets applications persist and restore their windows' placement across app restarts
//! and logins.
//!
//! Sessions are stored in `$XDG_STATE_HOME/ri3/xdg-sessions.json` (disabled in agent sessions; in-memory only when
//! running nested so another ri3 instance never overwrites the main desktop's file). For every toplevel added to an
//! active session, ri3 remembers its workspace, output, floating state and rectangle, sticky flag and app-requested
//! fullscreen state.
//!
//! When an application restarts and calls `restore_toplevel` before its initial commit, `Ri3::apply_session_restore`
//! restores its saved placement onto the new container before emitting `xdg_toplevel_session_v1.restored` and sending
//! the initial `xdg_toplevel.configure`. `recover` and `session_restore` also restore the saved workspace (and create
//! it on the saved output if it does not exist yet); `launch` keeps the window on the active workspace while restoring
//! floating geometry and fullscreen state. Across a `ri3-session` hot restart, live windows are kept in place by
//! `crate::restart` and `xdg_session_v1` receives `replaced` so apps can re-establish their session on the successor.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ri3_tree::con::{AppFullscreen, FullscreenMode};
use ri3_tree::{ConId, Owner, Rect, WindowId};
use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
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
/// Maximum number of persistent sessions kept in `xdg-sessions.json` (oldest unused evicted LRU).
const MAX_SESSIONS: usize = 256;
/// Maximum number of remembered toplevels per session (oldest unused evicted LRU).
const MAX_TOPLEVELS_PER_SESSION: usize = 128;
/// Debounce interval before writing dirty session state to disk.
const SAVE_DELAY: Duration = Duration::from_millis(500);

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
    /// Monotonic recency counter for LRU eviction.
    #[serde(default)]
    pub last_used: u64,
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
    /// Monotonic recency counter for LRU eviction within a session.
    #[serde(default)]
    pub last_used: u64,
}

impl SavedPlacement {
    fn same_layout(&self, other: &Self) -> bool {
        self.workspace == other.workspace
            && self.output == other.output
            && self.floating == other.floating
            && self.floating_rect == other.floating_rect
            && self.sticky == other.sticky
            && self.fullscreen == other.fullscreen
    }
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
        let write = || -> std::io::Result<()> {
            let dir = path.parent().unwrap_or(Path::new("/"));
            std::fs::create_dir_all(dir)?;
            let pid = std::process::id();
            let base = path.file_name().and_then(|n| n.to_str()).unwrap_or("xdg-sessions.json");
            let (tmp, mut file) = loop {
                let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let tmp = dir.join(format!("{base}.{pid}.{seq}.tmp"));
                match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp) {
                    Ok(f) => break (tmp, f),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(err),
                }
            };
            let result = (|| -> std::io::Result<()> {
                let body = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
                file.write_all(body.as_bytes())?;
                file.write_all(b"\n")?;
                drop(file);
                std::fs::rename(&tmp, path)
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            result
        };
        if let Err(err) = write() {
            tracing::warn!(path = %path.display(), %err, "cannot save xdg sessions");
        }
    }

    fn max_clock(&self) -> u64 {
        self.sessions
            .values()
            .flat_map(|s| std::iter::once(s.last_used).chain(s.toplevels.values().map(|t| t.last_used)))
            .max()
            .unwrap_or(0)
    }

    /// Evicts oldest sessions until at most `max` remain, preferring sessions not in `is_active`.
    /// Returns the evicted session ids.
    fn evict_sessions(&mut self, max: usize, mut is_active: impl FnMut(&str) -> bool) -> Vec<String> {
        let mut evicted = Vec::new();
        while self.sessions.len() > max {
            let victim = self
                .sessions
                .iter()
                .filter(|(id, _)| !is_active(id))
                .min_by_key(|(_, s)| s.last_used)
                .or_else(|| self.sessions.iter().min_by_key(|(_, s)| s.last_used))
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else { break };
            self.sessions.remove(&victim);
            evicted.push(victim);
        }
        evicted
    }

    /// Evicts oldest toplevels within `session_id` until at most `max` remain, preferring inactive names.
    fn evict_toplevels(&mut self, session_id: &str, max: usize, mut is_active: impl FnMut(&str) -> bool) {
        let Some(stored) = self.sessions.get_mut(session_id) else { return };
        while stored.toplevels.len() > max {
            let victim = stored
                .toplevels
                .iter()
                .filter(|(name, _)| !is_active(name))
                .min_by_key(|(_, p)| p.last_used)
                .or_else(|| stored.toplevels.iter().min_by_key(|(_, p)| p.last_used))
                .map(|(name, _)| name.clone());
            let Some(victim) = victim else { break };
            stored.toplevels.remove(&victim);
        }
    }
}

pub struct SessionManagement {
    store_path: Option<PathBuf>,
    store: SessionStore,
    clock: u64,
    dirty: bool,
    save_scheduled: bool,
    /// Active sessions, keyed by `XdgSessionV1` object id.
    sessions: HashMap<ObjectId, ActiveSession>,
    /// Currently active `session_id` -> `XdgSessionV1` object id.
    in_use: HashMap<String, ObjectId>,
    /// Active toplevel handles, keyed by `XdgToplevelSessionV1` object id.
    handle_to_surface: HashMap<ObjectId, ObjectId>,
    /// Live tracked toplevels, keyed by `wl_surface` object id (survives `xdg_toplevel_session_v1.destroy` and unmap).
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
    /// Active `name` -> `wl_surface` object id (present until `remove_toplevel` or `xdg_toplevel` destruction).
    active_names: HashMap<String, ObjectId>,
}

/// Cheap primitive key compared on every layout change before allocating workspace/output names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlacementKey {
    workspace: ConId,
    output: Option<ConId>,
    floating: bool,
    floating_rect: Option<Rect>,
    sticky: bool,
    fullscreen: bool,
}

struct TrackedToplevel {
    session_obj: ObjectId,
    session_id: String,
    name: String,
    surface: WlSurface,
    window_id: Option<WindowId>,
    last_key: Option<PlacementKey>,
    inert: bool,
}

struct PendingRestore {
    resource: XdgToplevelSessionV1,
    reason: Reason,
    placement: SavedPlacement,
}

impl SessionManagement {
    pub fn load(store_path: Option<PathBuf>) -> SessionManagement {
        let mut store = store_path.as_deref().map(SessionStore::load).unwrap_or_default();
        let clock = store.max_clock();
        let evicted = store.evict_sessions(MAX_SESSIONS, |_| false);
        let dirty = !evicted.is_empty();
        SessionManagement {
            store_path,
            store,
            clock,
            dirty,
            save_scheduled: false,
            sessions: HashMap::new(),
            in_use: HashMap::new(),
            handle_to_surface: HashMap::new(),
            tracked: HashMap::new(),
            pending_restore: HashMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.saturating_add(1);
        self.clock
    }

    pub fn save_if_dirty(&mut self) {
        if std::mem::take(&mut self.dirty)
            && let Some(path) = &self.store_path
        {
            self.store.save(path);
        }
    }

    fn enforce_session_limit(&mut self) {
        let in_use = &self.in_use;
        let evicted = self.store.evict_sessions(MAX_SESSIONS, |id| in_use.contains_key(id));
        for sid in evicted {
            if let Some(holder_obj) = self.in_use.get(&sid).cloned() {
                let res = self.sessions.get(&holder_obj).map(|s| s.resource.clone());
                self.make_session_inert(&holder_obj);
                if let Some(res) = res
                    && res.is_alive()
                {
                    res.replaced();
                }
            }
        }
    }

    fn enforce_toplevel_limit(&mut self, session_obj: &ObjectId, session_id: &str) {
        let active = self.sessions.get(session_obj).map(|s| &s.active_names);
        self.store.evict_toplevels(session_id, MAX_TOPLEVELS_PER_SESSION, |name| {
            active.is_some_and(|a| a.contains_key(name))
        });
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
    /// Schedules a debounced write of `xdg-sessions.json` if dirty.
    pub fn schedule_session_save(&mut self) {
        if !self.session_management.dirty || self.session_management.store_path.is_none() {
            return;
        }
        if std::mem::replace(&mut self.session_management.save_scheduled, true) {
            return;
        }
        let scheduled = self.loop_handle.insert_source(Timer::from_duration(SAVE_DELAY), |_, _, state| {
            state.session_management.save_scheduled = false;
            state.session_management.save_if_dirty();
            TimeoutAction::Drop
        });
        if scheduled.is_err() {
            self.session_management.save_scheduled = false;
            self.session_management.save_if_dirty();
        }
    }

    /// Applies any pending `xdg-session-management-v1` restore for `con` and emits `xdg_toplevel_session_v1.restored`
    /// right before `apply_layout()` sends the initial `xdg_toplevel.configure`.
    pub fn apply_session_restore(&mut self, con: ConId, surface: &WlSurface, id: WindowId) {
        if let Some(entry) = self.session_management.tracked.get_mut(&surface.id()) {
            entry.window_id = Some(id);
            entry.last_key = None;
        }
        let Some(pending) = self.session_management.pending_restore.remove(&surface.id()) else { return };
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
        if pending.resource.is_alive() {
            pending.resource.restored();
        }
    }

    /// Snapshots the current tree placement of tracked windows whose layout state changed.
    pub fn sync_xdg_sessions(&mut self) {
        if self.session_management.tracked.is_empty() {
            return;
        }
        let mut updates = Vec::new();
        for (surface_id, entry) in &mut self.session_management.tracked {
            if entry.inert || !entry.surface.is_alive() {
                continue;
            }
            let Some(id) = entry.window_id.or_else(|| {
                let id = self.windows.find_by_surface(&entry.surface).and_then(|w| Windows::id_of(&w));
                entry.window_id = id;
                id
            }) else {
                continue;
            };
            let Some(con) = self.tree.find_window(id) else { continue };
            let Some(key) = placement_key(&self.tree, con) else { continue };
            if entry.last_key == Some(key) {
                continue;
            }
            entry.last_key = Some(key);
            let placement = placement_from_key(&self.tree, key);
            updates.push((entry.session_obj.clone(), entry.session_id.clone(), entry.name.clone(), placement));
            let _ = surface_id;
        }
        if updates.is_empty() {
            return;
        }
        for (session_obj, session_id, name, mut placement) in updates {
            let tick = self.session_management.next_tick();
            placement.last_used = tick;
            let mut changed = false;
            if let Some(stored) = self.session_management.store.sessions.get_mut(&session_id) {
                if !stored.toplevels.get(&name).is_some_and(|old| old.same_layout(&placement)) {
                    stored.toplevels.insert(name, placement);
                    stored.last_used = tick;
                    changed = true;
                }
            }
            if changed {
                self.session_management.enforce_toplevel_limit(&session_obj, &session_id);
                self.session_management.dirty = true;
            }
        }
        self.schedule_session_save();
    }

    /// Snapshots the placement of a toplevel leaving the tree (e.g. hidden via null buffer commit) without
    /// detaching it from its session, so showing it again later keeps tracking and `rename` working.
    pub fn xdg_session_snapshot(&mut self, surface: &WlSurface) {
        let Some((session_obj, session_id, name)) = self
            .session_management
            .tracked
            .get(&surface.id())
            .filter(|e| !e.inert)
            .map(|e| (e.session_obj.clone(), e.session_id.clone(), e.name.clone()))
        else {
            return;
        };
        if let Some(mut placement) = self.current_placement_of(surface) {
            let tick = self.session_management.next_tick();
            placement.last_used = tick;
            if let Some(stored) = self.session_management.store.sessions.get_mut(&session_id)
                && !stored.toplevels.get(&name).is_some_and(|old| old.same_layout(&placement))
            {
                stored.toplevels.insert(name, placement);
                stored.last_used = tick;
                self.session_management.enforce_toplevel_limit(&session_obj, &session_id);
                self.session_management.dirty = true;
                self.schedule_session_save();
            }
        }
        if let Some(entry) = self.session_management.tracked.get_mut(&surface.id()) {
            entry.window_id = None;
            entry.last_key = None;
        }
    }

    /// Records the final placement of a destroyed `xdg_toplevel` and releases its active name slot.
    pub fn xdg_session_destroyed(&mut self, surface: &WlSurface) {
        self.xdg_session_snapshot(surface);
        self.session_management.detach_surface(surface);
    }

    fn current_placement_of(&self, surface: &WlSurface) -> Option<SavedPlacement> {
        let window = self.windows.find_by_surface(surface)?;
        let id = Windows::id_of(&window)?;
        let con = self.tree.find_window(id)?;
        let key = placement_key(&self.tree, con)?;
        Some(placement_from_key(&self.tree, key))
    }
}

fn placement_key(tree: &ri3_tree::Tree, con: ConId) -> Option<PlacementKey> {
    let c = tree.get(con);
    let workspace = tree.workspace_of(con)?;
    let output = tree.output_of(con);
    let floating = tree.is_floating(con);
    let floating_rect = floating.then(|| tree.floating_con_of(con).map(|fc| tree.get(fc).rect)).flatten();
    let fullscreen = c.fullscreen != FullscreenMode::None && c.app_fullscreen != AppFullscreen::No;
    Some(PlacementKey { workspace, output, floating, floating_rect, sticky: c.sticky, fullscreen })
}

fn placement_from_key(tree: &ri3_tree::Tree, key: PlacementKey) -> SavedPlacement {
    let workspace = (!tree.get(key.workspace).is_internal()).then(|| tree.get(key.workspace).name().to_string());
    let output = key.output.map(|o| tree.get(o).name().to_string());
    SavedPlacement {
        workspace,
        output,
        floating: key.floating,
        floating_rect: key.floating_rect,
        sticky: key.sticky,
        fullscreen: key.fullscreen,
        last_used: 0,
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_NAME_LEN && !value.contains('\0')
}

fn fill_random(buf: &mut [u8]) {
    let mut filled = 0;
    while filled < buf.len() {
        match rustix::rand::getrandom(&mut buf[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(n) if n > 0 => filled += n,
            Ok(_) | Err(rustix::io::Errno::INTR) => continue,
            Err(err) => panic!("getrandom failed: {err}"),
        }
    }
}

fn generate_session_id(existing: &BTreeMap<String, StoredSession>) -> String {
    loop {
        let mut bytes = [0u8; 16];
        fill_random(&mut bytes);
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

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::SessionManagement)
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
        let tick = state.session_management.next_tick();

        let (resolved_id, existed) = match session_id {
            Some(sid) if state.session_management.store.sessions.contains_key(&sid) => {
                if let Some(stored) = state.session_management.store.sessions.get_mut(&sid) {
                    stored.last_used = tick;
                }
                (sid, true)
            }
            _ => {
                let new_id = generate_session_id(&state.session_management.store.sessions);
                state
                    .session_management
                    .store
                    .sessions
                    .insert(new_id.clone(), StoredSession { toplevels: BTreeMap::new(), last_used: tick });
                state.session_management.enforce_session_limit();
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
        state.schedule_session_save();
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
                state.schedule_session_save();
            }
            xdg_session_v1::Request::Remove => {
                if !inert
                    && let Some(sid) = state.session_management.sessions.get(&obj_id).map(|s| s.session_id.clone())
                {
                    state.session_management.store.sessions.remove(&sid);
                    state.session_management.dirty = true;
                }
                state.session_management.remove_session_handle(&obj_id);
                state.schedule_session_save();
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
                let window_id = state.windows.find_by_surface(&surface).and_then(|w| Windows::id_of(&w));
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
                        session_obj: obj_id.clone(),
                        session_id: session_id.clone(),
                        name: name.clone(),
                        surface: surface.clone(),
                        window_id,
                        last_key: None,
                        inert: false,
                    },
                );
                let tick = state.session_management.next_tick();
                let mut placement = state.current_placement_of(&surface).unwrap_or_default();
                placement.last_used = tick;
                if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    stored.toplevels.insert(name, placement);
                    stored.last_used = tick;
                    state.session_management.enforce_toplevel_limit(&obj_id, &session_id);
                    state.session_management.dirty = true;
                }
                state.schedule_session_save();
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
                let tick = state.session_management.next_tick();
                let existing = state
                    .session_management
                    .store
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|s| {
                        s.last_used = tick;
                        s.toplevels.get_mut(&name).map(|p| {
                            p.last_used = tick;
                            p.clone()
                        })
                    });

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
                        session_obj: obj_id.clone(),
                        session_id: session_id.clone(),
                        name: name.clone(),
                        surface: surface.clone(),
                        window_id: None,
                        last_key: None,
                        inert: false,
                    },
                );

                if let Some(placement) = existing {
                    state.session_management.pending_restore.insert(
                        surface_id,
                        PendingRestore { resource: handle_res, reason, placement },
                    );
                } else if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    stored.toplevels.insert(name, SavedPlacement { last_used: tick, ..Default::default() });
                    stored.last_used = tick;
                    state.session_management.enforce_toplevel_limit(&obj_id, &session_id);
                    state.session_management.dirty = true;
                    state.schedule_session_save();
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
                state.schedule_session_save();
            }
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, session_res: &XdgSessionV1) {
        let obj_id = session_res.id();
        state.sync_xdg_sessions();
        state.session_management.remove_session_handle(&obj_id);
        state.schedule_session_save();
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
                let tick = state.session_management.next_tick();
                if let Some(stored) = state.session_management.store.sessions.get_mut(&session_id) {
                    let mut placement = stored.toplevels.remove(&old_name).unwrap_or_default();
                    placement.last_used = tick;
                    stored.toplevels.insert(name.clone(), placement);
                    stored.last_used = tick;
                    state.session_management.dirty = true;
                }
                if let Some(entry) = state.session_management.tracked.get_mut(&surface_id) {
                    entry.name = name;
                }
                state.schedule_session_save();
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
                last_used: 7,
            },
        );
        store.save(&path);
        let loaded = SessionStore::load(&path);
        assert_eq!(loaded, store);
        // No leftover temp files.
        let extras: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != "xdg-sessions.json")
            .collect();
        assert!(extras.is_empty(), "leftover files: {extras:?}");

        std::fs::write(&path, "not valid json").unwrap();
        assert_eq!(SessionStore::load(&path), SessionStore::default());
        assert!(path.with_extension("json.broken").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lru_eviction_caps_sessions_and_toplevels() {
        let mut store = SessionStore::default();
        for i in 1..=10u64 {
            store
                .sessions
                .insert(format!("s{i}"), StoredSession { toplevels: BTreeMap::new(), last_used: i });
        }
        // Keep s1 active so s2, s3, s4, s5, s6 get evicted when capping to 5.
        let evicted = store.evict_sessions(5, |id| id == "s1");
        assert_eq!(store.sessions.len(), 5);
        assert!(store.sessions.contains_key("s1"));
        assert!(store.sessions.contains_key("s10"));
        assert_eq!(evicted.len(), 5);
        assert!(!evicted.contains(&"s1".to_string()));

        let s1 = store.sessions.get_mut("s1").unwrap();
        for i in 1..=8u64 {
            s1.toplevels
                .insert(format!("t{i}"), SavedPlacement { last_used: i, ..Default::default() });
        }
        store.evict_toplevels("s1", 3, |name| name == "t1");
        let s1 = &store.sessions["s1"];
        assert_eq!(s1.toplevels.len(), 3);
        assert!(s1.toplevels.contains_key("t1"));
        assert!(s1.toplevels.contains_key("t7"));
        assert!(s1.toplevels.contains_key("t8"));
    }

    #[test]
    fn generate_session_id_is_uuid_v4_and_unique() {
        let mut existing = BTreeMap::new();
        for _ in 0..16 {
            let id = generate_session_id(&existing);
            assert_eq!(id.len(), 36);
            assert_eq!(&id[14..15], "4");
            assert!(existing.insert(id, StoredSession::default()).is_none());
        }
    }
}
