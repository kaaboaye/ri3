//! When frames are drawn and when clients may draw theirs (frame callbacks). Real monitors have their own pace, see
//! [`crate::backend::udev`].

use std::time::{Duration, Instant};

use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{Window, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, Monotonic};
use smithay::wayland::seat::WaylandFocus;

use crate::backend::Backend;
use crate::layout::AnswerWait;
use crate::state::Ri3;

/// Shortest time between two frames of the headless and nested backends (60 Hz).
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// How often hidden windows get frame callbacks.
pub const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct FrameClock {
    pub last_action: Option<Duration>,
    /// A render of headless or nested outputs is scheduled for this time.
    scheduled: Option<(RegistrationToken, Instant)>,
    last_render: Option<Instant>,
    /// The last render that changed the picture.
    last_change: Option<Instant>,
    /// The 1 Hz timer that sends frame callbacks to hidden windows is running.
    hidden_armed: bool,
}

impl FrameClock {
    pub fn is_scheduled(&self) -> bool {
        self.scheduled.is_some()
    }
}

/// The time in frame callbacks: the system's monotonic clock, like in other compositors, so it also goes on over
/// a restart.
pub fn frame_time() -> Duration {
    Clock::<Monotonic>::new().now().into()
}

impl Ri3 {
    /// Headless and nested outputs have no vblank: render once something changed, at most once per frame
    /// interval. Nothing changes → no wakeups. A new layout does not wait for a frame that showed nothing new, as it
    /// does not on a monitor.
    pub fn schedule_render(&mut self) {
        if self.layouts.holds_frames() {
            return; // Drawn when the layout is shown.
        }
        let clock = &mut self.frame_clock;
        let last = if std::mem::take(&mut self.layout_changed) { clock.last_change } else { clock.last_render };
        let now = Instant::now();
        let due = last.map_or(now, |at| (at + FRAME_INTERVAL).max(now));
        if due <= now {
            if let Some((token, _)) = clock.scheduled.take() {
                self.loop_handle.remove(token);
            }
            self.render();
            return;
        }
        if let Some((token, at)) = clock.scheduled.take() {
            if at <= due {
                clock.scheduled = Some((token, at));
                return;
            }
            self.loop_handle.remove(token);
        }
        let token = self.loop_handle.insert_source(Timer::from_deadline(due), |_, _, state| {
            state.frame_clock.scheduled = None;
            if !state.layouts.holds_frames() {
                state.render();
            }
            TimeoutAction::Drop
        });
        self.frame_clock.scheduled = token.ok().map(|token| (token, due));
    }

    /// How long a new layout may wait for windows on the monitor named `output` to draw a new focus (see
    /// `crate::layout`). `None`: not at all.
    pub fn answer_wait(&self, now: Instant, output: Option<&str>) -> Option<AnswerWait> {
        let configured = self.layouts.answer_time;
        if configured.is_some_and(|time| time.is_zero()) {
            return None;
        }
        // Where a frame is shown as soon as it is drawn, waiting makes it come later. Without waiting, what the windows
        // draw comes with the next refresh, on average half a refresh after they drew it: waiting is worth that much.
        match &self.backend {
            Backend::Headless(_) | Backend::Nested(_) | Backend::Winit(_) => {
                let worth = configured.unwrap_or(FRAME_INTERVAL / 2);
                Some(AnswerWait { until: now + worth, costs: true, worth })
            }
            Backend::Udev(_) => {
                let action = self.frame_clock.last_action.filter(|_| self.config.config.tearing_on_input);
                let clock = frame_time();
                let (deadline, at_once, refresh) = self.udev_frame_deadline(action, clock, output)?;
                let worth = configured.unwrap_or(refresh / 2);
                let deadline = deadline.map(|deadline| now + deadline.saturating_sub(clock));
                let until = if at_once { deadline.map_or(now + worth, |d| d.min(now + worth)) } else { deadline? };
                Some(AnswerWait { until, costs: at_once, worth })
            }
        }
    }

    /// Renders all outputs and sends frame callbacks.
    pub fn render(&mut self) {
        self.frame_clock.last_render = Some(Instant::now());
        if tracing::enabled!(target: "ri3::frames", tracing::Level::DEBUG) {
            tracing::debug!(target: "ri3::frames", torn = self.layout_is_torn(), "frame");
        }
        let (mut scene, backend) = self.scene();
        let (changed, damage) = backend.render(&mut scene);
        self.needs_redraw = false;
        if changed {
            self.frame_clock.last_change = self.frame_clock.last_render;
        }
        if self.agent_name.is_some() {
            self.agent_frame_rendered(changed, &damage);
        }
        self.timings.rendered(changed);
        self.timings.presented(Duration::ZERO);
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            self.lock_frame_done(&output);
            let feedback = self.take_presentation_feedback(&output, &RenderElementStates::default());
            self.presented(&output, feedback, None);
            self.screencopy_frame_done(&output);
            self.send_output_frames(&output);
        }
        self.send_hidden_frames();
    }

    /// Frame callbacks after `output` drew a frame, for everything visible on it: the lock surface while locked,
    /// else its windows and layer surfaces.
    pub fn send_output_frames(&self, output: &Output) {
        self.release_fifo_on(output);
        let elapsed = frame_time();
        let now = Some(Duration::ZERO);
        if self.lock.locked {
            if let Some(lock) = self.lock.surface(output) {
                send_frames_surface_tree(lock.wl_surface(), output, elapsed, now, |_, _| Some(output.clone()));
            }
            return;
        }
        for window in self.space.elements() {
            if self.space.outputs_for_element(window).contains(output) {
                window.send_frame(output, elapsed, now, |_, _| Some(output.clone()));
            }
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, elapsed, now, |_, _| Some(output.clone()));
        }
        self.send_frames_above(output, elapsed);
    }

    /// Whether `output` shows nothing of ri3: its monitor is off, or another VT is active.
    pub fn is_blank(&self, output: &Output) -> bool {
        self.output_power.is_off(output) || !self.backend.is_active()
    }

    /// Whether the desktop on `output` cannot be seen: the session is locked or the output blank.
    fn is_dark(&self, output: &Output) -> bool {
        self.lock.locked || self.is_blank(output)
    }

    /// Whether nobody can see `window`: another workspace, a background tab, a locked session, a dark monitor.
    fn is_hidden(&self, window: &Window) -> bool {
        self.space.outputs_for_element(window).iter().all(|o| self.is_dark(o))
    }

    /// What is not on screen gets frame callbacks at most once per [`HIDDEN_FRAME_INTERVAL`]: often enough that
    /// clients waiting for one never hang, rarely enough that hidden animations cost (almost) nothing.
    pub fn send_hidden_frames(&self) {
        let Some(output) = self.space.outputs().next() else { return };
        let elapsed = frame_time();
        let throttle = Some(HIDDEN_FRAME_INTERVAL);
        for window in self.windows.all().filter(|w| self.is_hidden(w)) {
            window.send_frame(output, elapsed, throttle, |_, _| None);
        }
        for output in self.space.outputs().filter(|o| self.is_dark(o)) {
            for layer in layer_map_for_output(output).layers() {
                layer.send_frame(output, elapsed, throttle, |_, _| None);
            }
        }
    }

    /// The surfaces of what nobody can see.
    fn hidden_surfaces(&self) -> Vec<WlSurface> {
        let windows = self.windows.all().filter(|w| self.is_hidden(w)).filter_map(|w| w.wl_surface().map(|s| s.into_owned()));
        let dark = self.space.outputs().filter(|o| self.is_dark(o));
        let layers = dark.flat_map(|o| layer_map_for_output(o).layers().map(|l| l.wl_surface().clone()).collect::<Vec<_>>());
        windows.chain(layers).collect()
    }

    fn has_hidden_surfaces(&self) -> bool {
        self.windows.all().any(|w| self.is_hidden(w))
            || self.space.outputs().any(|o| self.is_dark(o) && layer_map_for_output(o).layers().next().is_some())
    }

    /// Keeps a 1 Hz timer for hidden surfaces' frame callbacks, only while there are any.
    pub fn arm_hidden_frames(&mut self) {
        if self.frame_clock.hidden_armed || !self.has_hidden_surfaces() {
            return;
        }
        self.frame_clock.hidden_armed = true;
        let armed = self.loop_handle.insert_source(Timer::from_duration(HIDDEN_FRAME_INTERVAL), |_, _, state| {
            state.send_hidden_frames();
            state.release_hidden_fifo(state.hidden_surfaces().into_iter());
            if state.has_hidden_surfaces() {
                TimeoutAction::ToDuration(HIDDEN_FRAME_INTERVAL)
            } else {
                state.frame_clock.hidden_armed = false;
                TimeoutAction::Drop
            }
        });
        if armed.is_err() {
            self.frame_clock.hidden_armed = false;
        }
    }
}
