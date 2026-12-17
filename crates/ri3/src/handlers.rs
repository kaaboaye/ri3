//! Wayland protocol handlers.

use std::os::fd::OwnedFd;

use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::desktop::{PopupKind, PopupManager, Window, find_popup_root_surface, get_popup_toplevel_coords};
use smithay::input::dnd::{DnDGrab, DndGrabHandler, GrabType, Source};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageStatus, Focus};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_output::WlOutput, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::Serial;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, add_pre_commit_hook, get_parent, is_sync_subsurface,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, clear_primary_selection, set_primary_focus,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::xwayland::XWaylandClientData;

use crate::focus::KeyboardFocusTarget;
use crate::state::{ClientState, Ri3};

impl CompositorHandler for Ri3 {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwayland) = client.get_data::<XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Ri3, _>(surface, |state, _, surface| state.wait_for_buffer(surface));
    }

    fn commit(&mut self, surface: &WlSurface) {
        self.backend.early_import(surface);
        on_commit_buffer_handler::<Self>(surface);
        // Before a commit that takes a window off the screen is handled: only the one after it announces it again.
        self.toplevel_announced(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.windows.find_by_surface(&root) {
                window.on_commit();
                if root == *surface {
                    self.toplevel_committed(&window, surface);
                }
            }
        }
        handle_xdg_commit(&mut self.popups, surface);
        self.layer_surface_commit(surface);
        self.needs_redraw = true;
    }

    /// Menus, pointer images and lock screens may go away without any other commit.
    fn destroyed(&mut self, _surface: &WlSurface) {
        self.needs_redraw = true;
    }
}

impl BufferHandler for Ri3 {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Ri3 {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl SeatHandler for Ri3 {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Ri3> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&KeyboardFocusTarget>) {
        let client = focused.and_then(|f| f.wl_surface()).and_then(|s| self.display_handle.get_client(s.id()).ok());
        set_data_device_focus(&self.display_handle, seat, client.clone());
        set_primary_focus(&self.display_handle, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.screencast.cursor_image = image.clone();
        self.backend.set_cursor(image);
        self.needs_redraw |= self.draws_pointer();
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, leds: LedState) {
        self.backend.update_leds(leds);
    }
}

impl SelectionHandler for Ri3 {
    type SelectionUserData = ();

    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
        if ty == SelectionTarget::Primary && !self.config.config.primary_selection {
            // smithay stores the selection after this returns.
            self.loop_handle.insert_idle(|state| clear_primary_selection(&state.display_handle, &state.seat));
            return;
        }
        self.x11_offer_selection(ty, source.map(|s| s.mime_types()));
    }

    /// Only selections set by X11 clients are server-side (see `XwmHandler::new_selection`).
    fn send_selection(&mut self, ty: SelectionTarget, mime: String, fd: OwnedFd, _seat: Seat<Self>, _: &()) {
        self.x11_send_selection(ty, mime, fd);
    }
}

impl PrimarySelectionHandler for Ri3 {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary_selection_state
    }
}

impl DataDeviceHandler for Ri3 {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data_device_state
    }
}

impl DndGrabHandler for Ri3 {}

impl WaylandDndGrabHandler for Ri3 {
    fn dnd_requested<S: Source>(
        &mut self,
        source: S,
        _icon: Option<WlSurface>,
        seat: Seat<Self>,
        serial: Serial,
        type_: GrabType,
    ) {
        match type_ {
            GrabType::Pointer => {
                let pointer = seat.get_pointer().unwrap();
                let Some(start_data) = pointer.grab_start_data() else { return source.cancel() };
                let grab = DnDGrab::new_pointer(&self.display_handle, start_data, source, seat);
                pointer.set_grab(self, grab, serial, Focus::Keep);
            }
            GrabType::Touch => source.cancel(),
        }
    }
}

impl OutputHandler for Ri3 {
    fn output_bound(&mut self, output: Output, wl_output: WlOutput) {
        self.foreign_toplevels_output_bound(&output, &wl_output);
    }
}

impl FractionalScaleHandler for Ri3 {
    /// The scale of the output the surface is on (the focused one until it is shown somewhere).
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let output = self.output_of_surface(&surface).or_else(|| self.focused_output());
        if let Some(output) = output {
            let scale = output.current_scale().fractional_scale();
            smithay::wayland::compositor::with_states(&surface, |states| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
            });
        }
    }
}

impl XdgShellHandler for Ri3 {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        surface.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        add_pre_commit_hook::<Ri3, _>(surface.wl_surface(), |state, _, surface| state.before_toplevel_commit(surface));
        self.add_toplevel(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.remove_toplevel(&surface);
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        self.toplevel_parent_changed(&surface);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.update_toplevel_info(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.update_toplevel_info(&surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, _surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}

    fn resize_request(
        &mut self,
        _surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        _edges: xdg_toplevel::ResizeEdge,
    ) {
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}
}

impl XdgDecorationHandler for Ri3 {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // Like i3, ri3 draws titlebars and borders itself.
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
        toplevel.send_pending_configure();
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

impl Ri3 {
    fn unconstrain_popup(&self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else { return };
        let Some(window) = self.space.elements().find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root)) else {
            return;
        };
        let Some(output) = self.space.outputs_for_element(window).into_iter().next() else { return };
        let Some(output_geo) = self.space.output_geometry(&output) else { return };
        let Some(window_geo) = self.space.element_geometry(window) else { return };
        let mut target = output_geo;
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        target.loc -= window_geo.loc;
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

/// Sends the initial configure to new popups (toplevels get theirs when they are managed).
fn handle_xdg_commit(popups: &mut PopupManager, surface: &WlSurface) {
    popups.commit(surface);
    if let Some(PopupKind::Xdg(xdg)) = popups.find_popup(surface)
        && !xdg.is_initial_configure_sent()
    {
        let _ = xdg.send_configure();
    }
}

smithay::delegate_dispatch2!(Ri3);
