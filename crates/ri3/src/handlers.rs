//! Wayland protocol handlers.

use std::os::fd::OwnedFd;

use smithay::backend::renderer::utils::{on_commit_buffer_handler, with_renderer_surface_state};
use smithay::desktop::{PopupKind, PopupManager, Window};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::CursorImageStatus;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_output::WlOutput, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::utils::{Logical, Rectangle, Serial, Size};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::{Dispatch2, GlobalDispatch2};
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes, add_destruction_hook, add_pre_commit_hook,
    get_children, get_parent, get_role, is_sync_subsurface, with_states,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::seat::{CURSOR_IMAGE_ROLE, WaylandFocus};
use smithay::wayland::selection::data_device::{DataDeviceHandler, DataDeviceState, set_data_device_focus};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{
    Configure, PopupSurface, PositionerState, ShellClient, ToplevelSurface, XDG_TOPLEVEL_ROLE, XdgShellHandler,
    XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::xwayland::XWaylandClientData;

use crate::focus::KeyboardFocusTarget;
use crate::pointer_focus::PointerFocusTarget;
use crate::state::{ClientState, Ri3};

/// What a commit can change of where a window is: the size of its surface, its geometry and its bounding box.
type PlacedShape = (Size<i32, Logical>, [Rectangle<i32, Logical>; 2]);

impl Ri3 {
    /// Of a window that is on an output, and has neither subsurfaces nor menus, what its commits can change of where it is
    /// (which outputs `space.refresh()` finds it on): the size of its surface, its geometry and its bounding box (which
    /// a subsurface that is no longer one leaves with the commit after). `None` for anything else.
    fn placed_shape(&self, surface: &WlSurface, window: &Window) -> Option<PlacedShape> {
        if window.wl_surface().is_none_or(|root| *root != *surface)
            || !self.active_popups.is_empty()
            || !get_children(surface).is_empty()
            || !self.space.outputs().any(|output| self.space.is_element_on_output(window, output))
        {
            return None;
        }
        let size = with_renderer_surface_state(surface, |state| state.surface_size()).flatten()?;
        Some((size, [window.geometry(), window.bbox()]))
    }
}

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

    /// Part of its window from now on: told the scale with it (`update_surface_scales`).
    fn new_subsurface(&mut self, _surface: &WlSurface, _parent: &WlSurface) {
        self.scales_dirty = true;
        self.surface_gen += 1;
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        self.scales_dirty = true;
        add_pre_commit_hook::<Ri3, _>(surface, |state, _, surface| state.wait_for_buffer(surface));
        // Before smithay's own hook of commit-timing, which takes the time.
        add_pre_commit_hook::<Ri3, _>(surface, |state, _, surface| state.commit_timing(surface));
        // Menus, pointer images and lock screens may go away without any other commit. The end of a window is a new
        // layout, which is drawn when the others have filled its place.
        add_destruction_hook::<Ri3, _>(surface, |state, surface| {
            // Gone from the outputs it was on, and a popup from its window.
            state.needs_refresh = true;
            state.surface_gen += 1;
            if crate::xwayland::is_managed_x11(surface) || get_role(surface) == Some(XDG_TOPLEVEL_ROLE) {
                if let Some(window) = state.windows.find_by_surface(surface) {
                    state.keep_contents(&window);
                }
                return;
            }
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let role = get_role(&root);
            if role == Some(CURSOR_IMAGE_ROLE) {
                let active_cursor = matches!(
                    &state.backend,
                    crate::backend::Backend::Udev(u)
                        if matches!(&u.cursor_status, CursorImageStatus::Surface(s) if *s == root)
                ) || matches!(&state.screencast.cursor_image, CursorImageStatus::Surface(s) if *s == root);
                if active_cursor {
                    state.cursor_image_dirty |= state.draws_pointer();
                }
                return;
            }
            if role.is_none() {
                return;
            }
            let showed = with_renderer_surface_state(surface, |contents| contents.buffer().is_some()).unwrap_or(false);
            state.needs_redraw |= showed;
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        // It may have another size, place, input region or subsurfaces now.
        self.surface_gen += 1;
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let window = self.windows.find_by_surface(&root);
        let shape = window.as_ref().and_then(|window| self.placed_shape(surface, window));
        self.backend.early_import(surface);
        on_commit_buffer_handler::<Self>(surface);
        self.note_presentation_asked(surface);
        // Before a commit that takes a window off the screen is handled: only the one after it announces it again.
        self.toplevel_announced(surface);
        if let Some(window) = &window {
            // What fills a window that has not drawn a larger size yet, from the buffer before it goes back, and a new
            // window of the same app before its first picture. Not from a buffer that went back while its layout
            // waited (`Backend::release_held_shm_buffer`): the client may draw into it again, and the color sampled
            // before stays.
            let released = with_renderer_surface_state(surface, |state| state.buffer().is_some_and(|b| b.is_released()))
                .unwrap_or(false);
            if !released
                && let Some(color) = crate::render::note_background(surface)
                && root == *surface
            {
                self.windows.note_app_background(window, color);
            }
        }
        let synced = is_sync_subsurface(surface);
        if let Some(window) = window.as_ref().filter(|_| !synced) {
            window.on_commit();
            self.window_capture_drew(window);
            if root == *surface {
                self.toplevel_committed(window, surface);
                self.answer_drawn(window);
            }
        }
        // What a surface shows, where and how large, changes only with a commit (or its end): which outputs it is on
        // is looked at again then (`space.refresh()`), not after every request of every client. Not after the next
        // picture of a window of the same size (each picture of a video), which is on the same outputs.
        if shape.is_none() || shape != window.as_ref().and_then(|window| self.placed_shape(surface, window)) {
            self.needs_refresh = true;
        }
        handle_xdg_commit(&mut self.popups, surface);
        let is_layer = self.layer_surface_commit(surface);
        self.drag_icon_committed(surface);
        self.hidden_commit(surface, &root, window.as_ref());
        let mut defer_shm_release = false;
        // Only mark the output(s) that actually show this surface, so activity on one monitor never wakes or stalls
        // another. The commit of a synchronized subsurface is part of its parent's, which follows.
        if !synced && !is_layer {
            if let Some(window) = window {
                if self.commit_needs_redraw(&window) {
                    let outputs = self.space.outputs_for_element(&window);
                    if outputs.is_empty() {
                        // Newly mapped, before `space.refresh()` has recorded its outputs, or without a picture yet.
                        self.damage_where_shown(&window);
                    } else {
                        // Xwayland waits for its `wl_surface.frame` callback before committing again. Deferring
                        // `release_shm` until `render::push_window` draws the frame sends `wl_buffer.release` together
                        // with `wl_callback.done` in one flush (avoiding a separate wakeup of `ri3-session` and
                        // Xwayland per frame) and avoids an extra renderer activation on the commit turn.
                        if window.is_x11()
                            && root == *surface
                            && !self.lock.locked
                            && outputs.iter().any(|o| self.backend.output_will_render(o))
                            && with_states(surface, |states| {
                                !states.cached_state.get::<SurfaceAttributes>().current().frame_callbacks.is_empty()
                            })
                        {
                            defer_shm_release = true;
                        }
                        for output in outputs {
                            self.damage_output(output);
                        }
                    }
                } else {
                    self.let_waited_draw(&window);
                    if self.screencast.is_casting() {
                        self.damage_casts();
                    }
                }
            } else if !crate::xwayland::is_managed_x11(&root) {
                let role = get_role(&root);
                if role == Some(CURSOR_IMAGE_ROLE) {
                    let active_cursor = matches!(
                        &self.backend,
                        crate::backend::Backend::Udev(u)
                            if matches!(&u.cursor_status, CursorImageStatus::Surface(s) if *s == root)
                    ) || matches!(&self.screencast.cursor_image, CursorImageStatus::Surface(s) if *s == root);
                    if active_cursor {
                        self.cursor_image_dirty |= self.draws_pointer();
                    }
                } else if role.is_some() {
                    self.needs_redraw = true;
                }
            }
        }
        // Also where nobody sees the window: kept until a frame draws it, a buffer the window drew into while hidden
        // would make it take another one for its next picture (GTK a new pool, foot a stale buffer it draws anew).
        if !defer_shm_release {
            self.backend.release_shm_buffers(surface);
        }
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
    type PointerFocus = PointerFocusTarget;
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
        self.set_cursor_image(image);
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, leds: LedState) {
        self.backend.update_leds(leds);
    }
}

impl SelectionHandler for Ri3 {
    type SelectionUserData = ();

    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
        if ty == SelectionTarget::Primary && !self.config.config.primary_selection {
            // An app that got the protocol before the config turned it off: it keeps its selection, X11 apps do not see it.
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

impl OutputHandler for Ri3 {
    fn output_bound(&mut self, output: Output, wl_output: WlOutput) {
        self.foreign_toplevels_output_bound(&output, &wl_output);
    }
}

impl FractionalScaleHandler for Ri3 {
    /// The scale of the output the surface's window, layer surface or popup is on (the first output until it is
    /// managed).
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let output = self.output_of_surface(&root).or_else(|| self.space.outputs().next().cloned());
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

    fn ack_configure(&mut self, surface: WlSurface, _configure: Configure) {
        self.waited_acked(&surface);
    }

    fn client_pong(&mut self, client: ShellClient) {
        self.toplevel_drag_pong(&client);
        if self.agent_name.is_some() {
            self.agent_client_pong(&client);
        }
    }

    fn client_destroyed(&mut self, client: ShellClient) {
        if self.agent_name.is_some() {
            self.agent_client_gone(&client);
        }
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        surface.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        add_pre_commit_hook::<Ri3, _>(surface.wl_surface(), |state, _, surface| state.before_toplevel_commit(surface));
        self.add_toplevel(Window::new_wayland_window(surface));
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.needs_refresh = true;
        self.agent_window_closed(&surface);
        self.remove_toplevel(&surface);
    }

    /// A menu that ends without its surface: the popups of its window are tidied up (`popups.cleanup()`).
    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.needs_refresh = true;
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

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        self.toplevel_fullscreen_request(&surface, true, output.as_ref().and_then(Output::from_resource));
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_fullscreen_request(&surface, false, None);
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        // Part of its window from now on: told the scale with it (`update_surface_scales`).
        self.scales_dirty = true;
        self.unconstrain_popup(&surface);
        if self.popups.track_popup(PopupKind::Xdg(surface.clone())).is_ok() {
            self.active_popups.push(surface.wl_surface().clone());
        }
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// Dragging a client-side titlebar: floating windows follow the pointer, like X11's `_NET_WM_MOVERESIZE` in i3.
    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        if let Some(con) = self.toplevel_con(&surface) {
            self.client_drag(con, false, Some(serial));
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        serial: Serial,
        _edges: xdg_toplevel::ResizeEdge,
    ) {
        if let Some(con) = self.toplevel_con(&surface) {
            self.client_drag(con, true, Some(serial));
        }
    }

    fn grab(&mut self, surface: PopupSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        self.grab_popup(surface, serial);
    }
}

impl XdgDecorationHandler for Ri3 {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        decorate(&toplevel);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        decorate(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        decorate(&toplevel);
    }

    fn decoration_destroyed(&mut self, _toplevel: ToplevelSurface) {}
}

/// Like i3, ri3 draws titlebars and borders itself.
fn decorate(toplevel: &ToplevelSurface) {
    toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
    // A window that is not there yet hears of it along with its place. Anything before that would tell one that comes
    // back after a restart that it is not fullscreen anymore.
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure();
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

// What `smithay::delegate_dispatch2!(Ri3)` does, with a look at each request first.
impl<I, U> Dispatch<I, U> for Ri3
where
    I: Resource + 'static,
    I::Request: 'static,
    U: Dispatch2<I, Ri3>,
{
    fn request(
        state: &mut Ri3,
        client: &Client,
        resource: &I,
        request: I::Request,
        data: &U,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        if state.answers_an_answered_size(client, resource, &request) {
            return;
        }
        if state.toplevel_drag_check_data_device(resource, &request) {
            return;
        }
        state.focus_before_new_keyboard(client, &request);
        data.request(state, client, resource, request, dhandle, data_init);
    }

    fn destroyed(state: &mut Ri3, client: ClientId, resource: &I, data: &U) {
        data.destroyed(state, client, resource);
    }
}

impl<I, U> GlobalDispatch<I, U> for Ri3
where
    I: Resource,
    U: GlobalDispatch2<I, Ri3>,
{
    fn bind(state: &mut Ri3, dhandle: &DisplayHandle, client: &Client, resource: New<I>, data: &U, data_init: &mut DataInit<'_, Ri3>) {
        data.bind(state, dhandle, client, resource, data_init);
    }

    fn can_view(client: Client, data: &U) -> bool {
        data.can_view(&client)
    }
}
