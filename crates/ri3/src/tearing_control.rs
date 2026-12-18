//! `tearing-control-v1`: games ask for their pictures to reach the monitor at once, torn rather than late. ri3 lets them
//! only where that is safe: the window is fullscreen and its own buffer is on the monitor (scanned out directly), so
//! nothing else is torn with it, and nothing but that buffer changes in the frame. A monitor whose driver cannot flip
//! asynchronously waits for the refresh as before. The hint is double-buffered like the surface's other state.

use std::sync::Mutex;

use smithay::reexports::wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource, WEnum, Weak};
use smithay::wayland::compositor::{Cacheable, with_states};
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::state::Ri3;
use crate::windows::Windows;

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, WpTearingControlManagerV1, _>(1, ManagerGlobal);
}

/// What the surface's current contents asked for.
#[derive(Debug, Default, Clone, Copy)]
pub struct TearingHint {
    pub asynchronous: bool,
}

impl Cacheable for TearingHint {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// The surface's tearing control object, while there is one (the protocol allows one per surface).
#[derive(Default)]
struct Control(Mutex<Option<WpTearingControlV1>>);

impl Ri3 {
    /// The fullscreen window shown on `output` that asked to tear, as the element its own buffer would be on the monitor.
    pub fn tearing_window_on(&self, output: &smithay::output::Output) -> Option<smithay::backend::renderer::element::Id> {
        use smithay::wayland::seat::WaylandFocus;
        let layout = self.layouts.current();
        self.space.elements().filter(|w| self.space.outputs_for_element(w).contains(output)).find_map(|window| {
            let place = Windows::id_of(window).and_then(|id| layout.placement(id))?;
            if !(place.fullscreen && place.visible) {
                return None;
            }
            let surface = window.wl_surface()?;
            asks_to_tear(&surface).then(|| smithay::backend::renderer::element::Id::from_wayland_resource(&*surface))
        })
    }
}

/// Whether the surface's contents may tear.
pub fn asks_to_tear(surface: &WlSurface) -> bool {
    with_states(surface, |states| states.cached_state.get::<TearingHint>().current().asynchronous)
}

fn set_hint(surface: &WlSurface, asynchronous: bool) {
    with_states(surface, |states| states.cached_state.get::<TearingHint>().pending().asynchronous = asynchronous);
}

pub struct ManagerGlobal;
pub struct ManagerData;
pub struct ControlData(Weak<WlSurface>);

impl GlobalDispatch2<WpTearingControlManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, ManagerData);
    }
}

impl Dispatch2<WpTearingControlManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request else { return };
        let taken = with_states(&surface, |states| {
            let control = states.data_map.get_or_insert_threadsafe(Control::default);
            control.0.lock().unwrap().as_ref().is_some_and(|c| c.is_alive())
        });
        if taken {
            manager.post_error(wp_tearing_control_manager_v1::Error::TearingControlExists, "the surface has one already");
            return;
        }
        let control = data_init.init(id, ControlData(surface.downgrade()));
        with_states(&surface, |states| {
            *states.data_map.get_or_insert_threadsafe(Control::default).0.lock().unwrap() = Some(control);
        });
    }
}

impl Dispatch2<WpTearingControlV1, Ri3> for ControlData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        _control: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        if let wp_tearing_control_v1::Request::SetPresentationHint { hint } = request
            && let Ok(surface) = self.0.upgrade()
        {
            set_hint(&surface, matches!(hint, WEnum::Value(PresentationHint::Async)));
        }
    }

    /// Without it the surface goes back to vsync, with its next contents.
    fn destroyed(&self, _state: &mut Ri3, _client: ClientId, _control: &WpTearingControlV1) {
        if let Ok(surface) = self.0.upgrade() {
            set_hint(&surface, false);
            with_states(&surface, |states| {
                if let Some(control) = states.data_map.get::<Control>() {
                    *control.0.lock().unwrap() = None;
                }
            });
        }
    }
}
