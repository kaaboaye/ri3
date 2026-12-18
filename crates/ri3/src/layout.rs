//! Getting layouts from the tree onto the screen.
//!
//! Every change of the tree ends in [`Ri3::apply_layout`]: the new layout becomes a snapshot, its windows are
//! asked for their new sizes, and it replaces the one on screen once they have drawn themselves (see
//! `ri3_tree::transaction`). Until then the old layout stays, with the old contents: commits of windows that are
//! ready early are held back, so everything changes in the same frame.
//!
//! That is worth a frame or two, which most windows do not need, but not more ([`TIMEOUT`]). A window that took longer
//! the last time is not waited for at all, until it is quick again. It gets its place at once, where its old contents
//! are cut off or filled with its background color (see `crate::render::push_window`) until it has drawn itself.
//!
//! Windows that gain or lose the focus are waited for too ([`Ri3::answer_wait`]). On a monitor that shows the next
//! frame at its next refresh, until the last moment that frame can be started: that costs nothing. Where a frame is
//! shown as soon as it is drawn (a monitor that may flip without waiting for vblank, headless outputs), at most half a
//! refresh: what windows draw after a frame without them waits for the next refresh, on average half a refresh, so a
//! quicker answer is worth the wait. Most windows draw their new state within a millisecond or two, so the first frame
//! of a change of focus, tab or workspace shows it complete instead of the windows one refresh later. Where waiting
//! delays the picture, a window that took longer than that is not waited for, until it was quick three times in a row,
//! and neither is a window still busy with a new size; then no window is: the first frame would not be complete anyway. Meanwhile nothing is drawn,
//! so that the first frame is the complete one. The pointer does not wait: using it shows the layout at once, so that it meets the windows the user
//! means, not those of a tab or workspace that is about to go.
//!
//! What windows draw in answer to anything else the layout tells them is held back too, without waiting for it: drawn
//! at once, it would show the new state in the old layout, and on a monitor take the frame the new layout could have
//! had.
//!
//! Keyboard focus does not wait. It follows the tree at once, so typing never goes to the wrong window.
//!
//! X11 has no acknowledgement of a resize: an X11 window answers with the first buffer of its new size, or, if it
//! supports `_NET_WM_SYNC_REQUEST`, with the first one after it said it drew that size (see `crate::xwayland`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ri3_tree::WindowId;
use ri3_tree::snapshot::{Item, Placement, Snapshot};
use ri3_tree::transaction::{Expect, Transactions};
use smithay::desktop::Window;
use smithay::reexports::calloop::LoopHandle;
use smithay::wayland::compositor::{
    Barrier, BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, with_states,
};
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::Serial;

use crate::state::Ri3;
use crate::timer::Alarm;
use crate::windows::Windows;

/// How long windows may take to draw themselves at a new size before the layout is shown without them.
const TIMEOUT: Duration = Duration::from_millis(30);
/// How long to hold back commits of a resized or newly mapped X11 window without `_NET_WM_SYNC_REQUEST` so the
/// client finishes clearing and redrawing before Xwayland commits the buffer. On monitors in step with vblank, held
/// up to [`X11_COMMIT_MARGIN`] before the frame deadline (costing nothing).
const X11_HOLD_MAX: Duration = Duration::from_millis(5);
/// Overrides [`X11_HOLD_MAX`] in milliseconds, for tests.
const X11_HOLD_ENV: &str = "RI3_X11_HOLD_MS";
/// Margin before a monitor's vblank render deadline to allow held X11 commits so Xwayland delivers the buffer in time.
const X11_COMMIT_MARGIN: Duration = Duration::from_millis(2);
/// Overrides [`TIMEOUT`] in milliseconds, for tests.
const TIMEOUT_ENV: &str = "RI3_LAYOUT_TIMEOUT_MS";
/// Where a frame is shown at once, how long windows are waited for to draw a new focus (and how quick they have to be
/// to be waited for again) in milliseconds, instead of half a refresh. `0` turns waiting for a new focus off, also on
/// monitors in step with vblank.
const ANSWER_TIME_ENV: &str = "RI3_FOCUS_WAIT_MS";

pub struct Layouts {
    transactions: Transactions<Rc<Snapshot>>,
    /// Commits of windows that drew their new size before the others, in the order they came.
    held: Vec<HeldCommit>,
    /// Fires when the transaction in flight stops waiting.
    timer: Option<Alarm>,
    /// The transaction completes at the end of this event loop iteration.
    finishing: bool,
    timeout: Duration,
    /// See [`ANSWER_TIME_ENV`].
    pub answer_time: Option<Duration>,
    /// Windows that have not drawn the size they were asked for, and since when.
    asked: HashMap<WindowId, Instant>,
    /// Windows that took too long the last time: layouts do not wait for them.
    slow: HashSet<WindowId>,
    /// Windows told that they gained or lost the focus.
    focus_told: HashMap<WindowId, FocusTold>,
    /// Windows that took longer than waiting is worth to draw that, and how many quick answers in a row they still owe
    /// before they are waited for again: some are quick only now and then. Apart for when they were in view and when
    /// they come into view with it (another tab or workspace): some take much longer then.
    slow_answers: HashMap<(WindowId, bool), u8>,
    /// The monitors that show the windows the layout in flight waits for to draw a new focus: their frames wait for it.
    /// Others go on at their own pace (a video on another monitor).
    held_outputs: Vec<String>,
    /// The layout starts right after the one before was shown, with no frame drawn in between: it does not wait for a
    /// new focus, so that a stream of changes cannot hold back the picture for longer than one wait.
    chained: bool,
    /// Do not wait for clients to redraw a focus change (used for `focus_follows_mouse`, which would
    /// immediately cancel the wait on the next pointer event anyway).
    skip_answer_wait: bool,
    /// Counts changes of the tree's layout and focus and of the layout on screen, see [`Layouts::changes`].
    changes: u64,
    /// Visible windows and their rects in stacking order as last mapped into `space`.
    last_shown_windows: Vec<(WindowId, ri3_tree::Rect)>,
    /// X11 windows without `_NET_WM_SYNC_REQUEST` whose commits are held back (`_XWAYLAND_ALLOW_COMMITS = 0`) while
    /// they redraw a resize or initial map, and the timer that releases them.
    x11_held_commits: Vec<WindowId>,
    x11_commit_timer: Option<Alarm>,
    /// Reusable set of visible window ids during [`Ri3::show_layout`].
    shown_scratch: HashSet<WindowId>,
    /// See [`X11_HOLD_MAX`].
    x11_hold: Duration,
}

/// How many quick answers in a row make a slow window worth waiting for again.
const QUICK_AGAIN: u8 = 3;

#[derive(Clone, Copy)]
struct FocusTold {
    /// The configure that told it.
    serial: u32,
    since: Instant,
    /// The window was in view before.
    in_view: bool,
    /// How quick it has to be to be waited for, see [`AnswerWait::worth`].
    worth: Duration,
}

/// How long a new layout may wait for windows to draw a new focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnswerWait {
    pub until: Instant,
    /// The picture would be shown earlier without waiting: windows that were slow are not waited for.
    pub costs: bool,
    /// Where waiting costs, how long it is worth it: a window that takes longer counts as slow.
    pub worth: Duration,
}

struct HeldCommit {
    window: WindowId,
    /// The configure the window answered.
    serial: u32,
    /// Buffers of the window the GPU has not finished (see `crate::fences`).
    fences: Vec<u64>,
    barrier: Barrier,
    client: Client,
}

impl Layouts {
    pub fn new(loop_handle: &LoopHandle<'static, Ri3>) -> Layouts {
        let ms = |name| std::env::var(name).ok().and_then(|v| v.parse().ok()).map(Duration::from_millis);
        Layouts {
            transactions: Transactions::new(Rc::default()),
            held: Vec::new(),
            timer: Alarm::new(loop_handle, Ri3::on_layout_timer),
            finishing: false,
            timeout: ms(TIMEOUT_ENV).unwrap_or(TIMEOUT),
            answer_time: ms(ANSWER_TIME_ENV),
            asked: HashMap::new(),
            slow: HashSet::new(),
            focus_told: HashMap::new(),
            slow_answers: HashMap::new(),
            held_outputs: Vec::new(),
            chained: false,
            skip_answer_wait: false,
            changes: 0,
            last_shown_windows: Vec::new(),
            x11_held_commits: Vec::new(),
            x11_commit_timer: Alarm::new(loop_handle, Ri3::release_x11_commits),
            shown_scratch: HashSet::new(),
            x11_hold: ms(X11_HOLD_ENV).unwrap_or(X11_HOLD_MAX),
        }
    }

    /// No layout waits for its windows.
    pub fn is_settled(&self) -> bool {
        !self.transactions.is_in_flight()
    }

    /// The layout on screen.
    pub fn current(&self) -> Rc<Snapshot> {
        self.transactions.current().clone()
    }

    /// What is worked out from the layout (the container under the pointer) holds while this stays the same. A count,
    /// not the address of the snapshot: a new one can be allocated where a dropped one was.
    pub fn changes(&self) -> u64 {
        self.changes
    }

    /// The layout in flight waits only for windows to draw a new focus, for a short while: nothing is drawn meanwhile,
    /// so that the next frame shows the change complete.
    pub fn holds_frames(&self) -> bool {
        self.transactions.is_in_flight() && self.transactions.missing().is_empty() && !self.transactions.unanswered().is_empty()
    }

    /// Like [`Layouts::holds_frames`], for the monitor named `output` only.
    pub fn holds_frames_on(&self, output: &str) -> bool {
        self.held_outputs.iter().any(|o| o == output) && self.holds_frames()
    }

    /// Until when a frame that answers a change may wait for more windows to draw their answer to it, so that their
    /// answers come in one frame instead of one each (on a monitor that tears for them, a tear each): windows told
    /// about their focus, or asked for a new size and not known to take longer than a layout waits, that have not drawn
    /// it yet. At most a `refresh` after they were told, when, kept in step with the monitor, the frame would have come
    /// anyway.
    pub fn answers_owed_until(&self, now: Instant, refresh: Duration) -> Option<Instant> {
        let told = self.focus_told.values().map(|told| told.since);
        let asked = self.asked.iter().filter(|(id, _)| !self.slow.contains(*id)).map(|(_, since)| *since);
        told.chain(asked).map(|since| since + refresh).filter(|until| *until > now).max()
    }
}

impl Ri3 {
    /// Lightweight layout update for `focus_follows_mouse`: no window moved or resized, so skip full tree
    /// re-layout, surface scale walks, and focus-answer waits (which the next motion event would cancel anyway).
    pub fn apply_pointer_focus(&mut self) {
        self.layouts.changes += 1;
        self.update_keyboard_focus();
        self.save_focus_later();
        let layout = self.tree.snapshot(&self.screencast.groups());
        if layout != **self.layouts.transactions.latest() {
            self.timings.queued();
            self.layouts.transactions.queue(Rc::new(layout));
            self.layouts.skip_answer_wait = true;
            self.start_layouts();
            self.layouts.skip_answer_wait = false;
        }
        self.update_foreign_toplevel_focus();
        self.update_ewmh();
        self.update_ext_workspaces();
    }

    /// Computes the layout after a change of the tree and shows it as soon as its windows are ready.
    pub fn apply_layout(&mut self) {
        self.layouts.changes += 1;
        let usable = self.usable_areas();
        self.tree.render(&usable);
        self.update_keyboard_focus();
        // Before the configures, so clients draw their new size at the right resolution.
        self.update_surface_scales();
        self.save_soon();

        let layout = self.tree.snapshot(&self.screencast.groups());
        if layout != **self.layouts.transactions.latest() {
            self.timings.queued();
            self.layouts.transactions.queue(Rc::new(layout));
            self.start_layouts();
            // Flush configures and focus updates before updating foreign-toplevel/EWMH/workspace metadata.
            if let Err(err) = self.display_handle.flush_clients() {
                tracing::debug!(?err, "could not flush clients after layout");
            }
            self.sync_xdg_sessions();
        } else if !self.layouts.transactions.is_in_flight() {
            // Nothing moved, but an X11 client may have changed its own geometry: put it back.
            self.configure_windows(&layout, &layout, Instant::now());
            self.configure_hidden(&layout);
        }
        self.update_foreign_toplevels();
        self.update_ewmh();
        self.update_ext_workspaces();
    }

    /// Starts the queued layout, unless another one is still waiting for its windows.
    fn start_layouts(&mut self) {
        while let Some(layout) = self.layouts.transactions.take_next() {
            let now = Instant::now();
            let previous = self.layouts.current();
            let (mut configured, woken) = self.configure_windows(&layout, &previous, now);
            self.let_draw(woken.into_iter());
            {
                let tree = &self.tree;
                let asked = configured.iter().filter(|c| c.2 != Expect::Nothing).map(|&(id, _, _)| {
                    let class = tree.find_window(id).and_then(|con| tree.get(con).window.as_ref()?.class.as_deref());
                    (id, class)
                });
                self.timings.asked(asked);
            }
            // How long a window takes to open says nothing about how quick it is then.
            for &(id, _, expect) in &configured {
                if expect == Expect::Size && self.windows.has_content(id) {
                    self.layouts.asked.insert(id, now);
                }
            }
            // Slow windows are not waited for, but what they draw for it is held back, like that of windows it hides.
            // With `immediate_resize enabled`, existing windows that already have contents are shown in the new layout
            // right away (clipped or filled with their background color until they redraw), like on X11; new windows
            // still wait for their first picture.
            let immediate = self.config.config.immediate_resize;
            self.layouts.held_outputs.clear();
            for &mut (id, _, ref mut expect) in &mut configured {
                if *expect == Expect::Size
                    && (self.layouts.slow.contains(&id) || (immediate && self.windows.has_content(id)))
                {
                    *expect = Expect::Nothing;
                }
                if matches!(*expect, Expect::Answer(_))
                    && let Some(output) = output_of(&layout, id)
                    && !self.layouts.held_outputs.iter().any(|o| o == output)
                {
                    self.layouts.held_outputs.push(output.to_owned());
                }
            }
            if !self.layouts.transactions.begin(layout, configured, now, now + self.layouts.timeout) {
                self.arm_layout_timer();
                return;
            }
            self.release_x11_commits();
            self.show_layout();
        }
    }

    /// Lets windows draw at once that were just told something new or come into view. Otherwise they wait for their turn
    /// (a frame callback), which comes with the next picture, or once in a while for a window in a background tab or on
    /// another workspace: what they draw in answer would be a picture later.
    fn let_draw(&self, windows: impl Iterator<Item = WindowId>) {
        let Some(first) = self.space.outputs().next() else { return };
        let time = crate::frames::frame_time();
        for window in windows.filter_map(|id| self.windows.get(id)) {
            let output = self.space.outputs_for_element(window).into_iter().next().unwrap_or_else(|| first.clone());
            window.send_frame(&output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }

    /// Makes sure the transaction in flight completes when it stops waiting, which comes earlier once only windows
    /// that were told about their focus are missing.
    fn arm_layout_timer(&mut self) {
        let Some(due) = self.layouts.transactions.due() else { return };
        if !self.layouts.timer.as_ref().is_some_and(|t| t.set_earlier(&self.loop_handle, due)) {
            // Without a timer a hung client could block the layout forever: do not wait at all.
            self.finish_layout_soon();
        }
    }

    fn on_layout_timer(&mut self) {
        if self.layouts.transactions.due().is_some_and(|due| due > Instant::now()) {
            // Not before the deadline of a window that is still waited for: a timer may fire a little early.
            self.arm_layout_timer();
            return;
        }
        let missing = self.layouts.transactions.missing();
        tracing::debug!(?missing, "layout shown without waiting any longer");
        self.layouts.slow.extend(missing.into_iter().filter(|id| self.windows.has_content(*id)));
        self.finish_layout();
    }

    /// Runs before a toplevel's commit is applied: holds it back while other windows of the layout are still
    /// drawing, and keeps what a window showed before it takes its contents away.
    pub fn before_toplevel_commit(&mut self, surface: &WlSurface) {
        let Some(window) = self.windows.find_by_surface(surface) else { return };
        let Some(id) = Windows::id_of(&window) else { return };
        let (serial, new_buffer, no_buffer) = with_states(surface, |states| {
            let role = states.data_map.get::<XdgToplevelSurfaceData>().map(|d| d.lock().unwrap().last_acked.clone());
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let buffer = &attributes.pending().buffer;
            let new_buffer = matches!(buffer, Some(BufferAssignment::NewBuffer(_)));
            (role.flatten().map(|configure| configure.serial), new_buffer, matches!(buffer, Some(BufferAssignment::Removed)))
        });
        if no_buffer {
            self.keep_contents(&window);
        }
        if let Some(serial) = serial {
            self.answered_focus(id, serial.into());
        }
        if !self.layouts.transactions.is_in_flight() {
            return;
        }
        // A window that has nothing on screen yet is ready with its first buffer. Others may keep theirs, for
        // example at their minimum size: acknowledging is enough.
        let Some(serial) = serial.filter(|_| new_buffer || self.windows.has_content(id)) else { return };
        self.hold_for_layout(id, serial.into(), surface);
    }

    /// A commit of an X11 window has the size it was asked for with the configure `serial` (see `crate::xwayland`).
    pub fn x11_window_answered(&mut self, window: WindowId, serial: u32, surface: &WlSurface) {
        if !self.hold_for_layout(window, serial, surface) {
            self.window_answered(window);
        }
    }

    /// Holds back a commit that answers the configure `serial` of `window` if the layout in flight waits for it or
    /// holds it back. Returns whether it did.
    fn hold_for_layout(&mut self, window: WindowId, serial: u32, surface: &WlSurface) -> bool {
        if !self.layouts.transactions.includes(window, serial) {
            return false;
        }
        let Some(client) = surface.client() else { return false };
        let first_picture = !self.windows.has_content(window) && !self.layouts.held.iter().any(|c| c.window == window);
        let barrier = Barrier::new(false);
        add_blocker(surface, barrier.clone());
        let fences = self.fences.pending_for(surface);
        self.layouts.held.push(HeldCommit { window, serial, fences, barrier, client });
        if first_picture {
            draw_ahead(surface);
        }
        self.window_ready(window);
        true
    }

    /// The pointer is used: a layout that waits only for windows to draw a new focus is shown now, so that the pointer
    /// meets the windows the user means, not those of the tab or workspace that is about to go.
    pub fn pointer_used(&mut self) {
        self.release_x11_commits();
        if self.layouts.transactions.stop_waiting_for_answers() {
            self.finish_layout();
        }
    }

    /// Until when commits of a non-sync X11 window on `output` may be held back (`_XWAYLAND_ALLOW_COMMITS = 0`) so
    /// the client finishes drawing its resize or initial map before Xwayland commits. `None`: do not hold.
    pub(crate) fn x11_hold_deadline(&self, now: Instant, output: Option<&str>) -> Option<Instant> {
        if self.layouts.chained {
            return None;
        }
        let wait = self.answer_wait(now, output)?;
        let until = wait.until.checked_sub(X11_COMMIT_MARGIN)?;
        // On a monitor in step with vblank, holding until shortly before the frame deadline costs nothing.
        let cap = if wait.costs { self.layouts.x11_hold } else { self.layouts.timeout };
        let until = until.min(now + cap);
        (until > now).then_some(until)
    }

    /// Holds back Xwayland commits for `window` until `until` (or until the layout finishes or the pointer is used).
    pub(crate) fn hold_x11_commits(&mut self, window: WindowId, until: Instant) {
        let Some(x11) = self.windows.get(window).and_then(|w| w.x11_surface()).cloned() else { return };
        if x11.set_commits_allowed(false).is_err() {
            return;
        }
        if !self.layouts.x11_held_commits.contains(&window) {
            self.layouts.x11_held_commits.push(window);
        }
        if !self.layouts.x11_commit_timer.as_ref().is_some_and(|t| t.set_earlier(&self.loop_handle, until)) {
            self.release_x11_commits();
        }
    }

    /// Allows Xwayland commits again for every X11 window that was held back.
    pub(crate) fn release_x11_commits(&mut self) {
        if let Some(timer) = &self.layouts.x11_commit_timer {
            timer.cancel(&self.loop_handle);
        }
        for id in std::mem::take(&mut self.layouts.x11_held_commits) {
            if let Some(x11) = self.windows.get(id).and_then(|w| w.x11_surface()) {
                let _ = x11.set_commits_allowed(true);
            }
        }
    }

    /// A window committed after it acknowledged the configure `serial`: if that told it about its focus, it drew that.
    pub(crate) fn answered_focus(&mut self, window: WindowId, serial: u32) {
        let Some(&told) = self.layouts.focus_told.get(&window) else { return };
        if serial.wrapping_sub(told.serial) >= u32::MAX / 2 {
            return;
        }
        self.layouts.focus_told.remove(&window);
        self.timings.drew(window);
        let key = (window, told.in_view);
        if told.since.elapsed() > told.worth {
            self.layouts.slow_answers.insert(key, QUICK_AGAIN);
        } else if let Some(owed) = self.layouts.slow_answers.get_mut(&key) {
            *owed -= 1;
            if *owed == 0 {
                self.layouts.slow_answers.remove(&key);
            }
        }
    }

    /// Counts a window as ready for the layout once the GPU finished its first contents for it.
    fn window_ready(&mut self, window: WindowId) {
        let Some(first) = self.layouts.held.iter().find(|c| c.window == window) else { return };
        if !first.fences.is_empty() {
            return;
        }
        if self.layouts.transactions.drew(window, first.serial, Instant::now()) {
            self.finish_layout_soon();
        } else {
            self.arm_layout_timer();
        }
        self.window_answered(window);
    }

    /// A window drew the size it was asked for last.
    fn window_answered(&mut self, window: WindowId) {
        self.timings.drew(window);
        if let Some(asked) = self.layouts.asked.remove(&window) {
            if asked.elapsed() > self.layouts.timeout {
                self.layouts.slow.insert(window);
            } else {
                self.layouts.slow.remove(&window);
            }
        }
    }

    /// The GPU finished a buffer.
    pub fn fence_signaled_in_layouts(&mut self, fence: u64) {
        let mut waited = None;
        for commit in &mut self.layouts.held {
            if let Some(i) = commit.fences.iter().position(|f| *f == fence) {
                commit.fences.swap_remove(i);
                waited = Some(commit.window);
            }
        }
        if let Some(window) = waited {
            self.window_ready(window);
        }
    }

    /// Stops waiting for a window that is gone.
    pub fn forget_in_layouts(&mut self, window: WindowId) {
        self.timings.forget(window);
        self.layouts.asked.remove(&window);
        self.layouts.slow.remove(&window);
        self.layouts.focus_told.remove(&window);
        self.layouts.slow_answers.retain(|(id, _), _| *id != window);
        self.layouts.x11_held_commits.retain(|id| *id != window);
        if self.layouts.x11_held_commits.is_empty()
            && let Some(timer) = &self.layouts.x11_commit_timer
        {
            timer.cancel(&self.loop_handle);
        }
        if self.layouts.transactions.forget(window, Instant::now()) {
            self.finish_layout_soon();
        } else {
            self.arm_layout_timer();
        }
    }

    /// Completes the transaction once the commit being processed is queued with the held ones.
    fn finish_layout_soon(&mut self) {
        if !std::mem::replace(&mut self.layouts.finishing, true) {
            self.loop_handle.insert_idle(|state| state.finish_layout());
        }
    }

    /// Applies all held commits and shows the layout they belong to.
    fn finish_layout(&mut self) {
        self.layouts.finishing = false;
        self.release_x11_commits();
        if let Some(timer) = &self.layouts.timer {
            timer.cancel(&self.loop_handle);
        }
        let unanswered = self.layouts.transactions.unanswered();
        if !unanswered.is_empty() {
            tracing::debug!(?unanswered, "layout shown without the focus drawn");
            // Not drawn before the next refresh says nothing yet, but longer than waiting is worth does.
            let told = unanswered.into_iter().filter_map(|id| Some((id, *self.layouts.focus_told.get(&id)?)));
            let slow = told.filter(|(_, told)| told.since.elapsed() >= told.worth).map(|(id, told)| ((id, told.in_view), QUICK_AGAIN));
            self.layouts.slow_answers.extend(slow.collect::<Vec<_>>());
        }
        if !self.layouts.transactions.complete() {
            return;
        }
        let held = std::mem::take(&mut self.layouts.held);
        for commit in &held {
            commit.barrier.signal();
        }
        let dh = self.display_handle.clone();
        for commit in &held {
            self.client_compositor_state(&commit.client).blocker_cleared(self, &dh);
        }
        self.show_layout();
        self.layouts.chained = true;
        self.start_layouts();
        self.layouts.chained = false;
    }

    /// Puts the windows where the current layout has them.
    pub fn show_layout(&mut self) {
        self.timings.shown();
        let layout = self.layouts.current();
        // Back to front, floating windows above the tiling ones of every output.
        let mut shown = std::mem::take(&mut self.layouts.shown_scratch);
        shown.clear();
        let mut next_shown = Vec::with_capacity(layout.windows.len());
        for floating in [false, true] {
            for item in layout.outputs.iter().flat_map(|o| o.items.iter().rev()) {
                let Item::Window { window: id, rect, .. } = item else { continue };
                if layout.placement(*id).is_none_or(|p| p.floating != floating) || !shown.insert(*id) {
                    continue;
                }
                if self.windows.get(*id).is_some() {
                    next_shown.push((*id, *rect));
                }
            }
        }
        let geometry_changed = next_shown != self.layouts.last_shown_windows
            || !self.closing.is_empty()
            || self.space.elements().count() != next_shown.len();
        if geometry_changed {
            for &(id, rect) in &next_shown {
                if let Some(window) = self.windows.get(id).cloned() {
                    // Where the window itself starts. The space knows that a margin for its shadow is around it.
                    self.space.map_element(window, (rect.x, rect.y), false);
                }
            }
            for p in &layout.windows {
                if !shown.contains(&p.window)
                    && let Some(window) = self.windows.get(p.window).cloned()
                {
                    self.space.unmap_elem(&window);
                }
            }
            self.closing.retain(|id| shown.contains(&id));
            self.layouts.last_shown_windows = next_shown;
        }
        self.layouts.shown_scratch = shown;
        // Also when nothing moved: a window that has just drawn its first picture (one coming back after a restart) is
        // under the pointer now.
        self.refresh_pointer_focus();
        let wants_icons = |item: &Item| {
            matches!(item, Item::Title(title) if title.icon.as_ref().is_some_and(|i| i.app.is_some() || i.x11_id.is_some()))
        };
        if layout.outputs.iter().any(|o| o.items.iter().any(wants_icons)) {
            self.icons.start(&self.loop_handle);
        }
        self.configure_hidden(&layout);
        self.layouts.changes += 1;
        self.needs_redraw = true;
        self.layout_changed = true;
    }

    /// Tells windows that nobody sees right now (background tabs, other workspaces) their new size and state once the
    /// visible layout is shown, so they never compete with visible windows on the same client thread.
    fn configure_hidden(&mut self, layout: &Snapshot) {
        let mut woken = Vec::new();
        for p in &layout.windows {
            if layout.is_seen(p) {
                continue;
            }
            let Some(window) = self.windows.get(p.window).cloned() else { continue };
            if let Some(x11) = window.x11_surface().cloned() {
                let hidden = !p.visible && !p.dock;
                if let Some(cfg) = crate::xwayland::configure(&x11, p.rect, p.visible, hidden, p.fullscreen, p.focused)
                    && cfg.resized
                {
                    self.layouts.focus_told.remove(&p.window);
                }
                continue;
            }
            let Some(toplevel) = window.toplevel() else { continue };
            let needs_resize = self.windows.has_content(p.window) && !has_drawn(&window, toplevel, p);
            let background_tab = needs_resize && layout.windows.iter().any(|o| layout.is_seen(o) && o.rect == p.rect);
            if let Some((_, focus)) = configure_toplevel(toplevel, p)
                && (background_tab || (focus && !needs_resize))
            {
                woken.push(p.window);
            }
        }
        self.let_draw(woken.into_iter());
    }

    /// Tells every visible window its size and state. Returns the ones that were told something, with the serial of
    /// the configure and what the layout expects of them, and the ones that should be woken to draw at once (waited
    /// for, or coming into view from `previous`, the layout on screen). Hidden windows wait for
    /// [`Ri3::configure_hidden`] in [`Ri3::show_layout`].
    fn configure_windows(
        &mut self,
        layout: &Snapshot,
        previous: &Snapshot,
        now: Instant,
    ) -> (Vec<(WindowId, u32, Expect)>, Vec<WindowId>) {
        let mut configured = Vec::new();
        let mut woken = Vec::new();
        // How long windows on each monitor may be waited for, asked once per monitor.
        let mut answer_waits: Vec<(Option<&str>, Option<AnswerWait>)> = Vec::new();
        // A window gains or loses the focus that cannot be waited for (see below).
        let mut unwaited_focus = false;
        for p in &layout.windows {
            if !layout.is_seen(p) {
                continue;
            }
            let Some(window) = self.windows.get(p.window).cloned() else { continue };
            let revealed = !previous.placement(p.window).is_some_and(|old| previous.is_seen(old));
            let (serial, focus, size_changed) = if let Some(x11) = window.x11_surface().cloned() {
                if !x11.sync_request_supported()
                    && !self.layouts.slow.contains(&p.window)
                    && !(self.config.config.immediate_resize && self.windows.has_content(p.window))
                    && crate::xwayland::will_resize(&x11, p.rect)
                    && let Some(until) = self.x11_hold_deadline(now, output_of(layout, p.window))
                {
                    self.hold_x11_commits(p.window, until);
                }
                let hidden = !p.visible && !p.dock;
                let Some(cfg) = crate::xwayland::configure(&x11, p.rect, p.visible, hidden, p.fullscreen, p.focused) else {
                    if revealed {
                        woken.push(p.window);
                    }
                    continue;
                };
                if cfg.resized {
                    self.layouts.focus_told.remove(&p.window);
                }
                (cfg.serial, cfg.focus, cfg.resized)
            } else {
                let Some(toplevel) = window.toplevel() else { continue };
                let Some((serial, focus)) = configure_toplevel(toplevel, p) else {
                    if revealed {
                        woken.push(p.window);
                    }
                    continue;
                };
                let content = self.windows.has_content(p.window);
                let size_changed = !self.windows.is_unborn(p) && !(content && has_drawn(&window, toplevel, p));
                (u32::from(serial), focus, size_changed)
            };
            let content = self.windows.has_content(p.window);
            let expect = if size_changed {
                Expect::Size
            } else if !content {
                continue;
            // A window that has not drawn the last size it was asked for yet is busy with that first.
            } else if focus && !self.layouts.asked.contains_key(&p.window) {
                let in_view = self.space.element_location(&window).is_some();
                let output = output_of(layout, p.window);
                let wait = match answer_waits.iter().find(|(o, _)| *o == output) {
                    Some(&(_, wait)) => wait,
                    None => {
                        let wait = if self.layouts.chained || self.layouts.skip_answer_wait {
                            None
                        } else {
                            self.answer_wait(now, output)
                        };
                        answer_waits.push((output, wait));
                        wait
                    }
                };
                match wait {
                    Some(wait) => {
                        self.layouts.focus_told.insert(p.window, FocusTold { serial, since: now, in_view, worth: wait.worth });
                        let slow = wait.costs && self.layouts.slow_answers.contains_key(&(p.window, in_view));
                        unwaited_focus |= slow;
                        if slow { Expect::Nothing } else { Expect::Answer(wait.until) }
                    }
                    None => Expect::Nothing,
                }
            } else {
                unwaited_focus |= focus && content;
                Expect::Nothing
            };
            // Windows that are waited for, or come into view, draw at once; others when the layout is shown.
            if expect != Expect::Nothing || revealed {
                woken.push(p.window);
            }
            configured.push((p.window, serial, expect));
        }
        // Where waiting delays the picture, it is worth it only if the first frame has every new focus in it.
        if unwaited_focus && answer_waits.iter().any(|(_, wait)| wait.is_some_and(|wait| wait.costs)) {
            for (_, _, expect) in &mut configured {
                if matches!(expect, Expect::Answer(_)) {
                    *expect = Expect::Nothing;
                }
            }
        }
        (configured, woken)
    }

    /// A window that a layout waits for committed something else than what the layout waits for, which is not drawn:
    /// it may draw the next picture at once instead of with the next frame, which waits for it. Toolkits that draw only
    /// when told to (a frame callback) would otherwise not answer before the layout stops waiting.
    pub fn let_waited_draw(&self, window: &Window) {
        if let Some(id) = Windows::id_of(window).filter(|id| self.layouts.transactions.waits_for(*id)) {
            self.let_draw(std::iter::once(id));
        }
    }

    /// Whether what a window just committed (not held back for a layout) changes the picture. While a layout waits for
    /// its windows, a window that leaves the screen with it, or that is still to draw for it, is not worth a frame of the
    /// layout that is about to go: that frame would make the new layout wait for the one after.
    pub fn commit_needs_redraw(&self, window: &Window) -> bool {
        if self.space.element_location(window).is_none() {
            return false;
        }
        let Some(id) = Windows::id_of(window) else { return true };
        if self.closing.get(id).is_some() {
            return false;
        }
        if !self.layouts.transactions.is_in_flight() {
            return true;
        }
        !self.layouts.transactions.is_waiting(id)
            && self.layouts.transactions.latest().placement(id).is_some_and(|p| p.visible)
    }

    /// Whether a window on screen has not drawn the size the layout gives it.
    pub fn layout_is_torn(&self) -> bool {
        self.layouts.transactions.current().windows.iter().filter(|p| p.visible).any(|p| {
            let window = self.windows.get(p.window);
            window.is_some_and(|w| w.toplevel().is_some_and(|toplevel| !has_drawn(w, toplevel, p)))
        })
    }

    /// Called when a managed toplevel has new contents: a floating window's container follows its size.
    pub fn window_drew(&mut self, window: &Window) {
        let (Some(id), Some(toplevel)) = (Windows::id_of(window), window.toplevel()) else { return };
        let Some(con) = self.tree.find_window(id) else { return };
        // Only the answer to the latest size says what the window makes of it.
        let asked = toplevel.with_committed_state(|state| state.and_then(|s| s.size));
        let latest = toplevel.with_pending_state(|state| state.size);
        if asked == latest {
            self.window_answered(id);
        }
        // A layout that waits for its turn may give it another size, for example the end of a resize by mouse.
        let queued = self.layouts.transactions.latest().placement(id).filter(|p| !p.natural_size);
        let superseded = queued.is_some_and(|p| asked != Some((p.rect.width, p.rect.height).into()));
        let size = window.geometry().size;
        if asked == latest && !superseded && self.tree.window_drew(con, size.w, size.h) {
            self.reposition_dragged_toplevel(con);
            self.apply_layout();
        }
    }
}

/// A new window's first picture waits for the other windows of its layout, and with it the window's turn to draw the
/// next one (its frame callback). It gets that turn at once instead: what it draws meanwhile, often its contents, such
/// as a terminal's text, is shown with the layout in place of the first picture, not a frame later. Only once, so a
/// window that draws all the time does not spin while it waits.
fn draw_ahead(surface: &WlSurface) {
    let callbacks = with_states(surface, |states| {
        std::mem::take(&mut states.cached_state.get::<SurfaceAttributes>().pending().frame_callbacks)
    });
    let time = crate::frames::frame_time().as_millis() as u32;
    for callback in callbacks {
        callback.done(time);
    }
}

/// Whether a window's contents are for the size the layout gives it: it answered a configure with that size, or
/// happens to have it.
fn has_drawn(window: &Window, toplevel: &ToplevelSurface, p: &Placement) -> bool {
    let wanted = (p.rect.width, p.rect.height).into();
    toplevel.with_committed_state(|state| state.and_then(|s| s.size)) == Some(wanted) || window.geometry().size == wanted
}

/// Sends a toplevel its size and state if they changed. Returns the configure's serial, and whether it gains or loses
/// the focus with it.
fn configure_toplevel(toplevel: &ToplevelSurface, p: &Placement) -> Option<(Serial, bool)> {
    use xdg_toplevel::State;
    let focused = |states: &smithay::wayland::shell::xdg::ToplevelState| states.states.contains(State::Activated);
    let mut focus = toplevel.with_committed_state(|state| state.map(focused)) != Some(p.focused);
    toplevel.with_pending_state(|state| {
        if focused(state) != p.focused {
            focus = true;
        }
        if p.natural_size {
            state.size = None;
        } else if p.rect.width > 0 && p.rect.height > 0 {
            state.size = Some((p.rect.width, p.rect.height).into());
        }
        // Only a window that asked for fullscreen is told so; one a command made fullscreen fills the output like a
        // tile, floating or not, and keeps its tabs and toolbars.
        let tiled = !p.floating || p.fullscreen;
        let tiled = [State::TiledLeft, State::TiledRight, State::TiledTop, State::TiledBottom].map(|s| (s, tiled));
        for (flag, on) in tiled.into_iter().chain([(State::Fullscreen, p.app_fullscreen), (State::Activated, p.focused)]) {
            if on {
                state.states.set(flag);
            } else {
                state.states.unset(flag);
            }
        }
    });
    let serial = if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure()
    } else {
        Some(toplevel.send_configure())
    };
    serial.map(|serial| (serial, focus))
}

/// The name of the monitor that shows `window` in `layout`.
fn output_of(layout: &Snapshot, window: WindowId) -> Option<&str> {
    let shows = |item: &Item| matches!(item, Item::Window { window: w, .. } if *w == window);
    layout.outputs.iter().find(|o| o.items.iter().any(shows)).map(|o| o.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: Duration = Duration::from_micros(16_667);

    #[test]
    fn a_frame_waits_for_the_answers_still_owed_to_a_change_at_most_a_refresh() {
        let event_loop = smithay::reexports::calloop::EventLoop::<'static, Ri3>::try_new().expect("event loop");
        let mut layouts = Layouts::new(&event_loop.handle());
        let now = Instant::now();
        assert_eq!(layouts.answers_owed_until(now, REFRESH), None, "nobody was told anything");
        let told = now - Duration::from_millis(2);
        let worth = Duration::from_millis(8);
        layouts.focus_told.insert(WindowId(1), FocusTold { serial: 1, since: told, in_view: true, worth });
        assert_eq!(layouts.answers_owed_until(now, REFRESH), Some(told + REFRESH));
        assert_eq!(layouts.answers_owed_until(told + REFRESH, REFRESH), None, "not after a refresh");
        layouts.focus_told.clear();
        layouts.asked.insert(WindowId(2), told);
        layouts.slow.insert(WindowId(2));
        assert_eq!(layouts.answers_owed_until(now, REFRESH), None, "a window that took longer than a layout waits");
        layouts.slow.clear();
        assert_eq!(layouts.answers_owed_until(now, REFRESH), Some(told + REFRESH), "a new size");
    }
}
