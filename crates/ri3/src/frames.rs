//! When frames are drawn and when clients may draw theirs (frame callbacks). Real monitors have their own pace, see
//! [`crate::backend::udev`].

use std::time::{Duration, Instant};

use smithay::backend::renderer::element::RenderElementStates;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::desktop::{Window, WindowSurfaceType, find_popup_root_surface, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Clock, Monotonic};
use smithay::wayland::compositor::{SurfaceAttributes, SurfaceData, with_states};
use smithay::wayland::fifo::FifoBarrierCachedState;

use crate::backend::Backend;
use crate::layout::AnswerWait;
use crate::state::Ri3;
use crate::timer::Alarm;

/// Shortest time between two frames of the headless and nested backends (60 Hz).
pub const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// How often hidden windows get frame callbacks.
pub const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_secs(1);

pub struct FrameClock {
    pub last_action: Option<Duration>,
    /// A render of headless or nested outputs is scheduled.
    scheduled: Option<Alarm>,
    last_render: Option<Instant>,
    /// The last render that changed the picture.
    last_change: Option<Instant>,
    /// One shot for hidden clients waiting for a frame or FIFO barrier.
    hidden: Option<Alarm>,
    /// Which frames answer an action, see [`crate::backend::tearing`].
    changes: crate::backend::tearing::Changes,
    /// A new layout is to be drawn.
    layout_pending: bool,
}

impl FrameClock {
    pub fn new(loop_handle: &LoopHandle<'static, Ri3>) -> FrameClock {
        FrameClock {
            last_action: None,
            scheduled: Alarm::new(loop_handle, |state| {
                if !state.layouts.holds_frames() {
                    state.render();
                }
            }),
            last_render: None,
            last_change: None,
            hidden: Alarm::new(loop_handle, |state| {
                state.send_hidden_frames();
                state.release_hidden_fifo();
            }),
            changes: Default::default(),
            layout_pending: false,
        }
    }

    pub fn is_scheduled(&self) -> bool {
        self.scheduled.as_ref().is_some_and(Alarm::is_armed)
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
    /// does not on a monitor, and neither do the frames that answer an action, as they would not on a monitor that may
    /// tear for them (see [`crate::backend::tearing`]); except that what one window drew waits for the answers of the
    /// others told something by the same change, as long as the frame would have waited anyway.
    pub fn schedule_render(&mut self) {
        if self.layouts.holds_frames() {
            return; // Drawn when the layout is shown.
        }
        // A layout put off until the picture (`Ri3::apply_layout_before_drawing`) names its monitor already.
        let layout = std::mem::take(&mut self.layout_changed) | !self.layouts.layout_outputs.is_empty();
        self.frame_clock.layout_pending |= layout;
        let answer = self.frame_clock.layout_pending || !self.layouts.answer_outputs.is_empty();
        let answers = self.answers_action(answer).is_some();
        let now = Instant::now();
        let owed = answers && !self.frame_clock.layout_pending && self.layouts.answers_owed(None, now);
        let clock = &mut self.frame_clock;
        let last = if layout { clock.last_change } else { clock.last_render };
        let throttled = last.map_or(now, |at| (at + FRAME_INTERVAL).max(now));
        let due = if answers && !owed { now } else { throttled };
        if due <= now {
            if let Some(scheduled) = &clock.scheduled {
                scheduled.cancel(&self.loop_handle);
            }
            self.render();
            return;
        }
        if let Some(scheduled) = &clock.scheduled {
            scheduled.set_earlier(&self.loop_handle, due);
        }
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

    /// Treats a newly managed visible window as a fresh action unless a recent action is already being answered
    /// (for example `workspace 2; exec foot`, whose workspace switch already started an answer burst). Slow-starting
    /// apps (GTK, Chromium) often announce their window near or past `tearing::RESPONSE` after `exec`, so without
    /// this their first picture and follow-up frames would be throttled as if nothing prompted them.
    pub fn note_window_opened(&mut self) {
        let now = frame_time();
        let active = self.frame_clock.last_action.is_some_and(|prev| {
            now.saturating_sub(prev) <= crate::backend::tearing::RESPONSE && self.is_answering_action(prev)
        });
        if !active {
            self.frame_clock.last_action = Some(now);
        }
    }

    fn is_answering_action(&self, action: Duration) -> bool {
        match &self.backend {
            Backend::Udev(udev) => udev.is_answering_action(action),
            _ => self.frame_clock.changes.is_answering(action),
        }
    }

    /// The action that a frame drawn now would answer, if it may be shown at once (see [`crate::backend::tearing`]):
    /// `answer` says whether it has a new layout or what a window told something drew in it.
    fn answers_action(&self, answer: bool) -> Option<Duration> {
        let action = self.frame_clock.last_action.filter(|_| self.config.config.tearing_on_input);
        action.filter(|_| self.frame_clock.changes.isolated(action, frame_time(), answer))
    }

    /// Renders all outputs and sends frame callbacks.
    pub fn render(&mut self) {
        self.frame_clock.last_render = Some(Instant::now());
        if tracing::enabled!(target: "ri3::frames", tracing::Level::DEBUG) {
            tracing::debug!(target: "ri3::frames", torn = self.layout_is_torn(), "frame");
        }
        let answer = std::mem::take(&mut self.frame_clock.layout_pending) | !self.layouts.answer_outputs.is_empty();
        self.layouts.answer_outputs.clear();
        self.layouts.layout_outputs.clear();
        let answers = self.answers_action(answer);
        let (mut scene, backend) = self.scene();
        let (changed, damage) = backend.render(&mut scene);
        self.needs_redraw = false;
        if changed {
            self.frame_clock.last_change = self.frame_clock.last_render;
            self.frame_clock.changes.queued(frame_time(), answers);
        } else {
            // A window that commits nothing new at every frame callback would otherwise get them as fast as it can.
            self.frame_clock.changes.unchanged(answers);
        }
        if self.agent_name.is_some() {
            self.agent_frame_rendered(changed, &damage);
        }
        self.timings.rendered(changed);
        self.timings.presented(Duration::ZERO);
        for output in self.space.outputs().cloned().collect::<Vec<_>>() {
            self.lock_frame_done(&output);
            let (feedback, _) = self.take_presentation_feedback(&output, &RenderElementStates::default());
            self.presented(&output, feedback, None);
            self.screencopy_frame_done(&output);
            self.send_output_frames(&output);
        }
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
        for window in self.space.elements_on_output(output) {
            window.send_frame(output, elapsed, now, |_, _| Some(output.clone()));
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
    fn send_hidden_frames(&self) {
        let Some(output) = self.space.outputs().next() else { return };
        let elapsed = frame_time();
        let throttle = Some(Duration::ZERO);
        for window in self.windows.all().filter(|w| self.is_hidden(w)) {
            window.send_frame(output, elapsed, throttle, |_, _| None);
        }
        for output in self.space.outputs().filter(|o| self.is_dark(o)) {
            for layer in layer_map_for_output(output).layers() {
                layer.send_frame(output, elapsed, throttle, |_, _| None);
            }
        }
    }

    pub fn with_hidden_surfaces(&self, mut each: impl FnMut(&WlSurface, &SurfaceData)) {
        for window in self.windows.all().filter(|w| self.is_hidden(w)) {
            window.with_surfaces(&mut each);
        }
        for output in self.space.outputs().filter(|o| self.is_dark(o)) {
            for layer in layer_map_for_output(output).layers() {
                layer.with_surfaces(&mut each);
            }
        }
    }

    /// A client may start drawing long after it became hidden. Visible windows get their frames
    /// from the output. A popup or layer surface has no Window of its own.
    pub fn hidden_commit(&self, surface: &WlSurface, root: &WlSurface, window: Option<&Window>) {
        let Some(alarm) = &self.frame_clock.hidden else { return };
        if alarm.is_armed() || window.is_some_and(|w| !self.is_hidden(w)) || !with_states(surface, waiting_for_frame) {
            return;
        }
        if window.is_some() || self.hidden_popup_or_layer(root) {
            alarm.set_earlier(&self.loop_handle, Instant::now() + HIDDEN_FRAME_INTERVAL);
        }
    }

    fn hidden_popup_or_layer(&self, root: &WlSurface) -> bool {
        let parent = self.popups.find_popup(root).and_then(|popup| find_popup_root_surface(&popup).ok());
        if let Some(window) = parent.as_ref().and_then(|s| self.windows.find_by_surface(s)) {
            return self.is_hidden(&window);
        }
        let layer = parent.as_ref().unwrap_or(root);
        self.space.outputs().any(|o| {
            self.is_dark(o) && layer_map_for_output(o).layer_for_surface(layer, WindowSurfaceType::TOPLEVEL).is_some()
        })
    }

    /// Recheck on visibility changes. The alarm itself never repeats: another frame or FIFO
    /// barrier needs another commit (including commits unblocked by releasing the last barrier).
    pub fn arm_hidden_frames(&self) {
        let Some(alarm) = &self.frame_clock.hidden else { return };
        let mut waiting = false;
        self.with_hidden_surfaces(|_, states| {
            waiting = waiting || waiting_for_frame(states);
        });
        if waiting {
            alarm.set_earlier(&self.loop_handle, Instant::now() + HIDDEN_FRAME_INTERVAL);
        } else {
            alarm.cancel(&self.loop_handle);
        }
    }
}

fn waiting_for_frame(states: &SurfaceData) -> bool {
    !states.cached_state.get::<SurfaceAttributes>().current().frame_callbacks.is_empty()
        || (states.cached_state.has::<FifoBarrierCachedState>()
            && states.cached_state.get::<FifoBarrierCachedState>().current().barrier.is_some())
}
