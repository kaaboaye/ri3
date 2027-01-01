//! `wlr-gamma-control-unstable-v1`: night light (wlsunset, gammastep) and color tools set each monitor's gamma ramps.
//!
//! One program at a time per monitor; another one is told `failed`. The monitor gets its linear ramps back as soon as
//! that program gives up the control, ends or loses the connection, and when the monitor is unplugged the control
//! fails (the program asks again for the monitor when it comes back). The ramps are put back on the monitor after
//! another VT had it, and the next ri3 after a restart gets them from `ri3-session`, which keeps the table, and puts
//! them on once the previous one has ended. A monitor
//! that nobody controls has linear ramps once the desktop is complete (after a crash a ramp of a program that is gone
//! would stay otherwise).
//!
//! Only real monitors have ramps. In windows (agent sessions, the development window) and without a monitor every
//! control fails at once.

use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

#[derive(Default)]
pub struct GammaControls {
    controls: Vec<Control>,
    /// The ramps programs set, by output name, to put them back after another VT had the monitors.
    tables: std::collections::HashMap<String, Vec<u16>>,
}

struct Control {
    resource: ZwlrGammaControlV1,
    output: WeakOutput,
    /// It set ramps that are on the monitor now.
    applied: bool,
}

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, ZwlrGammaControlManagerV1, _>(1, ManagerGlobal);
}

/// The ramps of a table the client wrote: red, green, blue, `size` entries each.
fn read_table(fd: OwnedFd, size: u32) -> Option<Vec<u16>> {
    let bytes = size as usize * 3 * 2;
    // Never wait for a client that writes into a pipe slowly, or not at all.
    let flags = rustix::fs::fcntl_getfl(&fd).ok()?;
    rustix::fs::fcntl_setfl(&fd, flags | rustix::fs::OFlags::NONBLOCK).ok()?;
    let file = std::fs::File::from(fd);
    let mut table = vec![0u8; bytes + 1];
    // From the start, also when it was read before (ri3-session gives the same file again after a restart).
    let read = match file.read_at(&mut table, 0) {
        Ok(n) => n,
        Err(err) if err.raw_os_error() == Some(rustix::io::Errno::SPIPE.raw_os_error()) => (&file).read(&mut table).ok()?,
        Err(_) => return None,
    };
    (read == bytes).then(|| table[..bytes].as_chunks::<2>().0.iter().map(|b| u16::from_ne_bytes(*b)).collect())
}

impl Ri3 {
    fn gamma_control_of(&self, resource: &ZwlrGammaControlV1) -> Option<&Control> {
        self.gamma.controls.iter().find(|c| c.resource == *resource)
    }

    /// A control ends: its monitor gets linear ramps again, if they were its.
    fn gamma_control_gone(&mut self, resource: &ZwlrGammaControlV1) {
        let Some(i) = self.gamma.controls.iter().position(|c| c.resource == *resource) else { return };
        let control = self.gamma.controls.remove(i);
        // A ri3 that makes room for the next one leaves the ramps to it.
        if self.restarting {
            return;
        }
        if let (true, Some(output)) = (control.applied, control.output.upgrade()) {
            self.gamma.tables.remove(&output.name());
            self.set_own_gamma(&output);
        }
    }

    /// What a monitor shows that no program controls: linear ramps, or ri3's own night light.
    fn set_own_gamma(&mut self, output: &Output) {
        let size = self.backend.gamma_size(output).unwrap_or(0);
        let ramps = self.desktop.night_light.filter(|_| size > 0).map(|kelvin| crate::desktop::ramps(kelvin, size));
        self.backend.set_gamma(output, ramps.as_deref());
    }

    /// Monitors were set up anew: the controls of those that are gone fail.
    pub fn gamma_outputs_changed(&mut self) {
        let outputs = self.backend.outputs();
        let gone = |c: &Control| c.output.upgrade().is_none_or(|o| !outputs.contains(&o));
        for control in self.gamma.controls.extract_if(.., |c| gone(c)) {
            control.resource.failed();
        }
        self.gamma.tables.retain(|name, _| outputs.iter().any(|o| o.name() == *name));
        // A monitor that was plugged in now, too.
        if self.desktop.night_light.is_some() {
            self.reset_unclaimed_gamma();
        }
        self.tell_desktop();
    }

    /// The monitors are ri3's (again) after another VT or the previous ri3 had them: what programs set goes back on them.
    pub fn gamma_resumed(&mut self) {
        let applied: Vec<Output> = self.gamma.controls.iter().filter(|c| c.applied).filter_map(|c| c.output.upgrade()).collect();
        for output in applied {
            if let Some(table) = self.gamma.tables.get(&output.name()).cloned() {
                self.backend.set_gamma(&output, Some(&table));
            }
        }
    }

    /// Monitors that no program controls get linear ramps or those of the night light, unless they have them. Once the
    /// desktop is complete.
    pub fn reset_unclaimed_gamma(&mut self) {
        let claimed: Vec<Output> = self.gamma.controls.iter().filter_map(|c| c.output.upgrade()).collect();
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            if !claimed.contains(&output) {
                self.set_own_gamma(&output);
            }
        }
    }
}

pub struct ManagerGlobal;
pub struct ManagerData;
pub struct ControlData;

impl GlobalDispatch2<ZwlrGammaControlManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, ManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Outputs)
    }
}

impl Dispatch2<ZwlrGammaControlManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _manager: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } = request else { return };
        let resource = data_init.init(id, ControlData);
        let output = Output::from_resource(&output);
        let taken = |o: &Output| state.gamma.controls.iter().any(|c| c.output.upgrade().is_some_and(|other| other == *o));
        let size = output.as_ref().filter(|o| !taken(o)).and_then(|o| state.backend.gamma_size(o)).filter(|&s| s > 0);
        match (output, size) {
            (Some(output), Some(size)) => {
                resource.gamma_size(size);
                state.gamma.controls.push(Control { resource, output: output.downgrade(), applied: false });
            }
            _ => resource.failed(),
        }
    }
}

impl Dispatch2<ZwlrGammaControlV1, Ri3> for ControlData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        let zwlr_gamma_control_v1::Request::SetGamma { fd } = request else {
            return state.gamma_control_gone(resource);
        };
        // A control that failed is inert.
        let Some(output) = state.gamma_control_of(resource).and_then(|c| c.output.upgrade()) else { return };
        let Some(size) = state.backend.gamma_size(&output).filter(|&s| s > 0) else { return };
        let Some(table) = read_table(fd, size) else {
            resource.post_error(zwlr_gamma_control_v1::Error::InvalidGamma, "the table does not have three ramps of the gamma size");
            return;
        };
        if state.backend.set_gamma(&output, Some(&table)) {
            state.gamma.tables.insert(output.name(), table);
            if let Some(control) = state.gamma.controls.iter_mut().find(|c| c.resource == *resource) {
                control.applied = true;
            }
        } else {
            resource.failed();
            state.gamma_control_gone(resource);
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, resource: &ZwlrGammaControlV1) {
        state.gamma_control_gone(resource);
    }
}
