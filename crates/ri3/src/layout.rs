//! Getting layouts from the tree onto the screen.
//!
//! Every change of the tree ends in [`Ri3::apply_layout`]: the new layout becomes a snapshot, its windows are
//! asked for their new sizes, and it replaces the one on screen once they have drawn themselves (see
//! `ri3_tree::transaction`). Until then the old layout stays, with the old contents: commits of windows that are
//! ready early are held back, so everything changes in the same frame.
//!
//! That is worth a frame or two, which most windows do not need, but not more ([`TIMEOUT`]). A window that took longer
//! the last time is not waited for at all, until it is quick again. It gets its place at once, where its old contents
//! are cut off or continued at the edge (see `crate::render::push_window`) until it has drawn itself.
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
use ri3_tree::transaction::Transactions;
use smithay::desktop::Window;
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::utils::Serial;
use smithay::wayland::compositor::{
    Barrier, BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, with_states,
};
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgToplevelSurfaceData};

use crate::state::Ri3;
use crate::windows::Windows;

/// How long windows may take to draw themselves at a new size before the layout is shown without them.
const TIMEOUT: Duration = Duration::from_millis(30);
/// Overrides [`TIMEOUT`] in milliseconds, for tests.
const TIMEOUT_ENV: &str = "RI3_LAYOUT_TIMEOUT_MS";

pub struct Layouts {
    transactions: Transactions<Rc<Snapshot>>,
    /// Commits of windows that drew their new size before the others, in the order they came.
    held: Vec<HeldCommit>,
    timer: Option<RegistrationToken>,
    /// The transaction completes at the end of this event loop iteration.
    finishing: bool,
    timeout: Duration,
    /// Windows that have not drawn the size they were asked for, and since when.
    asked: HashMap<WindowId, Instant>,
    /// Windows that took too long the last time: layouts do not wait for them.
    slow: HashSet<WindowId>,
}

/// A window that was asked for a new size, with the serial of that configure.
type Configured = (WindowId, u32);

struct HeldCommit {
    window: WindowId,
    /// The configure the window answered.
    serial: u32,
    /// Buffers of the window the GPU has not finished (see `crate::fences`).
    fences: Vec<u64>,
    barrier: Barrier,
    client: Client,
}

impl Default for Layouts {
    fn default() -> Layouts {
        let timeout = std::env::var(TIMEOUT_ENV).ok().and_then(|v| v.parse().ok()).map(Duration::from_millis);
        Layouts {
            transactions: Transactions::new(Rc::default()),
            held: Vec::new(),
            timer: None,
            finishing: false,
            timeout: timeout.unwrap_or(TIMEOUT),
            asked: HashMap::new(),
            slow: HashSet::new(),
        }
    }
}

impl Layouts {
    /// No layout waits for its windows.
    pub fn is_settled(&self) -> bool {
        !self.transactions.is_in_flight()
    }

    /// The layout on screen.
    pub fn current(&self) -> Rc<Snapshot> {
        self.transactions.current().clone()
    }
}

impl Ri3 {
    /// Computes the layout after a change of the tree and shows it as soon as its windows are ready.
    pub fn apply_layout(&mut self) {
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
        } else if !self.layouts.transactions.is_in_flight() {
            // Nothing moved, but an X11 client may have changed its own geometry: put it back.
            self.configure_windows(&layout, &layout);
        }
        self.update_foreign_toplevels();
        self.update_ewmh();
        self.update_ext_workspaces();
    }

    /// Starts the queued layout, unless another one is still waiting for its windows.
    fn start_layouts(&mut self) {
        while let Some(layout) = self.layouts.transactions.take_next() {
            let (resized, hidden, woken) = self.configure_windows(&layout, &self.layouts.current());
            self.let_draw(woken.into_iter());
            let names: Vec<_> = resized.iter().map(|(id, _)| (*id, self.name_in_timings(*id))).collect();
            self.timings.asked(&names);
            let now = Instant::now();
            // How long a window takes to open says nothing about how quick it is then.
            let open = resized.iter().map(|(id, _)| *id).filter(|id| self.windows.has_content(*id));
            self.layouts.asked.extend(open.map(|id| (id, now)));
            let (waited, slow): (Vec<_>, Vec<_>) = resized.into_iter().partition(|(id, _)| !self.layouts.slow.contains(id));
            let held = slow.into_iter().chain(hidden);
            if !self.layouts.transactions.begin_holding(layout, waited, held, now + self.layouts.timeout) {
                self.arm_layout_timer();
                return;
            }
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

    fn arm_layout_timer(&mut self) {
        let timer = Timer::from_duration(self.layouts.timeout);
        let token = self.loop_handle.insert_source(timer, |_, _, state| {
            state.layouts.timer = None;
            let missing = state.layouts.transactions.missing();
            tracing::debug!(?missing, "layout shown without waiting any longer");
            state.layouts.slow.extend(missing.into_iter().filter(|id| state.windows.has_content(*id)));
            state.finish_layout();
            TimeoutAction::Drop
        });
        match token {
            Ok(token) => self.layouts.timer = Some(token),
            // Without a timer a hung client could block the layout forever: do not wait at all.
            Err(_) => self.finish_layout_soon(),
        }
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

    /// Counts a window as ready for the layout once the GPU finished its first contents for it.
    fn window_ready(&mut self, window: WindowId) {
        let Some(first) = self.layouts.held.iter().find(|c| c.window == window) else { return };
        if !first.fences.is_empty() {
            return;
        }
        if self.layouts.transactions.drew(window, first.serial) {
            self.finish_layout_soon();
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
        self.layouts.asked.remove(&window);
        self.layouts.slow.remove(&window);
        if self.layouts.transactions.forget(window) {
            self.finish_layout_soon();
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
        if let Some(timer) = self.layouts.timer.take() {
            self.loop_handle.remove(timer);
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
        self.start_layouts();
    }

    /// Puts the windows where the current layout has them.
    pub fn show_layout(&mut self) {
        self.timings.shown();
        let layout = self.layouts.current();
        let placements: HashMap<WindowId, &Placement> = layout.windows.iter().map(|p| (p.window, p)).collect();
        // Back to front, floating windows above the tiling ones of every output.
        let mut shown = HashSet::new();
        for floating in [false, true] {
            for item in layout.outputs.iter().flat_map(|o| o.items.iter().rev()) {
                let Item::Window { window: id, rect, .. } = item else { continue };
                if placements.get(id).is_none_or(|p| p.floating != floating) || !shown.insert(*id) {
                    continue;
                }
                if let Some(window) = self.windows.get(*id).cloned() {
                    // Where the window itself starts. The space knows that a margin for its shadow is around it.
                    self.space.map_element(window, (rect.x, rect.y), false);
                }
            }
        }
        for id in placements.keys().filter(|id| !shown.contains(id)) {
            if let Some(window) = self.windows.get(*id).cloned() {
                self.space.unmap_elem(&window);
            }
        }
        self.closing.retain(|id| shown.contains(&id));
        let wants_icons = |item: &Item| matches!(item, Item::Title(title) if title.icon.is_some());
        if layout.outputs.iter().any(|o| o.items.iter().any(wants_icons)) {
            self.icons.start(&self.loop_handle);
        }
        self.refresh_pointer_focus();
        self.arm_hidden_frames();
        self.needs_redraw = true;
        self.layout_changed = true;
    }

    /// Tells every window its size and state. Returns the ones that have to draw a new size first, with the serial of
    /// the configure that asks for it: those somebody sees, and those nobody does. And the ones somebody will see that
    /// were told something or come into view (from `previous`, the layout on screen), to let them draw at once.
    fn configure_windows(&self, layout: &Snapshot, previous: &Snapshot) -> (Vec<Configured>, Vec<Configured>, Vec<WindowId>) {
        let (mut resized, mut hidden, mut woken) = (Vec::new(), Vec::new(), Vec::new());
        for p in &layout.windows {
            let Some(window) = self.windows.get(p.window) else { continue };
            let mut told = false;
            let serial = if let Some(x11) = window.x11_surface() {
                let serial = crate::xwayland::configure(x11, p.rect, p.visible, p.fullscreen, p.focused);
                told = serial.is_some();
                serial
            } else if let Some(toplevel) = window.toplevel() {
                let serial = configure_toplevel(toplevel, p);
                told = serial.is_some();
                serial.filter(|_| {
                    !self.windows.is_unborn(p) && !(self.windows.has_content(p.window) && has_drawn(window, toplevel, p))
                }).map(Into::into)
            } else {
                None
            };
            let seen = layout.is_seen(p);
            let revealed = !previous.placement(p.window).is_some_and(|old| previous.is_seen(old));
            if seen && (told || revealed) {
                woken.push(p.window);
            }
            if let Some(serial) = serial {
                if seen { &mut resized } else { &mut hidden }.push((p.window, serial));
            }
        }
        (resized, hidden, woken)
    }

    /// Whether what a window just committed (not held back for a layout) changes the picture. While a layout waits for
    /// its windows, a window that leaves the screen with it, or that is still to draw for it, is not worth a frame of the
    /// layout that is about to go: that frame would make the new layout wait for the one after.
    pub fn commit_needs_redraw(&self, window: &Window) -> bool {
        if self.space.element_location(window).is_none() {
            return false;
        }
        if !self.layouts.transactions.is_in_flight() {
            return true;
        }
        let Some(id) = Windows::id_of(window) else { return true };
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

/// Sends a toplevel its size and state if they changed.
fn configure_toplevel(toplevel: &ToplevelSurface, p: &Placement) -> Option<Serial> {
    use xdg_toplevel::State;
    toplevel.with_pending_state(|state| {
        if p.natural_size {
            state.size = None;
        } else if p.rect.width > 0 && p.rect.height > 0 {
            state.size = Some((p.rect.width, p.rect.height).into());
        }
        let tiled = [State::TiledLeft, State::TiledRight, State::TiledTop, State::TiledBottom].map(|s| (s, !p.floating));
        for (flag, on) in tiled.into_iter().chain([(State::Fullscreen, p.fullscreen), (State::Activated, p.focused)]) {
            if on {
                state.states.set(flag);
            } else {
                state.states.unset(flag);
            }
        }
    });
    if toplevel.is_initial_configure_sent() {
        toplevel.send_pending_configure()
    } else {
        Some(toplevel.send_configure())
    }
}
