//! `wlr-output-power-management-unstable-v1`: turning monitors off and on without changing the layout, the
//! Wayland counterpart of `xset dpms force off` (e.g. `wlopm --off '*'` from swayidle). A monitor that is off
//! keeps its workspaces and its place in the layout; the pointer still moves across it.

use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols_wlr::output_power_management::v1::server::{
    zwlr_output_power_manager_v1::{self, ZwlrOutputPowerManagerV1},
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;

#[derive(Default)]
pub struct OutputPower {
    /// The outputs that are turned off. A monitor that is plugged in again is a new output, and on, except if:
    off: Vec<Output>,
    /// Names of the monitors that went away while all were off. Many DisplayPort monitors do that when they fall
    /// asleep and come back seconds later, which must not light them up again.
    asleep: Vec<String>,
    /// Every client object, to tell all of them when an output's mode changes.
    objects: Vec<(ZwlrOutputPowerV1, WeakOutput)>,
}

impl OutputPower {
    pub fn new(dh: &DisplayHandle) -> OutputPower {
        dh.create_global::<Ri3, ZwlrOutputPowerManagerV1, _>(1, PowerGlobal);
        OutputPower::default()
    }

    pub fn is_off(&self, output: &Output) -> bool {
        self.off.contains(output)
    }

    pub fn was_asleep(&self, name: &str) -> bool {
        self.asleep.iter().any(|n| n == name)
    }

    /// For the next ri3: the monitors that are off.
    pub fn names_off(&self) -> Vec<String> {
        self.off.iter().map(Output::name).chain(self.asleep.iter().cloned()).collect()
    }

    /// Monitors that were off before a restart do not light up because of it.
    pub fn stay_off(&mut self, names: Vec<String>) {
        self.asleep = names;
    }

    /// `output` is back (see [`OutputPower::was_asleep`]) and still off.
    pub fn plugged_in_asleep(&mut self, output: Output) {
        self.asleep.retain(|n| *n != output.name());
        self.off.push(output);
    }
}

fn mode(on: bool) -> Mode {
    if on { Mode::On } else { Mode::Off }
}

impl Ri3 {
    /// Turns `output` on or off and tells every client watching it.
    pub fn set_output_power(&mut self, output: &Output, on: bool) {
        if self.output_power.is_off(output) != on {
            return;
        }
        tracing::info!(output = %output.name(), on, "output power");
        if on {
            self.output_power.off.retain(|o| o != output);
        } else {
            self.output_power.off.push(output.clone());
        }
        if self.backend.set_output_power(output, on) {
            self.configure_outputs();
        }
        self.output_power.objects.retain(|(o, _)| o.is_alive());
        for (object, weak) in &self.output_power.objects {
            if weak.upgrade().as_ref() == Some(output) {
                object.mode(mode(on));
            }
        }
        // A lock waiting for frames does not wait for monitors that are off.
        self.confirm_lock();
        self.arm_hidden_frames();
        self.needs_redraw = true;
    }

    /// Turns every monitor on if all are off. With one still on the user may be working there on purpose.
    pub fn wake_outputs(&mut self) {
        self.output_power.asleep.clear();
        if self.output_power.off.is_empty() || !self.space.outputs().all(|o| self.output_power.is_off(o)) {
            return;
        }
        for output in self.output_power.off.clone() {
            self.set_output_power(&output, true);
        }
    }

    /// `output <name|*> power on|off|toggle`.
    pub fn output_power_command(&mut self, name: &str, power: ri3_config::command::ToggleAction) {
        use ri3_config::command::ToggleAction;
        let outputs: Vec<Output> = self
            .backend
            .outputs()
            .into_iter()
            .filter(|o| name == "*" || o.name() == name || crate::outputs::identifier(o) == name)
            .collect();
        if outputs.is_empty() {
            tracing::warn!(output = %name, "output power: no such output");
        }
        for output in outputs {
            let on = match power {
                ToggleAction::Enable => true,
                ToggleAction::Disable => false,
                ToggleAction::Toggle => self.output_power.is_off(&output),
            };
            self.set_output_power(&output, on);
        }
    }

    /// Forgets outputs that went away: their power objects fail, as the protocol asks.
    pub fn output_power_outputs_changed(&mut self) {
        let outputs = self.backend.outputs();
        let (off, gone): (Vec<Output>, Vec<Output>) =
            std::mem::take(&mut self.output_power.off).into_iter().partition(|o| outputs.contains(o));
        self.output_power.off = off;
        if outputs.iter().all(|o| self.output_power.is_off(o)) {
            self.output_power.asleep.extend(gone.iter().map(Output::name));
        }
        self.output_power.objects.retain(|(object, weak)| match weak.upgrade() {
            Some(o) if outputs.contains(&o) => true,
            _ => {
                object.failed();
                false
            }
        });
    }
}

pub struct PowerGlobal;
pub struct PowerManagerData;
pub struct PowerData;

impl GlobalDispatch2<ZwlrOutputPowerManagerV1, Ri3> for PowerGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputPowerManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, PowerManagerData);
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::Outputs)
    }
}

impl Dispatch2<ZwlrOutputPowerManagerV1, Ri3> for PowerManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        _manager: &ZwlrOutputPowerManagerV1,
        request: zwlr_output_power_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwlr_output_power_manager_v1::Request::GetOutputPower { id, output } = request {
            let object = data_init.init(id, PowerData);
            match Output::from_resource(&output).filter(|o| state.backend.outputs().contains(o)) {
                Some(output) => {
                    object.mode(mode(!state.output_power.is_off(&output)));
                    state.output_power.objects.push((object, output.downgrade()));
                }
                None => object.failed(),
            }
        }
    }
}

impl Dispatch2<ZwlrOutputPowerV1, Ri3> for PowerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        object: &ZwlrOutputPowerV1,
        request: zwlr_output_power_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let zwlr_output_power_v1::Request::SetMode { mode } = request {
            let output = state.output_power.objects.iter().find(|(o, _)| o == object).and_then(|(_, w)| w.upgrade());
            let Some(output) = output else { return object.failed() };
            match mode {
                WEnum::Value(Mode::On) => state.set_output_power(&output, true),
                WEnum::Value(Mode::Off) => state.set_output_power(&output, false),
                _ => object.post_error(zwlr_output_power_v1::Error::InvalidMode, "unknown power mode"),
            }
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, object: &ZwlrOutputPowerV1) {
        state.output_power.objects.retain(|(o, _)| o != object);
    }
}
