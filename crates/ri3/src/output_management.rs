//! `wlr-output-management-unstable-v1`, so `wlr-randr`, `kanshi` and display settings tools can read and change
//! the monitor setup. A change a client applies is kept as a runtime layer over the config's `output` lines
//! (until the next `reload`) and goes through the same path as the config: [`Ri3::configure_outputs`].

use std::sync::Mutex;

use ri3_config::config::{OutputConfig, OutputMode, OutputScale, OutputTransform};
use smithay::output::{Mode, Output};
use smithay::reexports::wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};
use smithay::reexports::wayland_server::protocol::wl_output;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum};
use smithay::utils::Transform;
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

const VERSION: u32 = 4;

pub struct OutputManagementState {
    /// Bumped whenever the setup changes; configurations made for an older serial are cancelled.
    serial: u32,
    managers: Vec<Manager>,
    /// Runtime changes from clients, one entry per output name, applied over the config.
    pub changes: Vec<OutputConfig>,
}

struct Manager {
    manager: ZwlrOutputManagerV1,
    heads: Vec<Head>,
    /// Just bound: needs a `done` even if nothing changed.
    fresh: bool,
}

struct Head {
    output: Output,
    head: ZwlrOutputHeadV1,
    modes: Vec<(ZwlrOutputModeV1, Mode)>,
    /// What the client was told last.
    sent: Option<HeadState>,
    /// The client released the object (v3): no more events, and the monitor is not announced again.
    released: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct HeadState {
    enabled: bool,
    mode: Option<Mode>,
    position: (i32, i32),
    transform: Transform,
    scale: f64,
}

pub struct GlobalData;
pub struct ManagerData;
pub struct HeadData;
pub struct ModeData(Mode);

pub struct ConfigurationData {
    serial: u32,
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    heads: Vec<OutputConfig>,
    /// `apply` or `test` was sent; nothing else may follow.
    used: bool,
}

pub struct ConfigurationHeadData {
    output: String,
    configuration: ZwlrOutputConfigurationV1,
}

impl OutputManagementState {
    pub fn new(dh: &DisplayHandle) -> OutputManagementState {
        dh.create_global::<Ri3, ZwlrOutputManagerV1, GlobalData>(VERSION, GlobalData);
        OutputManagementState { serial: 1, managers: Vec::new(), changes: Vec::new() }
    }
}

fn head_state(ri3: &Ri3, output: &Output) -> HeadState {
    HeadState {
        enabled: ri3.space.outputs().any(|o| o == output),
        mode: output.current_mode(),
        position: (output.current_location().x, output.current_location().y),
        transform: output.current_transform(),
        scale: output.current_scale().fractional_scale(),
    }
}

fn config_transform(transform: wl_output::Transform) -> Option<OutputTransform> {
    Some(match transform {
        wl_output::Transform::Normal => OutputTransform::Normal,
        wl_output::Transform::_90 => OutputTransform::Rotate90,
        wl_output::Transform::_180 => OutputTransform::Rotate180,
        wl_output::Transform::_270 => OutputTransform::Rotate270,
        wl_output::Transform::Flipped => OutputTransform::Flipped,
        wl_output::Transform::Flipped90 => OutputTransform::Flipped90,
        wl_output::Transform::Flipped180 => OutputTransform::Flipped180,
        wl_output::Transform::Flipped270 => OutputTransform::Flipped270,
        _ => return None,
    })
}

impl Ri3 {
    /// Sends what changed in the monitor setup to every output manager client. The serial moves on, so every
    /// manager gets a `done` with it, changes or not; otherwise clients keep using a stale serial.
    pub fn output_management_changed(&mut self) {
        self.output_management.serial = self.output_management.serial.wrapping_add(1);
        for manager in &mut self.output_management.managers {
            manager.fresh = true;
        }
        self.sync_output_managers();
    }

    fn sync_output_managers(&mut self) {
        let outputs = self.backend.outputs();
        let states: Vec<HeadState> = outputs.iter().map(|o| head_state(self, o)).collect();
        let dh = self.display_handle.clone();
        let serial = self.output_management.serial;
        for manager in &mut self.output_management.managers {
            let mut changed = std::mem::take(&mut manager.fresh);
            // Gone monitors.
            manager.heads.retain(|head| {
                let keep = outputs.contains(&head.output);
                if !keep && !head.released {
                    for (mode, _) in &head.modes {
                        mode.finished();
                    }
                    head.head.finished();
                    changed = true;
                }
                keep
            });
            for (output, state) in outputs.iter().zip(&states) {
                let index = match manager.heads.iter().position(|h| &h.output == output) {
                    Some(index) => index,
                    None => {
                        let Some(head) = new_head(&dh, &manager.manager, output) else { continue };
                        manager.heads.push(head);
                        manager.heads.len() - 1
                    }
                };
                if !manager.heads[index].released {
                    changed |= send_head_state(&mut manager.heads[index], state);
                }
            }
            if changed {
                manager.manager.done(serial);
            }
        }
    }
}

/// Announces a monitor and its modes to a manager.
fn new_head(dh: &DisplayHandle, manager: &ZwlrOutputManagerV1, output: &Output) -> Option<Head> {
    let client = manager.client()?;
    let version = manager.version();
    let head = client.create_resource::<ZwlrOutputHeadV1, HeadData, Ri3>(dh, version, HeadData).ok()?;
    manager.head(&head);
    let properties = output.physical_properties();
    head.name(output.name());
    head.description(format!("{} {} ({})", properties.make, properties.model, output.name()));
    if properties.size.w > 0 && properties.size.h > 0 {
        head.physical_size(properties.size.w, properties.size.h);
    }
    let preferred = output.preferred_mode();
    let mut modes = Vec::new();
    for mode in output.modes() {
        let Ok(object) = client.create_resource::<ZwlrOutputModeV1, ModeData, Ri3>(dh, version, ModeData(mode)) else {
            continue;
        };
        head.mode(&object);
        object.size(mode.size.w, mode.size.h);
        if mode.refresh > 0 {
            object.refresh(mode.refresh);
        }
        if Some(mode) == preferred {
            object.preferred();
        }
        modes.push((object, mode));
    }
    if version >= 2 {
        head.make(properties.make.clone());
        head.model(properties.model.clone());
        head.serial_number(properties.serial_number);
    }
    if version >= 4 {
        head.adaptive_sync(zwlr_output_head_v1::AdaptiveSyncState::Disabled);
    }
    Some(Head { output: output.clone(), head, modes, sent: None, released: false })
}

/// Sends the properties that changed since the last time; returns whether anything was sent.
fn send_head_state(head: &mut Head, state: &HeadState) -> bool {
    if head.sent.as_ref() == Some(state) {
        return false;
    }
    let old = head.sent.take();
    let differs = |f: &dyn Fn(&HeadState) -> bool| old.as_ref().is_none_or(|o| !f(o));
    if differs(&|o| o.enabled == state.enabled) {
        head.head.enabled(i32::from(state.enabled));
    }
    if state.enabled {
        // Properties of a disabled head are meaningless; resend them all when it comes back.
        let was_enabled = old.as_ref().is_some_and(|o| o.enabled);
        let send = |same: bool| !was_enabled || !same;
        if let Some(mode) = state.mode
            && send(old.as_ref().is_some_and(|o| o.mode == state.mode))
            && let Some((object, _)) = head.modes.iter().find(|(_, m)| *m == mode)
        {
            head.head.current_mode(object);
        }
        if send(old.as_ref().is_some_and(|o| o.position == state.position)) {
            head.head.position(state.position.0, state.position.1);
        }
        if send(old.as_ref().is_some_and(|o| o.transform == state.transform)) {
            head.head.transform(state.transform.into());
        }
        if send(old.as_ref().is_some_and(|o| o.scale == state.scale)) {
            head.head.scale(state.scale);
        }
    }
    head.sent = Some(state.clone());
    true
}

impl GlobalDispatch2<ZwlrOutputManagerV1, Ri3> for GlobalData {
    fn bind(
        &self,
        state: &mut Ri3,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let manager = data_init.init(resource, ManagerData);
        state.output_management.managers.push(Manager { manager, heads: Vec::new(), fresh: true });
        state.sync_output_managers();
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Outputs)
    }
}

impl Dispatch2<ZwlrOutputManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                data_init.init(id, ConfigurationData { serial, pending: Mutex::new(Pending::default()) });
            }
            zwlr_output_manager_v1::Request::Stop => {
                resource.finished();
                state.output_management.managers.retain(|m| &m.manager != resource);
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: smithay::reexports::wayland_server::backend::ClientId, resource: &ZwlrOutputManagerV1) {
        state.output_management.managers.retain(|m| &m.manager != resource);
    }
}

impl Dispatch2<ZwlrOutputHeadV1, Ri3> for HeadData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &ZwlrOutputHeadV1,
        request: zwlr_output_head_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwlr_output_head_v1::Request::Release = request {
            let heads = state.output_management.managers.iter_mut().flat_map(|m| &mut m.heads);
            for head in heads.filter(|h| &h.head == resource) {
                head.released = true;
            }
        }
    }
}

impl Dispatch2<ZwlrOutputModeV1, Ri3> for ModeData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        _resource: &ZwlrOutputModeV1,
        _request: zwlr_output_mode_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
    }
}

/// The output a head object stands for.
fn head_output(state: &Ri3, head: &ZwlrOutputHeadV1) -> Option<String> {
    state.output_management.managers.iter().flat_map(|m| &m.heads).find(|h| &h.head == head).map(|h| h.output.name())
}

impl Dispatch2<ZwlrOutputConfigurationV1, Ri3> for ConfigurationData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        use zwlr_output_configuration_v1::{Error, Request};
        let mut pending = self.pending.lock().unwrap();
        if pending.used && !matches!(request, Request::Destroy) {
            resource.post_error(Error::AlreadyUsed, "the configuration was already applied or tested");
            return;
        }
        match request {
            Request::EnableHead { id, head } => {
                let output = head_output(state, &head);
                let name = output.clone().unwrap_or_default();
                if output.is_some() && pending.heads.iter().any(|h| h.name == name) {
                    resource.post_error(Error::AlreadyConfiguredHead, "head configured twice");
                    return;
                }
                data_init.init(id, ConfigurationHeadData { output: name.clone(), configuration: resource.clone() });
                // Heads of monitors that are gone by now are ignored.
                if output.is_some() {
                    pending.heads.push(OutputConfig { enabled: Some(true), ..OutputConfig::new(name) });
                }
            }
            Request::DisableHead { head } => {
                let Some(name) = head_output(state, &head) else { return };
                if pending.heads.iter().any(|h| h.name == name) {
                    resource.post_error(Error::AlreadyConfiguredHead, "head configured twice");
                    return;
                }
                pending.heads.push(OutputConfig { enabled: Some(false), ..OutputConfig::new(name) });
            }
            Request::Apply | Request::Test => {
                pending.used = true;
                let heads = std::mem::take(&mut pending.heads);
                drop(pending);
                if self.serial != state.output_management.serial {
                    resource.cancelled();
                } else if matches!(request, Request::Test) || state.apply_output_changes(heads) {
                    resource.succeeded();
                } else {
                    resource.failed();
                }
            }
            Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch2<ZwlrOutputConfigurationHeadV1, Ri3> for ConfigurationHeadData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        use zwlr_output_configuration_head_v1::{Error, Request};
        let Some(configuration) = self.configuration.data::<ConfigurationData>() else { return };
        let mut pending = configuration.pending.lock().unwrap();
        let Some(head) = pending.heads.iter_mut().find(|h| h.name == self.output) else { return };
        let already_set = |resource: &ZwlrOutputConfigurationHeadV1| resource.post_error(Error::AlreadySet, "property already set");
        match request {
            Request::SetMode { mode } => {
                let Some(ModeData(mode)) = mode.data::<ModeData>() else { return };
                if head.mode.is_some() {
                    return already_set(resource);
                }
                head.mode = Some(OutputMode { width: mode.size.w, height: mode.size.h, refresh: Some(mode.refresh), custom: false });
            }
            Request::SetCustomMode { width, height, refresh } => {
                if head.mode.is_some() {
                    return already_set(resource);
                }
                if width <= 0 || height <= 0 || refresh < 0 {
                    return resource.post_error(Error::InvalidCustomMode, "invalid custom mode");
                }
                let refresh = (refresh > 0).then_some(refresh);
                head.mode = Some(OutputMode { width, height, refresh, custom: true });
            }
            Request::SetPosition { x, y } => {
                if head.position.is_some() {
                    return already_set(resource);
                }
                head.position = Some((x, y));
            }
            Request::SetTransform { transform } => {
                if head.transform.is_some() {
                    return already_set(resource);
                }
                match transform {
                    WEnum::Value(t) if config_transform(t).is_some() => head.transform = config_transform(t),
                    _ => resource.post_error(Error::InvalidTransform, "invalid transform"),
                }
            }
            Request::SetScale { scale } => {
                if head.scale.is_some() {
                    return already_set(resource);
                }
                match OutputScale::from_f64(scale) {
                    Some(scale) => head.scale = Some(scale),
                    None => resource.post_error(Error::InvalidScale, "invalid scale"),
                }
            }
            // Adaptive sync is not supported; asking for it is not an error.
            _ => {}
        }
    }
}

impl Ri3 {
    /// Applies a client's configuration; returns whether every monitor ended up as asked.
    fn apply_output_changes(&mut self, mut heads: Vec<OutputConfig>) -> bool {
        // What a client leaves unset keeps its current value, as the protocol says, instead of falling back to
        // the config (which would e.g. move outputs placed automatically).
        for head in heads.iter_mut().filter(|h| h.enabled == Some(true)) {
            let Some(output) = self.space.outputs().find(|o| o.name() == head.name) else { continue };
            if let Some(mode) = output.current_mode() {
                head.mode.get_or_insert(OutputMode { width: mode.size.w, height: mode.size.h, refresh: Some(mode.refresh), custom: false });
            }
            let location = output.current_location();
            head.position.get_or_insert((location.x, location.y));
            head.scale = head.scale.or_else(|| OutputScale::from_f64(output.current_scale().fractional_scale()));
            head.transform.get_or_insert(crate::outputs::config_transform(output.current_transform()));
        }
        let previous = self.output_management.changes.clone();
        for head in &heads {
            let changes = &mut self.output_management.changes;
            changes.retain(|c| c.name != head.name);
            changes.push(head.clone());
        }
        tracing::info!(?heads, "output configuration from a client");
        self.configure_outputs();

        let as_asked = |ri3: &Ri3, head: &OutputConfig| {
            let Some(output) = ri3.backend.outputs().into_iter().find(|o| o.name() == head.name) else { return true };
            let enabled = ri3.space.outputs().any(|o| *o == output);
            let mode_ok = head.mode.is_none_or(|m| {
                output.current_mode().is_some_and(|c| (c.size.w, c.size.h) == (m.width, m.height))
            });
            head.enabled == Some(enabled) && (!enabled || mode_ok)
        };
        if heads.iter().all(|h| as_asked(self, h)) {
            return true;
        }
        tracing::warn!("the output configuration could not be applied, restoring the previous one");
        self.output_management.changes = previous;
        self.configure_outputs();
        false
    }
}
