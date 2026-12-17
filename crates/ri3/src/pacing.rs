//! When clients' next pictures may come: `fifo-v1` and `commit-timing-v1`, which Mesa's Vulkan (FIFO presentation)
//! and SDL 3 use instead of waiting for frame callbacks, so that a game or video goes on at the monitor's pace without
//! the client blocking on it.
//!
//! - fifo: a picture that waits for the previous one's barrier comes once that one was shown. Barriers are let go where
//!   frame callbacks are sent: with every frame of the output a surface is on, and once a second for surfaces nobody
//!   can see (another workspace, a background tab, a locked screen), so a hidden game costs almost nothing and never
//!   hangs.
//! - commit-timing: a picture with a time comes in the frame before that time; a timer wakes ri3 for it, whatever else
//!   is drawn meanwhile.
//!
//! smithay holds the pictures back; this module only decides when they may come.

use std::time::Duration;

use smithay::desktop::layer_map_for_output;
use smithay::desktop::utils::with_surfaces_surface_tree;
use smithay::output::Output;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource, Weak};
use smithay::utils::{Monotonic, Time};
use smithay::wayland::commit_timing::{
    CommitTimerBarrierStateUserData, CommitTimerStateUserData, CommitTimingManagerState,
};
use smithay::wayland::compositor::{CompositorHandler, SurfaceData, with_states};
use smithay::wayland::fifo::{FifoBarrierCachedState, FifoManagerState};

use crate::state::Ri3;

/// How long before its time a picture is let in, when the monitor's refresh is unknown.
const DEFAULT_FRAME: Duration = Duration::from_micros(16_667);

pub struct Pacing {
    _fifo: FifoManagerState,
    _commit_timing: CommitTimingManagerState,
    /// Surfaces with pictures that wait for their time.
    timed: Vec<Weak<WlSurface>>,
    /// The timer for the earliest of those, and when it fires.
    wake: Option<(RegistrationToken, Duration)>,
}

impl Pacing {
    pub fn new(dh: &DisplayHandle) -> Pacing {
        Pacing {
            _fifo: FifoManagerState::new::<Ri3>(dh),
            _commit_timing: CommitTimingManagerState::new::<Ri3>(dh),
            timed: Vec::new(),
            wake: None,
        }
    }
}

/// Lets go of the barrier the surface's last shown picture set. Returns whether there was one.
fn release_fifo(states: &SurfaceData) -> bool {
    let barrier = states.cached_state.get::<FifoBarrierCachedState>().current().barrier.take();
    barrier.inspect(|b| b.signal()).is_some()
}

impl Ri3 {
    /// The pictures shown on `output` are on the monitor: the next ones of their surfaces may come (fifo).
    pub fn release_fifo_on(&self, output: &Output) {
        let mut clients = Vec::new();
        let mut each = |surface: &WlSurface, states: &SurfaceData| {
            if release_fifo(states) {
                clients.extend(surface.client());
            }
        };
        if self.lock.locked {
            if let Some(lock) = self.lock.surface(output) {
                with_surfaces_surface_tree(lock.wl_surface(), &mut each);
            }
        } else {
            for window in self.space.elements().filter(|w| self.space.outputs_for_element(w).contains(output)) {
                window.with_surfaces(&mut each);
            }
            for layer in layer_map_for_output(output).layers() {
                layer.with_surfaces(&mut each);
            }
        }
        self.clear_blockers(clients);
    }

    /// The same for what nobody can see, once in a while (see [`crate::frames`]).
    pub fn release_hidden_fifo(&self, hidden: impl Iterator<Item = WlSurface>) {
        let mut clients = Vec::new();
        for surface in hidden {
            with_surfaces_surface_tree(&surface, |surface, states| {
                if release_fifo(states) {
                    clients.extend(surface.client());
                }
            });
        }
        self.clear_blockers(clients);
    }

    /// Pictures that waited for a barrier are taken in, right after this round of events.
    fn clear_blockers(&self, mut clients: Vec<Client>) {
        if clients.is_empty() {
            return;
        }
        clients.dedup_by_key(|c| c.id());
        self.loop_handle.insert_idle(move |state| {
            let dh = state.display_handle.clone();
            for client in clients {
                state.client_compositor_state(&client).blocker_cleared(state, &dh);
            }
        });
    }

    /// Runs before every commit, ahead of smithay's own hook that holds a picture with a time back: arms the timer for
    /// that time.
    pub fn commit_timing(&mut self, surface: &WlSurface) {
        let timestamp = with_states(surface, |states| {
            states.data_map.get::<CommitTimerStateUserData>().and_then(|state| state.borrow().timestamp)
        });
        let Some(timestamp) = timestamp else { return };
        if !self.pacing.timed.iter().any(|s| s.upgrade().is_ok_and(|s| s == *surface)) {
            self.pacing.timed.push(surface.downgrade());
        }
        self.wake_for(Duration::from(Time::<Monotonic>::from(timestamp)));
    }

    /// The monitors' frame: a picture is let in this long before its time.
    fn frame_period(&self) -> Duration {
        let refresh = self.space.outputs().filter_map(|o| o.current_mode()).map(|m| m.refresh).max().unwrap_or(0);
        if refresh > 0 { Duration::from_nanos(1_000_000_000_000 / refresh as u64) } else { DEFAULT_FRAME }
    }

    /// Makes sure ri3 wakes up a frame before `time`.
    fn wake_for(&mut self, time: Duration) {
        let at = time.saturating_sub(self.frame_period());
        if let Some((token, scheduled)) = self.pacing.wake {
            if scheduled <= at {
                return;
            }
            self.loop_handle.remove(token);
            self.pacing.wake = None;
        }
        let now = Duration::from(self.protocols.clock.now());
        let timer = Timer::from_duration(at.saturating_sub(now));
        let token = self.loop_handle.insert_source(timer, |_, _, state| {
            state.pacing.wake = None;
            state.let_timed_pictures_in();
            TimeoutAction::Drop
        });
        self.pacing.wake = token.ok().map(|token| (token, at));
    }

    /// Lets in every picture whose time falls before the end of the next frame, and waits for the next one.
    fn let_timed_pictures_in(&mut self) {
        let deadline = Time::<Monotonic>::from(Duration::from(self.protocols.clock.now()) + self.frame_period());
        let mut clients = Vec::new();
        let mut next = None::<Duration>;
        self.pacing.timed.retain(|weak| {
            let Ok(surface) = weak.upgrade() else { return false };
            let (signalled, later) = with_states(&surface, |states| {
                let Some(barriers) = states.data_map.get::<CommitTimerBarrierStateUserData>() else { return (false, None) };
                let mut barriers = barriers.lock().unwrap();
                (barriers.signal_until(deadline), barriers.next_deadline())
            });
            if signalled {
                clients.extend(surface.client());
            }
            if let Some(later) = later {
                let later = Duration::from(Time::<Monotonic>::from(later));
                next = Some(next.map_or(later, |n| n.min(later)));
            }
            later.is_some()
        });
        self.clear_blockers(clients);
        if let Some(next) = next {
            self.wake_for(next);
        }
    }
}
