//! Screen locking and idle: `ext-session-lock-v1` (swaylock), `ext-idle-notify-v1` (swayidle) and
//! `idle-inhibit-unstable-v1` (video players keep the screen on).
//!
//! While the session is locked every output shows its lock surface, or black until the locker gave it one
//! (outputs plugged in while locked too). Nothing else is drawn, screenshots and screencopy see the same, the
//! keyboard goes to the lock surface and no key or mouse binding runs. The session stays locked until the
//! locker unlocks it through the protocol: if the locker dies, ri3 keeps showing black and accepts a new
//! locker (run `swaylock` again, e.g. `ri3-msg exec swaylock` from another VT or over ssh).
//!
//! The locker is told the session is locked once every output has drawn a frame without the desktop.

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::input::Seat;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, Resource};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::wayland::compositor::get_parent;
use smithay::wayland::idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState};
use smithay::wayland::idle_notify::{IdleNotifierHandler, IdleNotifierState};
use smithay::wayland::session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker};

use crate::focus::KeyboardFocusTarget;
use crate::render::OutputElements;
use crate::state::Ri3;

pub struct Lock {
    manager: SessionLockManagerState,
    /// The session is locked: from the lock request until the locker unlocks it (a dead locker keeps it locked).
    pub locked: bool,
    /// The lock object of the locker in charge, while it lives.
    locker: Option<ExtSessionLockV1>,
    /// A lock request waiting for every output to draw a locked frame, and the outputs that did.
    pending: Option<(SessionLocker, Vec<Output>)>,
    /// Lock surfaces with the output they cover.
    surfaces: Vec<(Output, LockSurface)>,
    pub idle: IdleNotifierState<Ri3>,
    /// Last time `idle.notify_activity` was called, to avoid re-arming calloop timers 1000 times/s on mouse motion.
    last_activity: Option<std::time::Instant>,
    _inhibit_manager: IdleInhibitManagerState,
    /// Surfaces with an idle inhibitor; they inhibit while they are visible.
    inhibitors: Vec<WlSurface>,
}

impl Lock {
    pub fn new(dh: &DisplayHandle, loop_handle: smithay::reexports::calloop::LoopHandle<'static, Ri3>) -> Lock {
        Lock {
            manager: SessionLockManagerState::new::<Ri3, _>(dh, |c| crate::security::may(c, crate::security::Capability::Lock)),
            locked: false,
            locker: None,
            pending: None,
            surfaces: Vec::new(),
            idle: IdleNotifierState::new(dh, loop_handle),
            last_activity: None,
            _inhibit_manager: IdleInhibitManagerState::new::<Ri3>(dh),
            inhibitors: Vec::new(),
        }
    }

    /// Whether what the monitors show now may stay when this ri3 ends: not the desktop while the session is about to
    /// be locked.
    pub fn allows_picture(&self) -> bool {
        !self.locked || self.pending.is_none()
    }

    /// The lock surface covering `output`.
    pub fn surface(&self, output: &Output) -> Option<&LockSurface> {
        self.surfaces.iter().find(|(o, s)| o == output && s.alive()).map(|(_, s)| s)
    }

    /// Elements for `output` while locked: its lock surface, or nothing (the background is black).
    pub fn output_elements<R>(&self, renderer: &mut R, output: &Output) -> Vec<OutputElements<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Clone + 'static,
    {
        let Some(surface) = self.surface(output) else { return Vec::new() };
        let scale = output.current_scale().fractional_scale();
        let elements: Vec<WaylandSurfaceRenderElement<R>> =
            render_elements_from_surface_tree(renderer, surface.wl_surface(), (0, 0), scale, 1.0, Kind::Unspecified);
        elements.into_iter().map(OutputElements::Surface).collect()
    }
}

impl SessionLockHandler for Ri3 {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock.manager
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.lock.locker.as_ref().is_some_and(|l| l.is_alive()) || self.lock.pending.is_some() {
            tracing::warn!("a second screen locker was refused: the session is already locked");
            return; // Dropping the confirmation tells the client it did not get the lock.
        }
        let lock = confirmation.ext_session_lock().clone();
        // Surfaces of a dead locker are gone with it.
        self.lock.surfaces.retain(|(_, s)| s.alive());
        self.lock.locker = Some(lock);
        if self.lock.locked {
            // Taking over from a locker that died: the screen is already locked.
            tracing::info!("new screen locker took over");
            confirmation.lock();
            return;
        }
        tracing::info!("locking the session");
        // Release remote-held keys/buttons/touches while still unlocked so modifiers and grabs clear cleanly
        // without forwarding anything to the lock screen or firing `--release` bindings.
        self.remote_desktop_release_all();
        self.lock.locked = true;
        self.lock.pending = Some((confirmation, Vec::new()));
        // Should ri3 crash, the next one must not show the desktop.
        self.save();
        self.cancel_mouse_drag();
        self.release_shortcuts();
        self.deactivate_input_capture(true);
        self.suspend_questions();
        self.lock_input();
        self.arm_hidden_frames();
        self.needs_redraw = true;
        self.confirm_lock();
        self.tell_desktop();
    }

    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.lock.locked = false;
        self.lock.locker = None;
        self.lock.pending = None;
        self.lock.surfaces.clear();
        self.tell_desktop();
        // The keyboard goes back to the tree's focus, the pointer to what is under it.
        self.windows.keyboard_focus = None;
        self.apply_layout();
        self.refresh_pointer_focus();
        self.needs_redraw = true;
        self.ask_next();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        let Some(output) = Output::from_resource(&output) else { return };
        if self.lock.locker.as_ref() != Some(surface.ext_session_lock()) {
            return;
        }
        configure_lock_surface(&surface, &output);
        self.lock.surfaces.retain(|(o, s)| o != &output && s.alive());
        self.lock.surfaces.push((output, surface));
        self.update_keyboard_focus();
        self.needs_redraw = true;
    }
}

/// Sizes a lock surface to cover its output.
fn configure_lock_surface(surface: &LockSurface, output: &Output) {
    let Some(size) = output_logical_size(output) else { return };
    surface.with_pending_state(|state| state.size = Some((size.0 as u32, size.1 as u32).into()));
}

fn output_logical_size(output: &Output) -> Option<(i32, i32)> {
    let mode = output.current_mode()?;
    let size = output.current_transform().transform_size(mode.size).to_f64().to_logical(output.current_scale().fractional_scale());
    Some((size.w.round() as i32, size.h.round() as i32))
}

impl Ri3 {
    /// `output` shows a frame drawn with the session locked.
    pub fn lock_frame_done(&mut self, output: &Output) {
        let Some((_, drawn)) = self.lock.pending.as_mut() else { return };
        if !drawn.contains(output) {
            drawn.push(output.clone());
        }
        self.confirm_lock();
    }

    /// Tells the locker the session is locked once no output shows the desktop: each drew a locked frame, or
    /// shows nothing of ri3 at all (turned off, or another VT is active).
    pub fn confirm_lock(&mut self) {
        let Some((_, drawn)) = &self.lock.pending else { return };
        if self.space.outputs().all(|o| drawn.contains(o) || self.is_blank(o))
            && let Some((locker, _)) = self.lock.pending.take()
        {
            tracing::info!("session locked");
            locker.lock();
            self.save_soon();
        }
    }

    /// Keeps lock surfaces the size of their outputs (after mode or scale changes). Runs after every dispatch.
    pub fn lock_sync_outputs(&mut self) {
        if !self.lock.locked {
            return;
        }
        for (output, surface) in &self.lock.surfaces {
            let Some(size) = output_logical_size(output) else { continue };
            let current = surface.with_pending_state(|s| s.size);
            if current.map(|s| (s.w as i32, s.h as i32)) != Some(size) {
                configure_lock_surface(surface, output);
                surface.send_configure();
            }
        }
    }

    pub fn lock_surface(&self, output: &Output) -> Option<&LockSurface> {
        self.lock.surface(output)
    }

    /// While locked, the keyboard target: the lock surface of the focused output, else any lock surface, else
    /// nothing. `None` when not locked.
    pub fn lock_keyboard_focus(&self) -> Option<Option<KeyboardFocusTarget>> {
        if !self.lock.locked {
            return None;
        }
        let surface = self
            .focused_output()
            .and_then(|o| self.lock.surface(&o).cloned())
            .or_else(|| self.lock.surfaces.iter().find(|(_, s)| s.alive()).map(|(_, s)| s.clone()));
        Some(surface.map(|s| KeyboardFocusTarget::Surface(s.wl_surface().clone())))
    }

    /// While locked, what is under the pointer: only lock surfaces. `None` when not locked.
    pub fn lock_surface_under(&self, pos: Point<f64, Logical>) -> Option<Option<(WlSurface, Point<f64, Logical>)>> {
        if !self.lock.locked {
            return None;
        }
        let Some(output) = self.space.output_under(pos).next() else { return Some(None) };
        let Some(origin) = self.space.output_geometry(output).map(|g| g.loc.to_f64()) else { return Some(None) };
        let Some(surface) = self.lock.surface(output) else { return Some(None) };
        let hit = smithay::desktop::utils::under_from_surface_tree(
            surface.wl_surface(),
            pos - origin,
            (0, 0),
            smithay::desktop::WindowSurfaceType::ALL,
        )
        .map(|(s, loc)| (s, loc.to_f64() + origin));
        Some(hit)
    }

    /// Takes input away from everything but the locker: ends pointer grabs (drags, DnD), moves the keyboard.
    fn lock_input(&mut self) {
        self.dismiss_popups();
        let pointer = self.seat.get_pointer().unwrap();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), smithay::backend::input::InputTime::now());
        }
        if self.seat.get_touch().is_some_and(|t| t.is_grabbed()) {
            self.touch_cancel();
        }
        self.update_keyboard_focus();
        self.refresh_pointer_focus();
    }

    /// Sends the pointer focus again for the current position (after what is under it changed).
    pub fn refresh_pointer_focus(&mut self) {
        // While ri3 itself moves or resizes a window with the mouse, no client sees the pointer, as under i3's grab: each
        // layout of the drag gave it back to the window under it, which got an enter and a leave at every mouse event.
        if self.mouse_dragging() {
            return;
        }
        let pointer = self.seat.get_pointer().unwrap();
        let location = pointer.current_location();
        let under = self.pointer_target_under(location);
        let time = smithay::backend::input::InputTime::now();
        let event = smithay::input::pointer::MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time };
        pointer.motion(self, under, &event);
        pointer.frame(self);
    }

    /// Recomputes whether a visible window inhibits idle. Runs after every dispatch.
    pub fn update_idle_inhibit(&mut self) {
        if self.lock.inhibitors.is_empty() && !self.desktop.stay_awake && !self.lock.idle.is_inhibited() {
            return;
        }
        self.lock.inhibitors.retain(|s| s.is_alive());
        // Nothing of an app is visible behind the lock screen, so a paused movie does not keep the monitor on.
        let inhibited = !self.lock.locked && (self.desktop.stay_awake || self.lock.inhibitors.iter().any(|surface| {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            self.space.elements().any(|w| w.wl_surface().is_some_and(|s| *s == root))
                || self.space.outputs().any(|o| {
                    smithay::desktop::layer_map_for_output(o)
                        .layer_for_surface(&root, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                        .is_some()
                })
        }));
        if inhibited != self.lock.idle.is_inhibited() {
            tracing::debug!(inhibited, "idle inhibition changed");
            self.lock.idle.set_is_inhibited(inhibited);
        }
    }

    /// The user did something: idle timers start over, and monitors that are all off turn on again like X's DPMS
    /// does. Releases do not `wake` them, so a key binding that turns the monitors off is not undone by letting go
    /// of its keys.
    pub fn user_activity(&mut self, wake: bool) {
        let now = std::time::Instant::now();
        if self.lock.last_activity.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_millis(200)) {
            self.lock.last_activity = Some(now);
            let seat: Seat<Ri3> = self.seat.clone();
            self.lock.idle.notify_activity(&seat);
        }
        if wake {
            self.wake_outputs();
        }
    }
}

impl IdleNotifierHandler for Ri3 {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.lock.idle
    }
}

impl IdleInhibitHandler for Ri3 {
    fn inhibit(&mut self, surface: WlSurface) {
        self.lock.inhibitors.push(surface);
        self.update_idle_inhibit();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.lock.inhibitors.retain(|s| *s != surface);
        self.update_idle_inhibit();
    }
}

use smithay::wayland::seat::WaylandFocus;
