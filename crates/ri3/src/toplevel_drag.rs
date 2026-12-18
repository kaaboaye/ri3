//! `xdg-toplevel-drag-v1`: moving a window along with a drag-and-drop operation (detaching and reattaching browser tabs).
//!
//! While a drag with an attached toplevel is in progress, the attached window floats above other windows, follows the
//! pointer at the requested offset (and switches workspaces if the user moves to another output or workspace), and is
//! skipped when hit-testing drag targets so surfaces underneath receive drag offers.
//!
//! When the user drops the window outside an accepting drop target (such as empty workspace or another application),
//! the compositor emits `wl_data_source.dnd_drop_performed` before `wl_data_source.cancelled` (so the client keeps the
//! detached window rather than reverting it). After a drop, ri3 sends `xdg_wm_base.ping` to the attached window's
//! client and waits for `pong` before tiling it (so a client that absorbs and destroys the dragged window on
//! `wl_data_device.drop`, such as a browser's tab bar, causes zero intermediate layout changes). If the window is
//! still mapped once `pong` arrives, ri3 tiles it where i3 would place a new window under the pointer, unless it was
//! already floating before the drag. When the drag is cancelled without a drop (Escape, screen lock, restart),
//! `wl_data_source.cancelled` is emitted without `dnd_drop_performed` so the client reverts, and an existing window
//! dragged from a tile returns to its original workspace and sibling (or its previous floating position).

use std::any::Any;
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ri3_tree::{ConId, Owner, Rect};
use smithay::backend::input::ButtonState;
use smithay::input::dnd::{DnDGrab, DndAction, Source, SourceMetadata};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
    MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::xdg::toplevel_drag::v1::server::{
    xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
    xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, ObjectId};
use smithay::reexports::wayland_server::protocol::{
    wl_data_device::{self, WlDataDevice},
    wl_data_source::WlDataSource,
    wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::utils::{IsAlive, Logical, Point, SERIAL_COUNTER};
use smithay::wayland::shell::PingError;
use smithay::wayland::shell::xdg::ShellClient;
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::pointer_focus::PointerFocusTarget;
use crate::state::Ri3;
use crate::windows::Windows;

/// Fallback timeout if a client never answers `xdg_wm_base.ping` after a drop.
const DROP_PING_TIMEOUT: Duration = Duration::from_millis(250);

pub fn create_global(dh: &DisplayHandle) {
    dh.create_global::<Ri3, XdgToplevelDragManagerV1, _>(1, ManagerGlobal);
}

#[derive(Default)]
pub struct ToplevelDrag {
    /// `wl_data_source` objects already passed to `start_drag` or `set_selection`.
    used_sources: HashMap<ObjectId, WlDataSource>,
    /// `xdg_toplevel_drag_v1` state, keyed by its `wl_data_source` object id.
    drags: HashMap<ObjectId, DragEntry>,
    /// The `wl_data_source` object id of the currently running toplevel drag, if any.
    active: Option<ObjectId>,
    /// The `wl_data_source` id of the [`ToplevelDndGrab`] currently executing `button`/`unset`, so a replaced
    /// grab never ends a newer drag.
    ending_source: Option<ObjectId>,
    /// Deferred layout change after a drag ends (`dropped`/`cancelled` run while smithay holds the pointer lock).
    pending_end: Option<PendingEnd>,
    /// Dropped window waiting for `xdg_wm_base.pong` before tiling, so a client that destroys it in `drop`
    /// causes no intermediate relayout.
    pending_drop: Option<PendingDrop>,
}

enum PendingEnd {
    Drop { attached: Attached, location: Point<f64, Logical> },
    Cancel { attached: Attached },
}

struct PendingDrop {
    client: ShellClient,
    surface: WlSurface,
    location: Point<f64, Logical>,
    timer: Option<RegistrationToken>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragPhase {
    Created,
    Active,
    Ended,
}

struct DragEntry {
    manager: XdgToplevelDragManagerV1,
    source: WlDataSource,
    phase: DragPhase,
    attached: Option<Attached>,
    /// Shared with [`ToplevelDragSource`] so drop-over-empty-space emits `dnd_drop_performed` before `cancelled`.
    has_attached: Arc<AtomicBool>,
}

struct Attached {
    surface: WlSurface,
    offset: Point<i32, Logical>,
    /// Whether the window was already floating (or floated by rules) before the drag floated it.
    was_floating: bool,
    /// Whether the window was already managed before being attached.
    existed_before: bool,
    /// Previous floating rectangle, for reverting an existing floating window on cancel.
    revert_rect: Option<Rect>,
    /// Original workspace name and tiling sibling for reverting an existing tiled window on cancel.
    revert_workspace: Option<String>,
    revert_neighbor: Option<(ConId, bool)>,
}

/// Wraps a `WlDataSource` during a toplevel drag so releasing the mouse button with an attached toplevel
/// over a non-accepting target still emits `wl_data_source.dnd_drop_performed` before `wl_data_source.cancelled`.
pub struct ToplevelDragSource {
    inner: WlDataSource,
    dropping: Arc<AtomicBool>,
    has_attached: Arc<AtomicBool>,
}

impl IsAlive for ToplevelDragSource {
    fn alive(&self) -> bool {
        self.inner.alive()
    }
}

impl Source for ToplevelDragSource {
    fn is_client_local(&self, target: &dyn Any) -> bool {
        self.inner.is_client_local(target)
    }

    fn metadata(&self) -> Option<SourceMetadata> {
        self.inner.metadata()
    }

    fn accepted(&self, mime_type: Option<String>) {
        self.inner.accepted(mime_type);
    }

    fn choose_action(&self, action: DndAction) {
        self.inner.choose_action(action);
    }

    fn send(&self, mime_type: &str, fd: OwnedFd) {
        <WlDataSource as Source>::send(&self.inner, mime_type, fd);
    }

    fn drop_performed(&self) {
        self.inner.drop_performed();
    }

    fn cancel(&self) {
        if self.dropping.load(Ordering::Relaxed) && self.has_attached.load(Ordering::Relaxed) {
            self.inner.drop_performed();
        }
        self.inner.cancel();
    }

    fn finished(&self) {
        self.inner.finished();
    }
}

/// Wraps smithay's `DnDGrab` to distinguish a button-release drop from an external cancel (Escape, lock) and
/// identify which `wl_data_source` this grab belongs to.
pub struct ToplevelDndGrab {
    inner: DnDGrab<Ri3, ToplevelDragSource, PointerFocusTarget>,
    dropping: Arc<AtomicBool>,
    source_id: ObjectId,
}

impl ToplevelDndGrab {
    pub fn new(
        inner: DnDGrab<Ri3, ToplevelDragSource, PointerFocusTarget>,
        dropping: Arc<AtomicBool>,
        source_id: ObjectId,
    ) -> Self {
        Self { inner, dropping, source_id }
    }
}

impl PointerGrab<Ri3> for ToplevelDndGrab {
    fn motion(
        &mut self,
        data: &mut Ri3,
        handle: &mut PointerInnerHandle<'_, Ri3>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        self.inner.motion(data, handle, focus, event);
    }

    fn relative_motion(
        &mut self,
        data: &mut Ri3,
        handle: &mut PointerInnerHandle<'_, Ri3>,
        focus: Option<(PointerFocusTarget, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        self.inner.relative_motion(data, handle, focus, event);
    }

    fn button(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &ButtonEvent) {
        if event.state == ButtonState::Released && handle.current_pressed().is_empty() {
            self.dropping.store(true, Ordering::Relaxed);
        }
        let prev = data.toplevel_drag.ending_source.replace(self.source_id.clone());
        self.inner.button(data, handle, event);
        data.toplevel_drag.ending_source = prev;
    }

    fn axis(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, details: AxisFrame) {
        self.inner.axis(data, handle, details);
    }

    fn frame(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>) {
        self.inner.frame(data, handle);
    }

    fn gesture_swipe_begin(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GestureSwipeBeginEvent) {
        self.inner.gesture_swipe_begin(data, handle, event);
    }

    fn gesture_swipe_update(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GestureSwipeUpdateEvent) {
        self.inner.gesture_swipe_update(data, handle, event);
    }

    fn gesture_swipe_end(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GestureSwipeEndEvent) {
        self.inner.gesture_swipe_end(data, handle, event);
    }

    fn gesture_pinch_begin(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GesturePinchBeginEvent) {
        self.inner.gesture_pinch_begin(data, handle, event);
    }

    fn gesture_pinch_update(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GesturePinchUpdateEvent) {
        self.inner.gesture_pinch_update(data, handle, event);
    }

    fn gesture_pinch_end(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GesturePinchEndEvent) {
        self.inner.gesture_pinch_end(data, handle, event);
    }

    fn gesture_hold_begin(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GestureHoldBeginEvent) {
        self.inner.gesture_hold_begin(data, handle, event);
    }

    fn gesture_hold_end(&mut self, data: &mut Ri3, handle: &mut PointerInnerHandle<'_, Ri3>, event: &GestureHoldEndEvent) {
        self.inner.gesture_hold_end(data, handle, event);
    }

    fn start_data(&self) -> &GrabStartData<Ri3> {
        self.inner.start_data()
    }

    fn unset(&mut self, data: &mut Ri3) {
        let prev = data.toplevel_drag.ending_source.replace(self.source_id.clone());
        self.inner.unset(data);
        data.toplevel_drag.ending_source = prev;
    }
}

impl ToplevelDrag {
    /// The surface of the currently dragged toplevel, if any. Excluded from drag-target hit testing.
    pub fn attached_surface(&self) -> Option<&WlSurface> {
        let id = self.active.as_ref()?;
        let attached = self.drags.get(id)?.attached.as_ref()?;
        attached.surface.is_alive().then_some(&attached.surface)
    }

    /// Prepares the wrapped source for `source` without changing `active` yet, so `pointer.set_grab` can cancel
    /// any previously active drag before the new one becomes active.
    pub fn prepare(&self, source: &WlDataSource) -> Option<(ToplevelDragSource, Arc<AtomicBool>, ObjectId)> {
        let id = source.id();
        let entry = self.drags.get(&id)?;
        let dropping = Arc::new(AtomicBool::new(false));
        let wrapped = ToplevelDragSource {
            inner: source.clone(),
            dropping: dropping.clone(),
            has_attached: entry.has_attached.clone(),
        };
        Some((wrapped, dropping, id))
    }

    /// Marks the prepared toplevel drag active once `pointer.set_grab` has installed its grab.
    pub fn activate(&mut self, source_id: ObjectId) {
        let Some(entry) = self.drags.get_mut(&source_id) else { return };
        entry.phase = DragPhase::Active;
        entry.has_attached.store(entry.attached.is_some(), Ordering::Relaxed);
        self.active = Some(source_id);
    }

    /// Removes dead `wl_data_source` entries.
    pub fn prune(&mut self) {
        self.used_sources.retain(|_, s| s.is_alive());
        self.drags.retain(|id, entry| {
            if entry.source.is_alive() {
                true
            } else {
                if self.active.as_ref() == Some(id) {
                    self.active = None;
                }
                false
            }
        });
    }
}

impl Ri3 {
    /// Intercepts `wl_data_device.set_selection` and `start_drag` to enforce `xdg_toplevel_drag_manager_v1`'s
    /// `invalid_source` rule. Returns `true` if the request was rejected with a protocol error.
    pub fn toplevel_drag_check_data_device(&mut self, resource: &dyn Any, request: &dyn Any) -> bool {
        let (Some(device), Some(req)) = (resource.downcast_ref::<WlDataDevice>(), request.downcast_ref::<wl_data_device::Request>())
        else {
            return false;
        };
        match req {
            wl_data_device::Request::SetSelection { source: Some(source), .. } => {
                self.toplevel_drag.used_sources.insert(source.id(), source.clone());
                if let Some(entry) = self.toplevel_drag.drags.get(&source.id()) {
                    if entry.manager.is_alive() {
                        entry.manager.post_error(
                            xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                            "data_source used for toplevel drag cannot be used for selection",
                        );
                    } else {
                        device.post_error(
                            xdg_toplevel_drag_manager_v1::Error::InvalidSource as u32,
                            "data_source used for toplevel drag cannot be used for selection",
                        );
                    }
                    return true;
                }
            }
            wl_data_device::Request::StartDrag { source: Some(source), .. } => {
                self.toplevel_drag.used_sources.insert(source.id(), source.clone());
            }
            _ => {}
        }
        false
    }

    /// Called when a toplevel drag begins (`start_drag`) if a toplevel was already attached before starting.
    pub fn toplevel_drag_started(&mut self) {
        self.activate_attached_toplevel();
    }

    /// Called right after `manage_window` places a new window in the tree: if it is the attached toplevel of an
    /// active toplevel drag, float it and place it under the pointer.
    pub fn toplevel_drag_managed(&mut self, con: ConId, surface: &WlSurface) {
        let Some(active_id) = self.toplevel_drag.active.clone() else { return };
        let Some(entry) = self.toplevel_drag.drags.get_mut(&active_id) else { return };
        let Some(attached) = entry.attached.as_mut() else { return };
        if attached.surface != *surface {
            return;
        }
        let was_floating = self.tree.is_floating(con);
        attached.was_floating = was_floating;
        attached.existed_before = false;
        let offset = attached.offset;
        if !was_floating {
            self.tree.floating_enable(con, false, &Owner::User);
        }
        let pointer = self.seat.get_pointer().unwrap().current_location();
        self.move_dragged_con(con, offset, pointer);
    }

    /// Re-anchors the dragged toplevel to the pointer after its first buffer commit resized its floating container.
    pub fn reposition_dragged_toplevel(&mut self, con: ConId) {
        let Some((attached_con, offset)) = self.active_dragged_con() else { return };
        if attached_con != con {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap().current_location();
        self.move_dragged_con(con, offset, pointer);
    }

    /// Moves the attached toplevel to follow the pointer at `location`.
    pub fn toplevel_drag_motion(&mut self, location: Point<f64, Logical>) {
        let Some((con, offset)) = self.active_dragged_con() else { return };
        if self.move_dragged_con(con, offset, location) {
            self.apply_layout();
        }
    }

    /// Keeps an attached toplevel on the visible workspace if the user switched workspaces with a binding mid-drag,
    /// and applies any deferred drop/cancel layout change now that smithay's pointer lock is free.
    pub fn update_toplevel_drag(&mut self) {
        self.toplevel_drag.prune();
        if let Some(end) = self.toplevel_drag.pending_end.take() {
            match end {
                PendingEnd::Drop { attached, location } => {
                    self.start_pending_drop(attached, location);
                }
                PendingEnd::Cancel { attached } => {
                    if self.revert_cancelled_toplevel(attached) {
                        self.apply_layout();
                    }
                }
            }
        }
        let Some((con, offset)) = self.active_dragged_con() else { return };
        let pointer = self.seat.get_pointer().unwrap().current_location();
        if self.move_dragged_con(con, offset, pointer) {
            self.apply_layout();
        }
    }

    /// Sends `xdg_wm_base.ping` to the dropped window's client and defers tiling until `pong`, so a client that
    /// absorbs and destroys the dragged window on `wl_data_device.drop` triggers no intermediate layout change.
    fn start_pending_drop(&mut self, attached: Attached, location: Point<f64, Logical>) {
        if attached.was_floating || self.surface_con(&attached.surface).is_none() {
            return;
        }
        self.clear_pending_drop();
        let shell_client = self
            .xdg_shell_state
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == &attached.surface)
            .map(|t| t.client());
        let Some(client) = shell_client else { return };
        match client.send_ping(SERIAL_COUNTER.next_serial()) {
            Ok(()) | Err(PingError::PingAlreadyPending(_)) => {
                let timer = self
                    .loop_handle
                    .insert_source(Timer::from_duration(DROP_PING_TIMEOUT), |_, _, state| {
                        state.finish_pending_drop();
                        TimeoutAction::Drop
                    })
                    .ok();
                self.toplevel_drag.pending_drop = Some(PendingDrop {
                    client,
                    surface: attached.surface,
                    location,
                    timer,
                });
            }
            Err(PingError::DeadSurface) => {}
        }
    }

    /// Called from [`XdgShellHandler::client_pong`]: if we were waiting on this client after a toplevel drop,
    /// tile the window now if it is still mapped.
    pub fn toplevel_drag_pong(&mut self, client: &ShellClient) {
        if self.toplevel_drag.pending_drop.as_ref().is_some_and(|p| p.client == *client) {
            self.finish_pending_drop();
        }
    }

    fn finish_pending_drop(&mut self) {
        let Some(pending) = self.toplevel_drag.pending_drop.take() else { return };
        if let Some(timer) = pending.timer {
            self.loop_handle.remove(timer);
        }
        if let Some(con) = self.surface_con(&pending.surface) {
            let (x, y) = (pending.location.x.floor() as i32, pending.location.y.floor() as i32);
            self.tree.tile_at(con, x, y, &Owner::User);
            self.apply_layout();
        }
    }

    fn clear_pending_drop(&mut self) {
        if let Some(pending) = self.toplevel_drag.pending_drop.take()
            && let Some(timer) = pending.timer
        {
            self.loop_handle.remove(timer);
        }
    }

    fn revert_cancelled_toplevel(&mut self, attached: Attached) -> bool {
        if !attached.existed_before {
            return false;
        }
        let Some(con) = self.surface_con(&attached.surface) else { return false };
        if attached.was_floating {
            if let Some(rect) = attached.revert_rect
                && let Some(fc) = self.tree.floating_con_of(con)
            {
                self.tree.floating_revert(fc, rect);
                return true;
            }
            false
        } else {
            self.tree
                .tile_back(con, attached.revert_workspace.as_deref(), attached.revert_neighbor, &Owner::User)
        }
    }

    /// Reverts any in-progress toplevel drag right before `restart::leave()` saves the tree, so a hot restart
    /// mid-drag does not leave a temporarily-floated window floating in the successor.
    pub fn cancel_active_toplevel_drag_for_restart(&mut self) {
        let mut changed = false;
        if let Some(active_id) = self.toplevel_drag.active.take()
            && let Some(entry) = self.toplevel_drag.drags.get_mut(&active_id)
        {
            entry.phase = DragPhase::Ended;
            entry.has_attached.store(false, Ordering::Relaxed);
            if let Some(attached) = entry.attached.take() {
                changed |= self.revert_cancelled_toplevel(attached);
            }
        }
        if let Some(end) = self.toplevel_drag.pending_end.take() {
            match end {
                PendingEnd::Cancel { attached } => changed |= self.revert_cancelled_toplevel(attached),
                PendingEnd::Drop { attached, location } => {
                    if !attached.was_floating
                        && let Some(con) = self.surface_con(&attached.surface)
                    {
                        let (x, y) = (location.x.floor() as i32, location.y.floor() as i32);
                        changed |= self.tree.tile_at(con, x, y, &Owner::User);
                    }
                }
            }
        }
        if self.toplevel_drag.pending_drop.is_some() {
            self.finish_pending_drop();
        }
        if changed {
            let usable = self.usable_areas();
            self.tree.render(&usable);
        }
    }

    /// Detaches a toplevel when it is unmapped or destroyed.
    pub fn toplevel_drag_unmapped(&mut self, surface: &WlSurface) {
        if self.toplevel_drag.pending_drop.as_ref().is_some_and(|p| p.surface == *surface) {
            self.clear_pending_drop();
        }
        for entry in self.toplevel_drag.drags.values_mut() {
            if entry.attached.as_ref().is_some_and(|a| a.surface == *surface) {
                entry.attached = None;
                entry.has_attached.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Finishes an active toplevel drag on drop.
    /// Runs while smithay holds the pointer lock, so layout updates are deferred to [`Ri3::update_toplevel_drag`].
    pub fn toplevel_drag_dropped(&mut self, location: Point<f64, Logical>) {
        let Some(active_id) = self.take_ending_active_drag() else { return };
        let Some(entry) = self.toplevel_drag.drags.get_mut(&active_id) else { return };
        entry.phase = DragPhase::Ended;
        entry.has_attached.store(false, Ordering::Relaxed);
        if let Some(attached) = entry.attached.take() {
            self.toplevel_drag.pending_end = Some(PendingEnd::Drop { attached, location });
        }
    }

    /// Finishes an active toplevel drag on cancellation (Escape, lock, source gone).
    /// Runs while smithay holds the pointer lock, so layout updates are deferred to [`Ri3::update_toplevel_drag`].
    pub fn toplevel_drag_cancelled(&mut self) {
        let Some(active_id) = self.take_ending_active_drag() else { return };
        let Some(entry) = self.toplevel_drag.drags.get_mut(&active_id) else { return };
        entry.phase = DragPhase::Ended;
        entry.has_attached.store(false, Ordering::Relaxed);
        if let Some(attached) = entry.attached.take() {
            self.toplevel_drag.pending_end = Some(PendingEnd::Cancel { attached });
        }
    }

    fn take_ending_active_drag(&mut self) -> Option<ObjectId> {
        if let Some(ending) = self.toplevel_drag.ending_source.as_ref() {
            if self.toplevel_drag.active.as_ref() == Some(ending) {
                return self.toplevel_drag.active.take();
            }
            return None;
        }
        self.toplevel_drag.active.take()
    }

    /// Floats and positions an already-managed attached toplevel when the drag starts or `attach` arrives mid-drag.
    fn activate_attached_toplevel(&mut self) {
        let Some(active_id) = self.toplevel_drag.active.clone() else { return };
        let (surface, offset) = {
            let Some(entry) = self.toplevel_drag.drags.get(&active_id) else { return };
            let Some(attached) = entry.attached.as_ref() else { return };
            (attached.surface.clone(), attached.offset)
        };
        let Some(con) = self.surface_con(&surface) else { return };
        let was_floating = self.tree.is_floating(con);
        let revert_rect = if was_floating { self.tree.floating_con_of(con).map(|fc| self.tree.get(fc).rect) } else { None };
        let (revert_workspace, revert_neighbor) =
            if was_floating { (None, None) } else { self.tree.tiling_location(con) };
        let current_size = self.tree.get(con).window_rect;
        if let Some(entry) = self.toplevel_drag.drags.get_mut(&active_id)
            && let Some(attached) = entry.attached.as_mut()
        {
            attached.was_floating = was_floating;
            attached.existed_before = true;
            attached.revert_rect = revert_rect;
            attached.revert_workspace = revert_workspace;
            attached.revert_neighbor = revert_neighbor;
        }
        if !was_floating && self.tree.floating_enable(con, false, &Owner::User) {
            self.tree.floating_resize_window(con, current_size.width, current_size.height);
        }
        let pointer = self.seat.get_pointer().unwrap().current_location();
        self.move_dragged_con(con, offset, pointer);
        self.apply_layout();
    }

    fn active_dragged_con(&self) -> Option<(ConId, Point<i32, Logical>)> {
        let id = self.toplevel_drag.active.as_ref()?;
        let attached = self.toplevel_drag.drags.get(id)?.attached.as_ref()?;
        let con = self.surface_con(&attached.surface)?;
        Some((con, attached.offset))
    }

    fn surface_con(&self, surface: &WlSurface) -> Option<ConId> {
        let window = self.windows.find_by_surface(surface)?;
        Windows::id_of(&window).and_then(|id| self.tree.find_window(id))
    }

    fn move_dragged_con(&mut self, con: ConId, offset: Point<i32, Logical>, pointer: Point<f64, Logical>) -> bool {
        let (cx, cy) = (pointer.x.round() as i32, pointer.y.round() as i32);
        let (wx, wy) = (cx - offset.x, cy - offset.y);
        self.tree.floating_move_window_to(con, wx, wy, cx, cy, &Owner::User)
    }
}

pub struct ManagerGlobal;
pub struct ManagerData;
pub struct ToplevelDragData {
    source_id: ObjectId,
}

impl GlobalDispatch2<XdgToplevelDragManagerV1, Ri3> for ManagerGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, ManagerData);
    }
}

impl Dispatch2<XdgToplevelDragManagerV1, Ri3> for ManagerData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        manager: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } = request else { return };
        state.toplevel_drag.prune();
        let source_id = data_source.id();
        if state.toplevel_drag.used_sources.contains_key(&source_id) || state.toplevel_drag.drags.contains_key(&source_id) {
            manager.post_error(
                xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                "data_source already used",
            );
            return;
        }
        let _drag = data_init.init(id, ToplevelDragData { source_id: source_id.clone() });
        state.toplevel_drag.drags.insert(
            source_id,
            DragEntry {
                manager: manager.clone(),
                source: data_source,
                phase: DragPhase::Created,
                attached: None,
                has_attached: Arc::new(AtomicBool::new(false)),
            },
        );
    }
}

impl Dispatch2<XdgToplevelDragV1, Ri3> for ToplevelDragData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Destroy => {
                if state.toplevel_drag.drags.get(&self.source_id).is_some_and(|e| e.phase == DragPhase::Active) {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::OngoingDrag,
                        "xdg_toplevel_drag_v1 destroyed while drag is ongoing",
                    );
                    return;
                }
                state.toplevel_drag.drags.remove(&self.source_id);
            }
            xdg_toplevel_drag_v1::Request::Attach { toplevel, x_offset, y_offset } => {
                let surface = state
                    .xdg_shell_state
                    .toplevel_surfaces()
                    .iter()
                    .find(|t| t.xdg_toplevel() == &toplevel)
                    .map(|t| t.wl_surface().clone());
                let Some(surface) = surface else { return };
                let Some(entry) = state.toplevel_drag.drags.get_mut(&self.source_id) else { return };
                if entry.attached.as_ref().is_some_and(|a| a.surface.is_alive()) {
                    resource.post_error(
                        xdg_toplevel_drag_v1::Error::ToplevelAttached,
                        "a toplevel is already attached to this drag",
                    );
                    return;
                }
                if entry.phase == DragPhase::Ended {
                    return;
                }
                entry.attached = Some(Attached {
                    surface,
                    offset: Point::from((x_offset, y_offset)),
                    was_floating: false,
                    existed_before: false,
                    revert_rect: None,
                    revert_workspace: None,
                    revert_neighbor: None,
                });
                entry.has_attached.store(true, Ordering::Relaxed);
                if entry.phase == DragPhase::Active {
                    state.activate_attached_toplevel();
                }
            }
            _ => {}
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: ClientId, _resource: &XdgToplevelDragV1) {
        if state.toplevel_drag.active.as_ref() == Some(&self.source_id) {
            state.toplevel_drag.active = None;
        }
        state.toplevel_drag.drags.remove(&self.source_id);
    }
}
