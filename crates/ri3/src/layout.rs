//! Getting layouts from the tree onto the screen.
//!
//! Every change of the tree ends in [`Ri3::apply_layout`]: the new layout becomes a snapshot, its windows are
//! asked for their new sizes, and it replaces the one on screen once they have drawn themselves (see
//! `ri3_tree::transaction`). Until then the old layout stays, with the old contents: commits of windows that are
//! ready early are held back, so everything changes in the same frame. With `immediate_resize enabled` a layout waits
//! only for new windows' first pictures and for a new focus; windows that have contents get their place at once, as
//! on X11, and show their new size when they have drawn it.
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

use ri3_tree::{Rect, WindowId};
use ri3_tree::snapshot::{Item, Placement, Snapshot};
use ri3_tree::transaction::{Expect, Transactions};
use smithay::desktop::Window;
use smithay::reexports::calloop::LoopHandle;
use smithay::wayland::compositor::{
    Barrier, BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, with_states,
};
use smithay::wayland::shell::xdg::{ToplevelCachedState, ToplevelState, ToplevelSurface, XdgToplevelSurfaceData};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::{Logical, Rectangle, Serial, Size};

use crate::backend::tearing::RESPONSE;
use crate::state::Ri3;
use crate::timer::Alarm;
use crate::windows::Windows;

/// How long windows may take to draw themselves at a new size before the layout is shown without them.
const TIMEOUT: Duration = Duration::from_millis(30);
/// How long to hold back commits of a resized or newly mapped X11 window without `_NET_WM_SYNC_REQUEST` so the
/// client finishes clearing and redrawing before Xwayland commits the buffer. On monitors in step with vblank, held
/// up to [`X11_COMMIT_MARGIN`] before the frame deadline (costing nothing).
const X11_HOLD_MAX: Duration = Duration::from_millis(5);
/// Where holding costs, how long a resized X11 window without `_NET_WM_SYNC_REQUEST` that Xwayland draws on the GPU
/// has to draw its new size once Xwayland says it gave it that size (`ConfigureNotify` of its frame), if that ends the
/// hold before [`X11_HOLD_MAX`]. Xwayland with glamor resizes a window in 0.2–0.5 ms, so most of a hold counted from
/// the configure was waiting for nothing: xterm drew its new size in time in 152 of 152 resizes with 3 ms, in 144 of
/// 154 with 1.5 ms (2026-12-22). Xwayland that draws with the processor (shared memory buffers) takes 1–4 ms to resize a
/// window and then draws the app's text itself: there it is held as long as before, as the recordings of tests/visual
/// showed more frames with only xterm's background with 3 ms, for at most 1 ms sooner.
const X11_DRAW_TIME: Duration = Duration::from_millis(3);
/// Overrides [`X11_HOLD_MAX`] in milliseconds, for tests. It holds that long also where holding costs.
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
    /// The commits held back for the layout are being applied ([`Ri3::finish_layout`]): floating windows whose
    /// container follows what they drew for it are noted in `drew_own_size` and laid out with it (see
    /// [`Ri3::take_drawn_sizes`]).
    applying_held: bool,
    drew_own_size: Vec<WindowId>,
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
    /// The layouts shown now come from a motion of the pointer that changed the focus ([`Ri3::apply_pointer_focus`]),
    /// which has just given the pointer to what is under it: one that moves nothing does not give it again (see
    /// [`Ri3::show_layout`]).
    from_pointer_motion: bool,
    /// Counts changes of the tree's layout and focus and of the layout on screen, see [`Layouts::changes`].
    changes: u64,
    /// The tree changed in a way that only moves windows: it is laid out before the next picture, see
    /// [`Ri3::apply_layout_before_drawing`].
    put_off: bool,
    /// Visible windows in stacking order as last mapped into `space`: their rects, and the rect around the outputs that
    /// show them.
    last_shown_windows: Vec<(WindowId, Rect, Rect)>,
    /// X11 windows without `_NET_WM_SYNC_REQUEST` whose commits are held back (`_XWAYLAND_ALLOW_COMMITS = 0`) while
    /// they redraw a resize or initial map, and the timer that releases them.
    x11_held_commits: Vec<HeldX11>,
    x11_commit_timer: Option<Alarm>,
    /// Reusable set of visible window ids during [`Ri3::show_layout`].
    shown_scratch: HashSet<WindowId>,
    /// See [`X11_HOLD_MAX`].
    x11_hold: Duration,
    /// See [`X11_DRAW_TIME`]. `None` with [`X11_HOLD_ENV`]: the hold is not shortened.
    x11_draw_time: Option<Duration>,
    /// Windows the latest changes told something or brought into view, see [`Told`].
    answers: Answers,
    /// The monitors with an answer to an action to draw: what a window told something drew (see `backend::tearing`).
    pub answer_outputs: Vec<String>,
    /// The monitors whose part of the layout changed since they last drew.
    pub layout_outputs: Vec<String>,
    /// The layout last shown.
    shown: Rc<Snapshot>,
    /// Windows nobody sees are told the shown layout once the visible ones drew their new size (see
    /// [`Ri3::configure_hidden_soon`]), at the latest when this fires.
    hidden_timer: Option<Alarm>,
    hidden_pending: bool,
    /// The layout the windows nobody sees were told last ([`Ri3::configure_hidden`]): those it hides have its place and
    /// state, unless `hidden_stale`.
    hidden_told: Rc<Snapshot>,
    /// A window `hidden_told` hides was told something else since: it had the focus or a size in a layout that was not
    /// shown on its own (one that showed it, laid out anew while it was being shown), or it came back after a restart
    /// into the place it had.
    hidden_stale: bool,
    /// Starts the queued layout once the windows had their time to draw the one before, see [`Ri3::paced_until`].
    pace_timer: Option<Alarm>,
    /// When the layout in flight started.
    started: Instant,
    /// Windows the layout in flight waits for that drew something else than their answer, see
    /// [`Ri3::let_waited_draw`].
    waited_drew: HashMap<WindowId, WaitedDrew>,
    /// Lets the windows of `waited_drew` draw again at the pace of their monitor.
    waited_timer: Option<Alarm>,
    /// Windows that drew more than [`WAITED_AT_ONCE`] other pictures before they answered the last layouts that waited
    /// for them, and how long after they started they were not ready yet: when they were let draw the last of them.
    late_answers: HashMap<WindowId, LateAnswers>,
    /// The new window whose first picture waits for the one that shows its focus.
    first_focus: Option<WindowId>,
}

/// How long after the last layouts that waited for a window it was not ready to answer yet, see
/// [`Ri3::let_waited_draw`].
#[derive(Default)]
struct LateAnswers {
    recent: [Duration; 4],
    count: usize,
}

impl LateAnswers {
    fn add(&mut self, late: Duration) {
        self.recent[self.count % self.recent.len()] = late;
        self.count += 1;
    }

    /// The earliest of them: on a busy machine a window may take a few milliseconds more to take in its new size now
    /// and then, which says nothing about when it will be ready the next time.
    fn earliest(&self) -> Duration {
        self.recent.iter().take(self.count).min().copied().unwrap_or_default()
    }
}

/// How many pictures in a row a window the layout waits for may draw at once instead of its answer, see
/// [`Ri3::let_waited_draw`]. One is the picture it was busy with when it was told its new size.
const WAITED_AT_ONCE: u8 = 2;

/// How long before the moment a window was last seen not ready to answer the layout before it is let draw at once
/// again, see [`Ri3::let_waited_draw`]: so much earlier it may be ready this time without answering later than without
/// pacing.
const LATE_ANSWER_MARGIN: Duration = Duration::from_millis(3);

/// A window the layout in flight waits for drew something else than its answer.
struct WaitedDrew {
    /// How many such pictures, since the layout started.
    pictures: u8,
    /// When it was last let draw.
    let_at: Instant,
    /// When it was let draw the last of these pictures: it was not ready to answer then.
    not_ready_at: Instant,
    /// When it may draw again, if it waits for that.
    due: Option<Instant>,
}

/// A window a change told something (a new size, the focus, another state) or brought into view, so that what it draws
/// in answer to that is shown at once, in one frame with the answers of the others, and only once (see
/// `backend::tearing`).
#[derive(Debug, Clone)]
struct Told {
    since: Instant,
    /// The monitor that shows it.
    output: Option<String>,
    /// It drew since, or a commit of it waits for the layout.
    drew: bool,
    /// How many of its pictures since are part of the answer: its answer to what it was told, and one more, such as a
    /// toolkit's second picture after a new size or a terminal's text after its first picture. What comes after that is
    /// its own pace.
    pictures: u8,
    /// Its commits held back for the layout, not applied yet: they are in the layout's own frame.
    held: u8,
}

/// How many pictures of a window told something are part of the answer, see [`Told::pictures`].
const ANSWER_PICTURES: u8 = 2;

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

/// How long a new window's first picture waits for the one that shows its focus, where waiting delays it: a terminal draws
/// its cursor anew within 1 ms.
const FIRST_FOCUS: Duration = Duration::from_millis(3);

/// How long a new layout may wait for windows to draw a new focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnswerWait {
    pub until: Instant,
    /// The picture would be shown earlier without waiting: windows that were slow are not waited for.
    pub costs: bool,
    /// Where waiting costs, how long it is worth it: a window that takes longer counts as slow.
    pub worth: Duration,
}

/// How long commits of a non-sync X11 window may be held back, see [`Ri3::x11_hold_deadline`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct X11Hold {
    /// At the latest.
    pub until: Instant,
    /// Holding delays the picture: a resized window is let commit [`X11_DRAW_TIME`] after Xwayland resized it.
    pub costs: bool,
}

/// An X11 window whose commits are held back, see [`Ri3::hold_x11_commits`].
struct HeldX11 {
    window: WindowId,
    /// When they are let through.
    until: Instant,
    /// The size it is being given: once Xwayland says it has it, the window is given [`X11_DRAW_TIME`] to draw it.
    size: Option<Size<i32, Logical>>,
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
            applying_held: false,
            drew_own_size: Vec::new(),
            timeout: ms(TIMEOUT_ENV).unwrap_or(TIMEOUT),
            answer_time: ms(ANSWER_TIME_ENV),
            asked: HashMap::new(),
            slow: HashSet::new(),
            focus_told: HashMap::new(),
            slow_answers: HashMap::new(),
            held_outputs: Vec::new(),
            chained: false,
            skip_answer_wait: false,
            from_pointer_motion: false,
            changes: 0,
            put_off: false,
            last_shown_windows: Vec::new(),
            x11_held_commits: Vec::new(),
            x11_commit_timer: Alarm::new(loop_handle, Ri3::release_due_x11_commits),
            shown_scratch: HashSet::new(),
            x11_hold: ms(X11_HOLD_ENV).unwrap_or(X11_HOLD_MAX),
            x11_draw_time: ms(X11_HOLD_ENV).is_none().then_some(X11_DRAW_TIME),
            answers: Answers::default(),
            answer_outputs: Vec::new(),
            layout_outputs: Vec::new(),
            shown: Rc::default(),
            hidden_timer: Alarm::new(loop_handle, Ri3::configure_hidden_now),
            hidden_pending: false,
            hidden_told: Rc::default(),
            hidden_stale: false,
            pace_timer: Alarm::new(loop_handle, Ri3::start_layouts),
            started: Instant::now(),
            waited_drew: HashMap::new(),
            waited_timer: Alarm::new(loop_handle, Ri3::let_waited_draw_due),
            late_answers: HashMap::new(),
            first_focus: None,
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

    /// The place of a window the layout on screen shows on an output: what `current().placement(id)` has for it, without
    /// going through every window, also those nobody sees.
    pub fn shown_rect(&self, id: WindowId) -> Option<Rect> {
        self.last_shown_windows.iter().find(|(shown, ..)| *shown == id).map(|&(_, rect, _)| rect)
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

    /// Whether windows on the monitor named `output` (on any, without a name) that a change told something a moment ago
    /// have not drawn their answer yet, see [`Answers::owed`].
    pub fn answers_owed(&self, output: Option<&str>, now: Instant) -> bool {
        self.answers.owed(output, now)
    }

    /// A window came back after a restart into the place the layout has for it, without being told it: if nobody sees
    /// it, the next layout shown tells it.
    pub fn window_back(&mut self) {
        self.hidden_stale = true;
    }
}

/// The windows the latest changes told something or brought into view, and what became of it.
#[derive(Default)]
struct Answers {
    told: HashMap<WindowId, Told>,
}

impl Answers {
    /// Whether windows on the monitor named `output` (on any, without a name) that a change told something a moment ago
    /// have not drawn their answer yet: a frame with what another one drew may wait for them, so that their answers come
    /// in one frame instead of one each (on a monitor that tears for them, a tear each).
    fn owed(&self, output: Option<&str>, now: Instant) -> bool {
        self.told.values().any(|told| {
            !told.drew && now.saturating_duration_since(told.since) <= RESPONSE && output.is_none_or(|o| told.output.as_deref() == Some(o))
        })
    }

    /// The layout just told `window`, on the monitor named `output`, something. A window keeps its entry until it is
    /// gone, so that telling it again allocates nothing.
    fn tell(&mut self, window: WindowId, output: Option<&str>, now: Instant) {
        let told = self.told.entry(window).or_insert_with(|| Told {
            since: now,
            output: None,
            drew: false,
            pictures: 0,
            held: 0,
        });
        if told.output.as_deref() != output {
            told.output = output.map(str::to_owned);
        }
        (told.since, told.drew, told.pictures, told.held) = (now, false, 0, 0);
    }

    /// A commit of `window` waits for the layout.
    fn held(&mut self, window: WindowId) {
        if let Some(told) = self.told.get_mut(&window) {
            told.drew = true;
            told.held = told.held.saturating_add(1);
        }
    }

    /// A commit of `window` was applied. Returns the monitor whose next frame shows a part of its answer to what it was
    /// told, if it is that (see [`Told::pictures`]). One that waited for the layout is in the layout's own frame.
    fn drew(&mut self, window: WindowId, now: Instant) -> Option<&str> {
        let told = self.told.get_mut(&window)?;
        told.drew = true;
        if told.held > 0 {
            told.held -= 1;
            // All commits held back for the layout appear in the layout's own frame, so together
            // they count as one picture, keeping the one immediate follow-up picture after it.
            told.pictures = told.pictures.max(1);
            return None;
        }
        told.pictures = told.pictures.saturating_add(1);
        if told.pictures > ANSWER_PICTURES || now.saturating_duration_since(told.since) > RESPONSE {
            return None;
        }
        told.output.as_deref()
    }

    fn forget(&mut self, window: WindowId) {
        self.told.remove(&window);
    }
}

impl Ri3 {
    /// Lightweight layout update for `focus_follows_mouse`: no window moved or resized, so skip full tree
    /// re-layout, surface scale walks, and focus-answer waits (which the next motion event would cancel anyway). The
    /// snapshot is the newest one with the new focus. The full [`Ri3::apply_layout`] where the tree has to be laid out
    /// for it (see [`ri3_tree::Tree::focus_change_needs_layout`]: a change not laid out yet, a window that stops being
    /// urgent, something fullscreen) or a layout was put off, also without waiting for the focus to be drawn.
    pub fn apply_pointer_focus(&mut self) {
        self.layouts.skip_answer_wait = true;
        self.layouts.from_pointer_motion = true;
        if self.tree.focus_change_needs_layout() || self.layouts.put_off {
            self.apply_layout();
        } else {
            self.apply_pointer_focus_only();
        }
        self.layouts.from_pointer_motion = false;
        self.layouts.skip_answer_wait = false;
    }

    fn apply_pointer_focus_only(&mut self) {
        self.layouts.changes += 1;
        self.update_keyboard_focus();
        self.save_focus_later();
        let layout = self.tree.snapshot_focus_only(self.layouts.transactions.latest(), &self.screencast.groups());
        if layout != **self.layouts.transactions.latest() {
            self.timings.queued();
            self.layouts.transactions.queue(Rc::new(layout));
            self.start_layouts();
        }
        self.update_foreign_toplevel_focus();
        self.update_ewmh_focus();
        self.update_ext_workspaces();
    }

    /// Computes the layout after a change of the tree and shows it as soon as its windows are ready.
    pub fn apply_layout(&mut self) {
        self.layouts.put_off = false;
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
            let layout = self.layouts.transactions.latest().clone();
            self.configure_windows(&layout, &layout, Instant::now());
            self.configure_hidden(&layout);
        }
        self.update_foreign_toplevels();
        self.update_ewmh();
        self.update_ext_workspaces();
    }

    /// As [`Ri3::apply_layout`], but at the latest right before the next picture is drawn or anything else looks at the
    /// layout (IPC, a screen cast), or when the layout in flight is shown, for a change that only moves windows or
    /// resizes one that still draws the size before: a floating window dragged with a mouse of 1000 Hz was laid out at
    /// every event, the tree, a new layout and showing it, though a monitor shows it 60 times a second and a window
    /// draws a new size only once it has drawn the one before. The window is where the pointer is when the picture is
    /// drawn, and is asked for the size the pointer gives when it has drawn the last one, as it was.
    pub fn apply_layout_before_drawing(&mut self) {
        self.layouts.put_off = true;
        self.needs_redraw = true;
        // Its picture is drawn as soon as that of a new layout would be, not when the monitor would draw anyway (up to a
        // frame later, as the first step of a drag was): the monitor under the pointer has a new layout coming.
        let pointer = self.seat.get_pointer().unwrap().current_location();
        if let Some(output) = self.space.output_under(pointer).next() {
            let name = crate::outputs::output_name(output);
            if !self.layouts.layout_outputs.iter().any(|o| o == name) {
                self.layouts.layout_outputs.push(name.to_owned());
            }
        }
    }

    /// Lays out the tree if [`Ri3::apply_layout_before_drawing`] put it off.
    pub fn apply_put_off_layout(&mut self) {
        if self.layouts.put_off {
            self.apply_layout();
        }
    }

    /// Starts the queued layout, unless another one is still waiting for its windows.
    fn start_layouts(&mut self) {
        while self.layouts.transactions.has_next() {
            if let Some(until) = self.paced_until()
                && self.layouts.pace_timer.as_ref().is_some_and(|t| t.set_earlier(&self.loop_handle, until))
            {
                return;
            }
            self.slow_to_pace();
            let Some(layout) = self.layouts.transactions.take_next() else { break };
            let now = Instant::now();
            let previous = self.layouts.current();
            let (mut configured, woken) = self.configure_windows(&layout, &previous, now);
            // What these draw in answer is shown at once (see `backend::tearing`).
            for &id in configured.iter().map(|c| &c.0).chain(&woken) {
                if layout.placement(id).is_some_and(|p| layout.is_seen(p)) {
                    self.layouts.answers.tell(id, output_of(&layout, id), now);
                }
            }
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
            self.layouts.started = now;
            if !self.layouts.transactions.begin(layout, configured, now, now + self.layouts.timeout) {
                self.arm_layout_timer();
                return;
            }
            self.release_x11_commits();
            self.show_layout();
        }
    }

    /// Until when the queued layout waits, if at all. A layout shown at once (`immediate_resize`) does not wait for its
    /// windows, but one that gives a window another size while it has not drawn the one before waits until it has, at
    /// most as long as a layout waits for a window: a border dragged with the mouse asks a window for a new size only
    /// once it has drawn the last one, as when layouts wait for their windows (see `ri3_tree::transaction`), instead of
    /// at every move of the mouse. A layout that leaves their sizes alone (a new focus, another workspace) does not wait,
    /// and nothing waits for windows that are slow.
    fn paced_until(&self) -> Option<Instant> {
        if !self.config.config.immediate_resize {
            return None;
        }
        let (shown, queued) = (self.layouts.transactions.current(), self.layouts.transactions.latest());
        let resized_again = |id: WindowId| {
            let Some(p) = queued.placement(id).filter(|p| queued.is_seen(p) && !p.natural_size) else { return false };
            let Some(window) = self.windows.get(id) else { return false };
            match window.x11_surface() {
                Some(x11) => crate::xwayland::will_resize(x11, p.rect),
                None => window.toplevel().is_some_and(|toplevel| {
                    toplevel.with_pending_state(|state| state.size) != Some((p.rect.width, p.rect.height).into())
                }),
            }
        };
        let now = Instant::now();
        let drawing = self.layouts.asked.iter().filter(|(id, _)| {
            !self.layouts.slow.contains(*id) && shown.placement(**id).is_some_and(|p| shown.is_seen(p)) && resized_again(**id)
        });
        drawing.map(|(_, since)| *since + self.layouts.timeout).filter(|due| *due > now).max()
    }

    /// Windows that a layout waited for (see [`Ri3::paced_until`]) until the time was up are slow: the next layouts do not
    /// wait for them, until they are quick again.
    fn slow_to_pace(&mut self) {
        if !self.config.config.immediate_resize {
            return;
        }
        let now = Instant::now();
        let timeout = self.layouts.timeout;
        let late = self.layouts.asked.iter().filter(|(_, since)| **since + timeout <= now).map(|(id, _)| *id);
        let late: Vec<WindowId> = late.filter(|id| self.windows.has_content(*id)).collect();
        if !late.is_empty() {
            tracing::debug!(?late, "next layout shown without waiting any longer");
            self.layouts.slow.extend(late);
        }
    }

    /// A window drew what it was asked for: a layout that waits for that (see [`Ri3::paced_until`]) may start.
    fn pace_layouts(&mut self) {
        if self.layouts.transactions.has_next()
            && self.paced_until().is_none()
            && let Some(timer) = &self.layouts.pace_timer
        {
            // Not in the middle of handling a commit.
            timer.set(&self.loop_handle, Instant::now());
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
        // Already now, not once the layout that waits for other windows is shown: what a new window draws for the focus (a
        // terminal its cursor) is shown with its first picture then.
        let hears_of_focus = new_buffer && self.is_focus_withheld(surface);
        if hears_of_focus {
            self.give_withheld_focus(surface);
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
        self.hold_for_layout(id, serial.into(), surface, hears_of_focus);
    }

    /// A commit of an X11 window has the size it was asked for with the configure `serial` (see `crate::xwayland`).
    pub fn x11_window_answered(&mut self, window: WindowId, serial: u32, surface: &WlSurface) {
        if !self.hold_for_layout(window, serial, surface, false) {
            self.window_answered(window);
        }
    }

    /// Holds back a commit that answers the configure `serial` of `window` if the layout in flight waits for it or
    /// holds it back. Returns whether it did. `hears_of_focus`: the window hears only now that it has the focus.
    fn hold_for_layout(&mut self, window: WindowId, serial: u32, surface: &WlSurface, hears_of_focus: bool) -> bool {
        if !self.layouts.transactions.includes(window, serial) {
            return false;
        }
        let Some(client) = surface.client() else { return false };
        let answer = !self.layouts.held.iter().any(|c| c.window == window);
        // How long a window that drew other pictures meanwhile was not ready to answer at least, see `let_waited_draw`.
        if answer {
            match self.layouts.waited_drew.get(&window) {
                Some(drew) if drew.pictures > WAITED_AT_ONCE => {
                    let late = drew.not_ready_at.saturating_duration_since(self.layouts.started);
                    self.layouts.late_answers.entry(window).or_default().add(late);
                }
                _ => {
                    self.layouts.late_answers.remove(&window);
                }
            }
        }
        let first_picture = !self.windows.has_content(window) && answer;
        // What it drew for the focus took the turn to draw it got with its first picture: it gets another for its contents.
        let drew_focus = self.layouts.first_focus.take_if(|id| *id == window).is_some();
        let barrier = Barrier::new(false);
        add_blocker(surface, barrier.clone());
        let fences = self.fences.pending_for(surface);
        let drawn = fences.is_empty();
        self.layouts.held.push(HeldCommit { window, serial, fences, barrier, client });
        self.layouts.answers.held(window);
        if first_picture || drew_focus {
            // Its buffer goes back before its turn to draw the next picture, which can then go into the same one.
            self.backend.release_held_shm_buffer(surface);
            draw_ahead(surface);
            // Send the buffer release and draw-ahead frame callback before finishing and rendering the layout,
            // so the new window can start drawing its content frame in parallel.
            if let Err(err) = self.display_handle.flush_clients() {
                tracing::debug!(?err, "could not flush clients after draw_ahead");
            }
        }
        let now = Instant::now();
        let wait = || self.answer_wait(now, output_of(self.layouts.transactions.latest(), window));
        if first_picture && hears_of_focus && drawn && let Some(wait) = wait() {
            let until = if wait.costs { wait.until.min(now + FIRST_FOCUS) } else { wait.until };
            self.layouts.transactions.await_first_focus(window, until);
            self.layouts.first_focus = Some(window);
            self.arm_layout_timer();
            self.window_answered(window);
            return true;
        }
        self.window_ready(window);
        if answer && !first_picture && !self.layouts.finishing && self.backend.copies_new_sizes_early() {
            // The layout still waits for other windows: what this one drew is copied now, while ri3 waits, not after the
            // last one drew. The last one's is copied as the layout is shown (`finish_layout`), which comes next anyway.
            self.backend.release_held_shm_buffer(surface);
        }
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
    pub(crate) fn x11_hold_deadline(&self, now: Instant, output: Option<&str>) -> Option<X11Hold> {
        if self.layouts.chained {
            return None;
        }
        let wait = self.answer_wait(now, output)?;
        let until = wait.until.checked_sub(X11_COMMIT_MARGIN)?;
        // On a monitor in step with vblank, holding until shortly before the frame deadline costs nothing.
        let cap = if wait.costs { self.layouts.x11_hold } else { self.layouts.timeout };
        let until = until.min(now + cap);
        (until > now).then_some(X11Hold { until, costs: wait.costs })
    }

    /// Holds back Xwayland commits for `window` as `hold` says (or until the layout finishes or the pointer is used).
    /// A window resized to `size` where holding costs may commit [`X11_DRAW_TIME`] after Xwayland resized it, if that
    /// is sooner and Xwayland draws it on the GPU. One that is being mapped (`None`) is held as long as `hold` says: it
    /// draws once it is mapped.
    pub(crate) fn hold_x11_commits(&mut self, window: WindowId, hold: X11Hold, size: Option<Size<i32, Logical>>) {
        let Some(x11) = self.windows.get(window).and_then(|w| w.x11_surface()).cloned() else { return };
        if x11.set_commits_allowed(false).is_err() {
            return;
        }
        let size =
            size.filter(|_| hold.costs && self.layouts.x11_draw_time.is_some() && crate::xwayland::draws_on_gpu(&x11));
        let held = HeldX11 { window, until: hold.until, size };
        match self.layouts.x11_held_commits.iter_mut().find(|h| h.window == window) {
            Some(before) => *before = held,
            None => self.layouts.x11_held_commits.push(held),
        }
        self.arm_x11_commit_timer();
    }

    /// Xwayland gave the frame of `window` the size `size` (`ConfigureNotify`): if that is the size its commits are held
    /// back for, it is given [`X11_DRAW_TIME`] from now on to draw it.
    pub(crate) fn x11_window_configured(&mut self, window: WindowId, size: Size<i32, Logical>) {
        let Some(draw) = self.layouts.x11_draw_time else { return };
        let until = Instant::now() + draw;
        let held = self.layouts.x11_held_commits.iter_mut().find(|h| h.window == window && h.size == Some(size));
        let Some(held) = held else { return };
        held.size = None;
        if until < held.until {
            held.until = until;
            self.arm_x11_commit_timer();
        }
    }

    /// Sets the timer that releases held X11 commits to the earliest of their deadlines.
    fn arm_x11_commit_timer(&mut self) {
        let earliest = self.layouts.x11_held_commits.iter().map(|h| h.until).min();
        let armed = match (&self.layouts.x11_commit_timer, earliest) {
            (Some(timer), Some(until)) => timer.set(&self.loop_handle, until),
            (Some(timer), None) => {
                timer.cancel(&self.loop_handle);
                true
            }
            (None, _) => earliest.is_none(),
        };
        if !armed {
            self.release_x11_commits();
        }
    }

    /// Allows Xwayland commits again for the X11 windows whose time is up, and those whose time is up within a quarter
    /// of a millisecond: not worth another turn of the event loop.
    fn release_due_x11_commits(&mut self) {
        let due = Instant::now() + Duration::from_micros(250);
        let mut i = 0;
        while let Some(held) = self.layouts.x11_held_commits.get(i) {
            if held.until > due {
                i += 1;
                continue;
            }
            let window = self.layouts.x11_held_commits.swap_remove(i).window;
            if let Some(x11) = self.windows.get(window).and_then(|w| w.x11_surface()) {
                let _ = x11.set_commits_allowed(true);
            }
        }
        self.arm_x11_commit_timer();
    }

    /// Whether commits of any X11 window are held back.
    pub(crate) fn holds_x11_commits(&self) -> bool {
        !self.layouts.x11_held_commits.is_empty()
    }

    /// Allows Xwayland commits again for every X11 window that was held back.
    pub(crate) fn release_x11_commits(&mut self) {
        if let Some(timer) = &self.layouts.x11_commit_timer {
            timer.cancel(&self.loop_handle);
        }
        for held in std::mem::take(&mut self.layouts.x11_held_commits) {
            if let Some(x11) = self.windows.get(held.window).and_then(|w| w.x11_surface()) {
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
            let took = asked.elapsed();
            if took > self.layouts.timeout {
                if self.layouts.slow.insert(window) {
                    tracing::debug!(?window, ?took, "slow: the next layouts do not wait for it");
                }
            } else if self.layouts.slow.remove(&window) {
                tracing::debug!(?window, ?took, "quick again: the next layouts wait for it");
            }
            if self.layouts.hidden_pending && !self.visible_still_drawing() {
                self.configure_hidden_now();
            }
            self.pace_layouts();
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
        self.layouts.answers.forget(window);
        self.layouts.asked.remove(&window);
        if self.layouts.hidden_pending && !self.visible_still_drawing() {
            self.configure_hidden_now();
        }
        self.pace_layouts();
        self.layouts.slow.remove(&window);
        self.layouts.first_focus.take_if(|id| *id == window);
        self.layouts.focus_told.remove(&window);
        self.layouts.waited_drew.remove(&window);
        self.layouts.late_answers.remove(&window);
        self.layouts.slow_answers.retain(|(id, _), _| *id != window);
        self.layouts.x11_held_commits.retain(|held| held.window != window);
        self.layouts.drew_own_size.retain(|id| *id != window);
        self.arm_x11_commit_timer();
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
        self.layouts.first_focus = None;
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
        // The layout's own frame lets them draw again, on the monitor's pace.
        self.layouts.waited_drew.clear();
        if let Some(timer) = &self.layouts.waited_timer {
            timer.cancel(&self.loop_handle);
        }
        let held = std::mem::take(&mut self.layouts.held);
        for commit in &held {
            commit.barrier.signal();
        }
        let dh = self.display_handle.clone();
        self.layouts.applying_held = true;
        for commit in &held {
            self.client_compositor_state(&commit.client).blocker_cleared(self, &dh);
        }
        self.layouts.applying_held = false;
        let lay_out_again = !self.layouts.drew_own_size.is_empty() && !self.take_drawn_sizes();
        self.show_layout();
        self.layouts.chained = true;
        // What was put off while the windows drew (a floating window resized with the mouse) comes next, as do containers
        // that follow what their windows drew where the layout could not take that in.
        if self.layouts.put_off || lay_out_again {
            self.apply_layout();
        }
        // Also when that laid out nothing new: a layout queued meanwhile starts now.
        self.start_layouts();
        self.layouts.chained = false;
    }

    /// Floating windows drew the layout that has just completed in another size than it gave them (a terminal rounds it
    /// to whole characters, a dialog chooses its own) and their containers followed: the tree is laid out again and
    /// taken in place of that layout before it is shown, if all it changes is their sizes, which they have (see
    /// [`drew_its_size`]). The change is then laid out and shown once, and no window is told anything again: a second
    /// layout right after it told each such window the size it had just drawn, and a toolkit draws that once more.
    /// Returns whether it was taken in; if not, the tree is laid out as usual once the layout is shown.
    fn take_drawn_sizes(&mut self) -> bool {
        let drew = std::mem::take(&mut self.layouts.drew_own_size);
        let transactions = &self.layouts.transactions;
        // Another layout is on its way, or a window is dragged (and may have left its monitor for another).
        if transactions.is_in_flight()
            || transactions.has_next()
            || self.layouts.put_off
            || self.toplevel_drag.attached_surface().is_some()
        {
            return false;
        }
        let usable = self.usable_areas();
        self.tree.render(&usable);
        let layout = self.tree.snapshot(&self.screencast.groups());
        let current = self.layouts.current();
        if layout == *current {
            return true;
        }
        if layout.windows.len() != current.windows.len() {
            return false;
        }
        let mut taken = Vec::new();
        for (i, p) in layout.windows.iter().enumerate() {
            let old = current.windows.get(i).filter(|o| o.window == p.window).or_else(|| current.placement(p.window));
            let Some(old) = old else { return false };
            if old == p {
                continue;
            }
            // Only its place, and that it chose its size, may be new; and it has drawn that size.
            let same = Placement { rect: p.rect, natural_size: p.natural_size, ..old.clone() } == *p;
            let window = self.windows.get(p.window).filter(|_| same && drew.contains(&p.window));
            let Some((window, toplevel)) = window.and_then(|w| Some((w, w.toplevel()?))) else { return false };
            if !drew_its_size(window, toplevel, p, false) {
                return false;
            }
            taken.push(p);
        }
        for p in taken {
            if let Some(window) = self.windows.get(p.window)
                && let Some(toplevel) = window.toplevel()
            {
                drew_its_size(window, toplevel, p, true);
            }
        }
        // As `apply_layout` does for a new layout.
        self.update_surface_scales();
        self.save_soon();
        self.layouts.transactions.replace_current(Rc::new(layout));
        self.sync_xdg_sessions();
        true
    }

    /// Puts the windows where the current layout has them.
    pub fn show_layout(&mut self) {
        self.timings.shown();
        let layout = self.layouts.current();
        // Only the monitors whose part of it changed draw a new layout: the others go on answering an action as before.
        for output in &layout.outputs {
            if self.layouts.shown.output(&output.name) != Some(output)
                && !self.layouts.layout_outputs.contains(&output.name)
            {
                self.layouts.layout_outputs.push(output.name.clone());
            }
        }
        self.layouts.shown = layout.clone();
        // Back to front, floating windows above the tiling ones of every output.
        let mut shown = std::mem::take(&mut self.layouts.shown_scratch);
        shown.clear();
        let mut next_shown: Vec<(WindowId, Rect, Rect)> = Vec::with_capacity(layout.windows.len());
        for floating in [false, true] {
            for output in &layout.outputs {
                for item in output.items.iter().rev() {
                    let Item::Window { window: id, rect, .. } = item else { continue };
                    if layout.placement(*id).is_none_or(|p| p.floating != floating) {
                        continue;
                    }
                    if shown.insert(*id) {
                        if self.windows.get(*id).is_some() {
                            next_shown.push((*id, *rect, output.rect));
                        }
                    } else if let Some((.., seen)) = next_shown.iter_mut().find(|(shown, ..)| shown == id) {
                        // On this output too: a floating window reaching over to it, a global fullscreen one.
                        *seen = around(*seen, output.rect);
                    }
                }
            }
        }
        let geometry_changed = next_shown != self.layouts.last_shown_windows
            || !self.closing.is_empty()
            || self.space.elements().count() != next_shown.len();
        if geometry_changed {
            self.hidden_frames_dirty = true;
            for &(id, rect, seen) in &next_shown {
                if let Some(window) = self.windows.get(id).cloned() {
                    let old = self.layouts.last_shown_windows.iter().find(|(shown, ..)| *shown == id);
                    if let Some(&(_, old, _)) = old.filter(|(_, old, _)| *old != rect) {
                        crate::render::content_moved(&window, old, rect);
                    }
                    // Where the window itself starts. The space knows that a margin for its shadow is around it.
                    self.space.map_element(window.clone(), (rect.x, rect.y), false);
                    // It is drawn only on the outputs that show it: what it has beyond them (that margin, its buffer
                    // from before a resize in its new place) does not make it enter the output next to its own.
                    let seen = Rectangle::new((seen.x, seen.y).into(), (seen.width, seen.height).into());
                    self.space.set_element_output_clip(&window, Some(seen));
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
        // under the pointer now. Not for a change of focus by the pointer that moves nothing: the motion has just given
        // the pointer to what is under it, and the client would get the same `wl_pointer.motion` a second time (or a
        // tablet's window an `enter` it was not to get, see `move_cursor_without_pointer_focus`).
        if geometry_changed || !self.layouts.from_pointer_motion {
            self.refresh_pointer_focus();
        }
        let wants_icons = |item: &Item| {
            matches!(item, Item::Title(title) if title.icon.as_ref().is_some_and(|i| i.app.is_some() || i.x11_id.is_some()))
        };
        if layout.outputs.iter().any(|o| o.items.iter().any(wants_icons)) {
            self.icons.start(&self.loop_handle);
        }
        // The windows nobody sees were told a layout before (unless that is still to come): one that changes nothing for
        // them (a new focus among the visible ones) has nothing to tell them, and going through them (each window's state
        // and its workspace) cost a change of focus with 45 windows elsewhere a twentieth of its work. What they were
        // told last counts, not the layout shown before: a layout that is laid out anew while it is being shown
        // (`finish_layout`) is never shown on its own, and what it told its windows would otherwise stay with them.
        let layouts = &self.layouts;
        if layouts.hidden_pending || layouts.hidden_stale || !hidden_unchanged(&layouts.hidden_told, &layout) {
            self.configure_hidden_soon();
        } else {
            #[cfg(debug_assertions)]
            for p in layout.windows.iter().filter(|p| !layout.is_seen(p)) {
                if let Some(window) = self.windows.get(p.window)
                    && let Some(toplevel) = window.toplevel()
                {
                    // A window that took itself off the screen (a commit without a buffer) has to ask for its size anew
                    // from that request on, while the commit may still wait for the one before it (its buffer, its time,
                    // its turn to draw): it is told nothing until it asks, as a new window.
                    let leaving = self.windows.has_content(p.window) && !toplevel.is_initial_configure_sent();
                    debug_assert!(
                        leaving || !would_configure(window, toplevel, p),
                        "a hidden window was not told its place: {p:?}"
                    );
                }
            }
        }
        self.layouts.changes += 1;
        self.needs_redraw = true;
        self.layout_changed = true;
    }

    /// Tells the windows nobody sees the layout on screen, once the visible ones have drawn the size it gives them. A
    /// layout that waited for its windows is shown when they have; one shown before (`immediate_resize`, a window that
    /// is not waited for) would otherwise have a background tab or a window sent to another workspace draw its new size
    /// at the same time as those on the screen, on the same processors and often in the same client.
    fn configure_hidden_soon(&mut self) {
        if !self.visible_still_drawing() {
            self.configure_hidden_now();
            return;
        }
        self.layouts.hidden_pending = true;
        let due = Instant::now() + self.layouts.timeout;
        if !self.layouts.hidden_timer.as_ref().is_some_and(|t| t.set_earlier(&self.loop_handle, due)) {
            self.configure_hidden_now();
        }
    }

    fn configure_hidden_now(&mut self) {
        self.layouts.hidden_pending = false;
        if let Some(timer) = &self.layouts.hidden_timer {
            timer.cancel(&self.loop_handle);
        }
        let layout = self.layouts.current();
        self.configure_hidden(&layout);
    }

    /// Whether a window the layout on screen shows has not drawn the size it was asked for.
    fn visible_still_drawing(&self) -> bool {
        let layout = self.layouts.transactions.current();
        self.layouts.asked.keys().any(|&id| layout.placement(id).is_some_and(|p| layout.is_seen(p)))
    }

    /// Tells Wayland windows that nobody sees right now (background tabs, other workspaces) their new size and state
    /// once the visible layout is shown, so they never compete with visible windows on the same client thread.
    fn configure_hidden(&mut self, layout: &Rc<Snapshot>) {
        self.layouts.hidden_told = layout.clone();
        self.layouts.hidden_stale = false;
        let (mut woken, mut background) = (Vec::new(), Vec::new());
        for p in &layout.windows {
            if layout.is_seen(p) {
                continue;
            }
            let Some(window) = self.windows.get(p.window).cloned() else { continue };
            // X11 windows were told in `configure_windows`.
            let Some(toplevel) = window.toplevel() else { continue };
            let needs_resize = self.windows.has_content(p.window) && !has_drawn(&window, toplevel, p);
            // A tab behind a visible one of its workspace, in the same place: it may draw its new size in the background,
            // but no more often than hidden windows draw anyway, so that resizing its container does not wake all tabs
            // at every step.
            // The snapshot may be older than the tree: a window that closed while it waited has no container any more.
            let workspace_of = |con| self.tree.exists(con).then(|| self.tree.workspace_of(con)).flatten();
            let workspace = workspace_of(p.con);
            let behind = |o: &Placement| layout.is_seen(o) && o.rect == p.rect && workspace_of(o.con) == workspace;
            let background_tab = needs_resize && layout.windows.iter().any(behind);
            if let Some((_, focus)) = configure_toplevel(&window, toplevel, p) {
                if focus && !needs_resize {
                    woken.push(p.window);
                } else if background_tab {
                    background.push(p.window);
                }
            }
        }
        self.let_draw(woken.into_iter());
        self.let_draw_hidden(background.into_iter());
    }

    /// Lets hidden windows draw, but not more often than once per [`crate::frames::HIDDEN_FRAME_INTERVAL`].
    fn let_draw_hidden(&self, windows: impl Iterator<Item = WindowId>) {
        let Some(first) = self.space.outputs().next() else { return };
        let time = crate::frames::frame_time();
        let throttle = Some(crate::frames::HIDDEN_FRAME_INTERVAL);
        for window in windows.filter_map(|id| self.windows.get(id)) {
            window.send_frame(first, time, throttle, |_, _| None);
        }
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
            let Some(window) = self.windows.get(p.window).cloned() else { continue };
            if !layout.is_seen(p) {
                // An X11 window learns at once that it is hidden and lost the focus, unlike a Wayland one (see
                // `configure_hidden`): GTK reads both from its window's state and draws its unfocused look right away,
                // which comes in while the window is still on the screen. Told only once it is gone, it would show
                // that look when it comes back, before its focused one.
                if let Some(x11) = window.x11_surface() {
                    let hidden = !p.visible && !p.dock;
                    if let Some(cfg) = crate::xwayland::configure(x11, p.rect, p.visible, hidden, p.fullscreen, p.focused)
                        && cfg.resized
                    {
                        self.layouts.focus_told.remove(&p.window);
                    }
                }
                continue;
            }
            let revealed = !previous.placement(p.window).is_some_and(|old| previous.is_seen(old));
            let (serial, focus, size_changed) = if let Some(x11) = window.x11_surface().cloned() {
                // Also when the layout is shown at once (`immediate_resize`): what the app commits meanwhile is half drawn
                // (xterm draws its lines and then clears some of them again).
                if !crate::xwayland::waits_for_sync(&x11)
                    && !self.layouts.slow.contains(&p.window)
                    && crate::xwayland::will_resize(&x11, p.rect)
                    && let Some(hold) = self.x11_hold_deadline(now, output_of(layout, p.window))
                {
                    self.hold_x11_commits(p.window, hold, Some(Size::from((p.rect.width, p.rect.height))));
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
                let Some((serial, focus)) = configure_toplevel(&window, toplevel, p) else {
                    if revealed {
                        woken.push(p.window);
                    }
                    continue;
                };
                // Seen now, it was told something that the windows nobody sees were not, see `Layouts::hidden_stale`.
                let told = &self.layouts.hidden_told;
                if told.placement(p.window).is_some_and(|old| !told.is_seen(old)) {
                    self.layouts.hidden_stale = true;
                }
                let content = self.windows.has_content(p.window);
                let size_changed = !self.windows.is_unborn(p) && !(content && has_drawn(&window, toplevel, p));
                (u32::from(serial), focus, size_changed)
            };
            let content = self.windows.has_content(p.window);
            let expect = if size_changed {
                // A window that is not waited for to draw its new size (see `start_layouts`) is not waited for to draw
                // its new focus either.
                let unwaited = self.layouts.slow.contains(&p.window) || self.config.config.immediate_resize;
                unwaited_focus |= focus && content && unwaited;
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

    /// A commit of `window` was applied: if it is its answer to what a change told it, the next frame of its monitor may
    /// show it at once (see `backend::tearing`).
    pub fn answer_drawn(&mut self, window: &Window) {
        let Some(id) = Windows::id_of(window) else { return };
        let layouts = &mut self.layouts;
        let Some(output) = layouts.answers.drew(id, Instant::now()) else { return };
        if !layouts.answer_outputs.iter().any(|o| o == output) {
            layouts.answer_outputs.push(output.to_owned());
        }
    }

    /// A window that a layout waits for committed something else than what the layout waits for, which is not drawn:
    /// it may draw the next picture at once instead of with the next frame, which waits for it. Toolkits that draw only
    /// when told to (a frame callback) would otherwise not answer before the layout stops waiting.
    ///
    /// A window that goes on drawing other pictures instead (a game or a video that answers late) would draw as fast as
    /// it can for as long as the layout waits, and all the time an edge is dragged, for nothing: none of it is shown.
    /// Holding its turn back would make it answer later, though, if it is ready while it waits for it. So it draws
    /// [`WAITED_AT_ONCE`] pictures at once (one is what it was drawing when it was told, and with the next it answers
    /// if it can), and after that at the pace of its monitor, as it would if nothing waited, until shortly
    /// ([`LATE_ANSWER_MARGIN`]) before the moment it was still not ready to answer the last layouts that waited for it
    /// (when it was let draw the last picture before its answer, which comes before it was ready, so that this cannot
    /// creep later; the earliest of the last four): from then on at once again, so that it comes as quickly as before
    /// if it takes as long, and at most a refresh later if it is much quicker. A window that was not late before draws
    /// all of them at once: when it will be ready is not known yet. It also draws at once when it acknowledges its new
    /// size (see [`Ri3::waited_acked`]): what it draws then is its answer.
    pub fn let_waited_draw(&mut self, window: &Window) {
        let Some(id) = Windows::id_of(window).filter(|id| self.layouts.transactions.waits_for(*id)) else { return };
        let now = Instant::now();
        // Woken when the layout started (`let_draw`).
        let started = self.layouts.started;
        let drew = self.layouts.waited_drew.entry(id).or_insert(WaitedDrew {
            pictures: 0,
            let_at: started,
            not_ready_at: started,
            due: None,
        });
        drew.pictures = drew.pictures.saturating_add(1);
        drew.not_ready_at = drew.let_at;
        let answers_from = self.layouts.late_answers.get(&id).map(|late| {
            self.layouts.started + late.earliest().saturating_sub(LATE_ANSWER_MARGIN)
        });
        let due = answers_from
            .filter(|_| drew.pictures > WAITED_AT_ONCE)
            .map(|from| from.min(drew.let_at + refresh_interval(&self.space, window)));
        if let Some(due) = due.filter(|due| *due > now)
            && self.layouts.waited_timer.as_ref().is_some_and(|t| t.set_earlier(&self.loop_handle, due))
        {
            drew.due = Some(due);
            return;
        }
        (drew.let_at, drew.due) = (now, None);
        self.let_draw(std::iter::once(id));
    }

    /// The windows of [`Ri3::let_waited_draw`] whose turn has come draw.
    fn let_waited_draw_due(&mut self) {
        // A timer may fire a little early.
        let now = Instant::now() + Duration::from_micros(500);
        let mut next: Option<Instant> = None;
        let mut due = Vec::new();
        for (&id, drew) in &mut self.layouts.waited_drew {
            match drew.due {
                Some(at) if at <= now => {
                    (drew.let_at, drew.due) = (Instant::now(), None);
                    due.push(id);
                }
                Some(at) => next = Some(next.map_or(at, |n| n.min(at))),
                None => (),
            }
        }
        self.let_draw(due.into_iter());
        if let (Some(next), Some(timer)) = (next, &self.layouts.waited_timer) {
            timer.set(&self.loop_handle, next);
        }
    }

    /// A toplevel acknowledged a configure: if a layout waits for it and it waits for its turn to draw (see
    /// [`Ri3::let_waited_draw`]), it has it at once, as what it draws next is its answer.
    pub fn waited_acked(&mut self, surface: &WlSurface) {
        if self.layouts.waited_drew.values().all(|drew| drew.due.is_none()) {
            return;
        }
        let Some(id) = self.windows.find_by_surface(surface).as_ref().and_then(Windows::id_of) else { return };
        if let Some(drew) = self.layouts.waited_drew.get_mut(&id)
            && drew.due.take().is_some()
        {
            drew.let_at = Instant::now();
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

    /// Marks the outputs whose part of the layout on the screen shows `window` for a redraw (all of them where the
    /// layout does not show it), for a commit of a window the space has on no output: one it has just mapped, before
    /// `space.refresh()` recorded its outputs, or one without a picture yet (a new window later with its first one than
    /// its layout waited).
    pub fn damage_where_shown(&mut self, window: &Window) {
        let shown = Windows::id_of(window)
            .and_then(|id| self.layouts.last_shown_windows.iter().find(|(shown, ..)| *shown == id));
        let Some(&(.., seen)) = shown else {
            self.needs_redraw = true;
            return;
        };
        let seen = Rectangle::new((seen.x, seen.y).into(), (seen.width, seen.height).into());
        for output in self.space.outputs() {
            let shows = self.space.output_geometry(output).is_some_and(|geometry| geometry.overlaps(seen));
            if shows && !self.damaged_outputs.contains(output) {
                self.damaged_outputs.push(output.clone());
            }
        }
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
            if self.layouts.applying_held {
                // With the layout it drew for, see `take_drawn_sizes`.
                self.layouts.drew_own_size.push(id);
            } else {
                self.apply_layout();
            }
        }
    }
}

/// A new window's first picture waits for the other windows of its layout, and with it the window's turn to draw the
/// next one (its frame callback). It gets that turn at once instead: what it draws meanwhile, often its contents, such
/// as a terminal's text, is shown with the layout in place of the first picture, not a frame later. Only once, and
/// once more after it drew its focus, so a window that draws all the time does not spin while it waits.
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
fn configure_toplevel(window: &Window, toplevel: &ToplevelSurface, p: &Placement) -> Option<(Serial, bool)> {
    let focused = |states: &ToplevelState| states.states.contains(xdg_toplevel::State::Activated);
    let mut focus = toplevel.with_committed_state(|state| state.map(focused)) != Some(p.focused);
    toplevel.with_pending_state(|state| {
        if focused(state) != p.focused {
            focus = true;
        }
        place_toplevel(state, p);
    });
    if !toplevel.is_initial_configure_sent() {
        return Some((toplevel.send_configure(), focus));
    }
    if drew_its_size(window, toplevel, p, true) {
        return None;
    }
    toplevel.send_pending_configure().map(|serial| (serial, focus))
}

/// Whether all that [`configure_toplevel`] would tell a floating window of `p` is a size it has: the one it drew in
/// answer to the last configure, which it acknowledged and committed, and which its container took (a terminal rounds
/// the size it is given to whole characters, a dialog chooses its own). Told it once more, the window would draw that
/// size again for nothing (a toolkit draws anew for every configure).
///
/// With `take`, that size counts as told from now on, as if the last configure had said it (as smithay itself forgets a
/// decoration mode the window can no longer be told): what it is told next is compared with that size, and so is what
/// it draws (see [`has_drawn`]). It is told the size it was told before when a layout gives it that again, which it
/// does not have, and the size it has rides along with the next configure that tells it something else, as it would
/// have been told it.
fn drew_its_size(window: &Window, toplevel: &ToplevelSurface, p: &Placement, take: bool) -> bool {
    let wanted = Size::from((p.rect.width, p.rect.height));
    if !p.floating || p.fullscreen || p.app_fullscreen || p.natural_size || window.geometry().size != wanted {
        return false;
    }
    with_states(toplevel.wl_surface(), |states| {
        let Some(role) = states.data_map.get::<XdgToplevelSurfaceData>() else { return false };
        let mut role = role.lock().unwrap();
        let role = &mut *role;
        let mut cached = states.cached_state.get::<ToplevelCachedState>();
        let Some(committed) = cached.current().last_acked.as_mut() else { return false };
        if !role.pending_configures().is_empty() {
            return false;
        }
        let Some(acked) = role.last_acked.as_mut().filter(|acked| acked.serial == committed.serial) else { return false };
        let mut placed = role.server_pending.clone().unwrap_or_else(|| acked.state.clone());
        place_toplevel(&mut placed, p);
        let mut told = acked.state.clone();
        told.size = placed.size;
        if placed != told {
            return false;
        }
        if take {
            (acked.state.size, committed.state.size) = (placed.size, placed.size);
            role.server_pending = Some(placed);
        }
        true
    })
}

/// What a window is told of `p`: its size and state.
fn place_toplevel(state: &mut ToplevelState, p: &Placement) {
    use xdg_toplevel::State;
    if p.natural_size {
        state.size = None;
    } else if p.rect.width > 0 && p.rect.height > 0 {
        state.size = Some((p.rect.width, p.rect.height).into());
    }
    // Only a window that asked for fullscreen is told so; one a command made fullscreen fills the output like a tile,
    // floating or not, and keeps its tabs and toolbars.
    let tiled = !p.floating || p.fullscreen;
    let tiled = [State::TiledLeft, State::TiledRight, State::TiledTop, State::TiledBottom].map(|s| (s, tiled));
    for (flag, on) in tiled.into_iter().chain([(State::Fullscreen, p.app_fullscreen), (State::Activated, p.focused)]) {
        if on {
            state.states.set(flag);
        } else {
            state.states.unset(flag);
        }
    }
}

/// Whether `layout` tells the windows nobody sees nothing that `previous`, the layout they were told last, did not: each
/// of them was hidden there as well, in the same place and state. The windows are mostly in the same order in both.
fn hidden_unchanged(previous: &Snapshot, layout: &Snapshot) -> bool {
    layout.windows.iter().enumerate().all(|(i, p)| {
        layout.is_seen(p) || {
            let old = previous.windows.get(i).filter(|o| o.window == p.window).or_else(|| previous.placement(p.window));
            old.is_some_and(|old| old == p && !previous.is_seen(old))
        }
    })
}

/// Whether [`configure_toplevel`] would tell `toplevel` anything for `p`, without telling it.
#[cfg(debug_assertions)]
fn would_configure(window: &Window, toplevel: &ToplevelSurface, p: &Placement) -> bool {
    if !toplevel.is_initial_configure_sent() || toplevel.has_pending_changes() {
        return true;
    }
    let placed = toplevel.with_pending_state(|state| {
        let mut placed = state.clone();
        place_toplevel(&mut placed, p);
        placed != *state
    });
    placed && !drew_its_size(window, toplevel, p, false)
}

/// The smallest rectangle around `a` and `b`.
fn around(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect::new(x, y, (a.x + a.width).max(b.x + b.width) - x, (a.y + a.height).max(b.y + b.height) - y)
}

/// How long a refresh of the monitor that shows `window` takes.
fn refresh_interval(space: &smithay::desktop::Space<Window>, window: &Window) -> Duration {
    let output = space.outputs_for_element(window).into_iter().next();
    let refresh = output.and_then(|o| o.current_mode()).map(|mode| mode.refresh).filter(|mhz| *mhz > 0);
    refresh.map_or(crate::frames::FRAME_INTERVAL, |mhz| Duration::from_nanos(1_000_000_000_000 / mhz as u64))
}

/// The name of the monitor that shows `window` in `layout`.
fn output_of(layout: &Snapshot, window: WindowId) -> Option<&str> {
    let shows = |item: &Item| matches!(item, Item::Window { window: w, .. } if *w == window);
    layout.outputs.iter().find(|o| o.items.iter().any(shows)).map(|o| o.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);

    #[test]
    fn each_window_told_something_answers_with_two_pictures_on_its_own_monitor() {
        let mut answers = Answers::default();
        let now = Instant::now();
        assert!(!answers.owed(None, now), "nobody was told anything");
        answers.tell(A, Some("DP-1"), now);
        answers.tell(B, Some("DP-2"), now);
        assert!(answers.owed(Some("DP-1"), now) && answers.owed(None, now));
        assert!(!answers.owed(Some("HDMI-1"), now), "a frame waits only for windows on its own monitor");
        assert!(!answers.owed(Some("DP-1"), now + RESPONSE + Duration::from_millis(1)), "not after the answer");

        assert_eq!(answers.drew(A, now), Some("DP-1"), "its answer");
        assert!(!answers.owed(Some("DP-1"), now));
        assert_eq!(answers.drew(A, now), Some("DP-1"), "and the picture after it");
        assert_eq!(answers.drew(A, now), None, "what it draws after that is its own pace");

        answers.held(B);
        assert!(!answers.owed(Some("DP-2"), now), "a commit held for the layout is an answer");
        assert_eq!(answers.drew(B, now), None, "which is in the layout's own frame");
        assert_eq!(answers.drew(B, now), Some("DP-2"), "the picture after it may follow at once");
        assert_eq!(answers.drew(B, now), None);

        // Multiple commits held back for one layout (e.g. a new window that drew ahead) are merged into
        // the layout's own frame and still leave the one immediate follow-up picture after it.
        answers.tell(B, Some("DP-2"), now);
        answers.held(B);
        answers.held(B);
        assert_eq!(answers.drew(B, now), None, "first held commit");
        assert_eq!(answers.drew(B, now), None, "second held commit, merged into the same layout frame");
        assert_eq!(answers.drew(B, now), Some("DP-2"), "follow-up picture after the layout");
        assert_eq!(answers.drew(B, now), None);
        assert_eq!(answers.drew(WindowId(3), now), None, "nobody told it anything");

        answers.tell(A, Some("DP-2"), now);
        assert!(answers.owed(Some("DP-2"), now), "told again, it owes a new answer");
        assert_eq!(answers.drew(A, now), Some("DP-2"), "on the monitor that shows it now");
        answers.tell(A, Some("DP-1"), now);
        assert_eq!(answers.drew(A, now + RESPONSE + Duration::from_millis(1)), None, "too late to be an answer");
    }
}
