//! Layout transactions: a new layout is shown only once every window it resizes has drawn itself at its new
//! size, so the screen goes from one complete layout to the next without half-resized frames in between.
//!
//! Windows that gain or lose the focus mostly draw that at once (a terminal's cursor, a toolkit's inactive colors). The
//! layout waits a little for them too, so its first frame shows the change complete: drawn at once without them, the
//! next frame would come one refresh of the monitor later. Windows told anything else are not waited for, but what they
//! draw in answer is held back like the rest: it belongs to the new layout, not to the one on screen.
//!
//! At most one transaction is in flight. Layouts computed meanwhile replace each other in a one-element queue:
//! while a border is dragged, clients are asked for a new size only after they drew the previous one, and
//! always for the latest one. A deadline keeps clients that do not answer from holding up the others.
//!
//! This module is the bookkeeping only. The compositor sends the configures, holds back the surface commits
//! of windows that are ready early, and applies everything at once when a transaction completes.

use std::collections::HashMap;
use std::time::Instant;

use crate::con::WindowId;

/// Layouts on their way to the screen. `L` is the compositor's description of a layout.
#[derive(Debug)]
pub struct Transactions<L> {
    current: L,
    in_flight: Option<InFlight<L>>,
    queued: Option<L>,
}

#[derive(Debug)]
struct InFlight<L> {
    layout: L,
    /// Windows sent a configure: its serial, what is expected of them, and whether they drew it.
    windows: HashMap<WindowId, Wait>,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Wait {
    serial: u32,
    expect: Expect,
    ready: bool,
}

/// What a transaction expects of a window it sent a configure to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// Its contents at the new size: the layout waits for them until its deadline.
    Size,
    /// Its contents in a new state that it usually draws at once, such as having the focus: the layout waits for them
    /// until this moment, if that is before its deadline.
    Answer(Instant),
    /// Nothing in particular: what it draws in answer is held back until the layout is shown, but not waited for. Windows
    /// the layout hides, or too slow to be waited for, would show their new size in the old layout otherwise.
    Nothing,
}

impl Wait {
    /// Until when the layout waits for the window, if at all.
    fn until(&self, deadline: Instant) -> Option<Instant> {
        match self.expect {
            _ if self.ready => None,
            Expect::Size => Some(deadline),
            Expect::Answer(until) => Some(until.min(deadline)),
            Expect::Nothing => None,
        }
    }
}

/// Whether `serial` is `wanted` or newer, with wrap-around.
fn reached(serial: u32, wanted: u32) -> bool {
    serial.wrapping_sub(wanted) < u32::MAX / 2
}

impl<L> Transactions<L> {
    pub fn new(current: L) -> Transactions<L> {
        Transactions { current, in_flight: None, queued: None }
    }

    /// The layout on screen.
    pub fn current(&self) -> &L {
        &self.current
    }

    /// Takes `layout` in place of the one on screen, while no other is on its way: the one just completed, with what
    /// its windows drew for it (a floating window's container takes the size the window chose).
    pub fn replace_current(&mut self, layout: L) {
        debug_assert!(self.in_flight.is_none() && self.queued.is_none(), "another layout is on its way");
        self.current = layout;
    }

    /// The newest layout, whether or not it is on screen yet.
    pub fn latest(&self) -> &L {
        self.queued.as_ref().or(self.in_flight.as_ref().map(|t| &t.layout)).unwrap_or(&self.current)
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Whether `window` takes part in the transaction in flight: what it draws for it is held back.
    pub fn is_waiting(&self, window: WindowId) -> bool {
        self.in_flight.as_ref().is_some_and(|t| t.windows.contains_key(&window))
    }

    /// Whether the transaction in flight still waits for `window` to draw.
    pub fn waits_for(&self, window: WindowId) -> bool {
        let t = self.in_flight.as_ref();
        t.and_then(|t| t.windows.get(&window)).is_some_and(|w| t.is_some_and(|t| w.until(t.deadline).is_some()))
    }

    /// Queues a layout, replacing one that was queued before. Start it with [`Transactions::take_next`] and
    /// [`Transactions::begin`].
    pub fn queue(&mut self, layout: L) {
        self.queued = Some(layout);
    }

    /// Whether a layout is queued and nothing is in flight: [`Transactions::take_next`] would return it.
    pub fn has_next(&self) -> bool {
        self.in_flight.is_none() && self.queued.is_some()
    }

    /// The queued layout, if nothing is in flight. The caller configures its windows, then calls
    /// [`Transactions::begin`].
    pub fn take_next(&mut self) -> Option<L> {
        if self.in_flight.is_some() { None } else { self.queued.take() }
    }

    /// Starts a transaction for the windows that were sent a configure (with its serial), which waits for them as
    /// they are expected to answer, at most until `deadline`. Without windows to wait for after `now`, the layout is
    /// current at once; returns whether that happened.
    pub fn begin(
        &mut self,
        layout: L,
        windows: impl IntoIterator<Item = (WindowId, u32, Expect)>,
        now: Instant,
        deadline: Instant,
    ) -> bool {
        debug_assert!(self.in_flight.is_none(), "one transaction at a time");
        let windows: HashMap<WindowId, Wait> =
            windows.into_iter().map(|(id, serial, expect)| (id, Wait { serial, expect, ready: false })).collect();
        let t = InFlight { layout, windows, deadline };
        if t.due().is_none_or(|due| due <= now) {
            self.current = t.layout;
            return true;
        }
        self.in_flight = Some(t);
        false
    }

    /// Whether a commit of `window`, made after it acknowledged the configure `serial`, has its contents for the
    /// layout in flight. Such commits are held back until the transaction completes.
    pub fn includes(&self, window: WindowId, serial: u32) -> bool {
        let wait = self.in_flight.as_ref().and_then(|t| t.windows.get(&window));
        wait.is_some_and(|wait| reached(serial, wait.serial))
    }

    /// A window finished drawing contents that the transaction [includes](Transactions::includes). Returns
    /// whether that was the last one waited for at `now`, so the transaction can complete now.
    pub fn drew(&mut self, window: WindowId, serial: u32, now: Instant) -> bool {
        if !self.includes(window, serial) {
            return false;
        }
        let Some(t) = &mut self.in_flight else { return false };
        if let Some(wait) = t.windows.get_mut(&window) {
            wait.ready = true;
        }
        t.due().is_none_or(|due| due <= now)
    }

    /// A new window drew its first picture and only now hears that it has the focus: the layout waits until `until` for the
    /// picture that shows it, instead of a frame without it and one more with it. For a window the transaction
    /// [includes](Transactions::includes), in place of [`Transactions::drew`].
    pub fn await_first_focus(&mut self, window: WindowId, until: Instant) {
        if let Some(wait) = self.in_flight.as_mut().and_then(|t| t.windows.get_mut(&window)) {
            wait.expect = Expect::Answer(until);
            wait.ready = false;
        }
    }

    /// Stops waiting for a window that went away. Returns whether the transaction can complete now.
    pub fn forget(&mut self, window: WindowId, now: Instant) -> bool {
        let Some(t) = &mut self.in_flight else { return false };
        t.windows.remove(&window).is_some() && t.due().is_none_or(|due| due <= now)
    }

    /// Stops waiting for windows to draw a new focus; what they draw for the layout is still held back. Returns whether
    /// the transaction can complete now.
    pub fn stop_waiting_for_answers(&mut self) -> bool {
        let Some(t) = &mut self.in_flight else { return false };
        for wait in t.windows.values_mut().filter(|w| matches!(w.expect, Expect::Answer(_))) {
            wait.expect = Expect::Nothing;
        }
        t.due().is_none()
    }

    /// When the transaction in flight gives up waiting for the windows that have not drawn yet: at its deadline,
    /// or earlier if only answers are missing.
    pub fn due(&self) -> Option<Instant> {
        self.in_flight.as_ref().and_then(InFlight::due)
    }

    /// The windows that have not drawn their new size yet.
    pub fn missing(&self) -> Vec<WindowId> {
        self.waiting(|expect| expect == Expect::Size)
    }

    /// The windows that have not drawn the answer the transaction waited for.
    pub fn unanswered(&self) -> Vec<WindowId> {
        self.waiting(|expect| matches!(expect, Expect::Answer(_)))
    }

    fn waiting(&self, which: impl Fn(Expect) -> bool) -> Vec<WindowId> {
        let windows = self.in_flight.iter().flat_map(|t| t.windows.iter());
        windows.filter(|(_, w)| !w.ready && which(w.expect)).map(|(id, _)| *id).collect()
    }

    /// Makes the layout in flight current, complete or not. Returns whether there was one.
    pub fn complete(&mut self) -> bool {
        match self.in_flight.take() {
            Some(t) => {
                self.current = t.layout;
                true
            }
            None => false,
        }
    }
}

impl<L> InFlight<L> {
    /// Until when windows are waited for; `None` once none is.
    fn due(&self) -> Option<Instant> {
        self.windows.values().filter_map(|w| w.until(self.deadline)).max()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);

    type Configured = (WindowId, u32, Expect);

    fn now() -> Instant {
        Instant::now()
    }

    fn soon() -> Instant {
        now() + Duration::from_millis(200)
    }

    /// Queues and starts a layout, like the compositor does when nothing is in flight.
    fn start(t: &mut Transactions<&'static str>, layout: &'static str, windows: &[(WindowId, u32)]) -> bool {
        start_with(t, layout, &windows.iter().map(|&(id, serial)| (id, serial, Expect::Size)).collect::<Vec<_>>())
    }

    fn start_with(t: &mut Transactions<&'static str>, layout: &'static str, windows: &[Configured]) -> bool {
        t.queue(layout);
        let next = t.take_next().expect("nothing in flight");
        t.begin(next, windows.iter().copied(), now(), soon())
    }

    #[test]
    fn without_resizes_a_layout_is_current_at_once() {
        let mut t = Transactions::new("old");
        assert!(start(&mut t, "new", &[]));
        assert_eq!(*t.current(), "new");
        assert!(!t.is_in_flight());
    }

    #[test]
    fn waits_for_every_resized_window() {
        let mut t = Transactions::new("old");
        assert!(!start(&mut t, "new", &[(A, 10), (B, 11)]));
        assert!(t.is_waiting(A) && t.is_waiting(B) && !t.is_waiting(WindowId(3)));
        assert_eq!(*t.current(), "old");
        assert_eq!(*t.latest(), "new");
        assert!(t.includes(A, 10) && !t.drew(A, 10, now()));
        assert_eq!(*t.current(), "old", "A alone must not show the new layout");
        assert_eq!(t.missing(), [B]);
        assert!(t.drew(B, 11, now()));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
    }

    #[test]
    fn commits_for_older_configures_do_not_count() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 10)]);
        assert!(!t.includes(A, 9));
        assert!(!t.includes(B, 10), "B is not resized");
        assert!(t.drew(A, 12, now()), "a newer configure includes the older one");
    }

    #[test]
    fn serials_wrap_around() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, u32::MAX)]);
        assert!(!t.includes(A, u32::MAX - 1));
        assert!(t.drew(A, 3, now()));
    }

    #[test]
    fn layouts_computed_meanwhile_collapse_into_the_latest() {
        let mut t = Transactions::new("old");
        start(&mut t, "first", &[(A, 1)]);
        t.queue("second");
        t.queue("third");
        assert_eq!(t.take_next(), None, "one transaction at a time");
        assert_eq!(*t.latest(), "third");
        assert!(t.drew(A, 1, now()));
        t.complete();
        assert_eq!(*t.current(), "first");
        assert_eq!(t.take_next(), Some("third"));
    }

    #[test]
    fn a_new_window_draws_its_focus_with_its_first_picture() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        t.drew(A, 1, now());
        let until = now() + Duration::from_millis(50);
        t.await_first_focus(B, until);
        assert_eq!((t.missing(), t.unanswered(), t.due()), (vec![], vec![B], Some(until)), "its size is there");
        assert!(t.drew(B, 2, now()), "the next picture is the answer");
        // One that does not answer holds nothing up, also where another window is waited for longer.
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        t.await_first_focus(B, now());
        assert!(t.drew(A, 1, now() + Duration::from_millis(1)));
    }

    #[test]
    fn a_closed_window_is_not_waited_for() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        assert!(t.includes(A, 1) && !t.drew(A, 1, now()));
        assert!(t.forget(B, now()));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
        assert!(!t.forget(B, now()), "nothing left to complete");
    }

    #[test]
    fn at_the_deadline_the_layout_is_shown_without_the_missing_windows() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        assert!(t.due().is_some());
        assert!(t.includes(A, 1) && !t.drew(A, 1, now()));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
        assert_eq!(t.due(), None);
        assert!(!t.includes(B, 2), "B's late commit simply applies");
        assert!(!t.drew(B, 2, now()), "its GPU finishing later changes nothing");
    }

    #[test]
    fn held_windows_are_held_but_not_waited_for() {
        let mut t = Transactions::new("old");
        assert!(!start_with(&mut t, "new", &[(A, 10, Expect::Size), (B, 4, Expect::Nothing)]));
        assert!(t.includes(B, 4), "B's commit for the new layout is held back");
        assert_eq!(t.missing(), [A], "but not waited for");
        assert!(!t.drew(B, 4, now()));
        assert!(t.drew(A, 10, now()));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
    }

    #[test]
    fn a_layout_that_only_holds_is_current_at_once() {
        let mut t = Transactions::new("old");
        assert!(start_with(&mut t, "new", &[(B, 4, Expect::Nothing)]));
        assert_eq!(*t.current(), "new");
        assert!(!t.includes(B, 4));
    }

    #[test]
    fn answers_are_held_back_but_not_waited_for() {
        let mut t = Transactions::new("old");
        assert!(start_with(&mut t, "focus", &[(A, 3, Expect::Nothing)]), "nothing to wait for");
        assert!(!t.includes(A, 3), "and nothing in flight to hold answers for");
        assert!(!start_with(&mut t, "new", &[(A, 4, Expect::Size), (B, 5, Expect::Nothing)]));
        assert!(t.includes(B, 5), "B's answer belongs to the new layout");
        assert!(t.is_waiting(B) && !t.waits_for(B) && t.waits_for(A));
        assert!(!t.includes(B, 4));
        assert!(!t.drew(B, 5, now()), "B is not waited for");
        assert_eq!(t.missing(), [A]);
        assert!(t.drew(A, 4, now()));
        assert!(t.complete());
        assert!(!t.includes(B, 5), "once shown, nothing is held");
    }

    #[test]
    fn a_new_focus_is_waited_for_until_its_own_deadline() {
        let mut t = Transactions::new("old");
        let begun = now();
        let quick = begun + Duration::from_millis(5);
        assert!(!start_with(&mut t, "focus", &[(A, 1, Expect::Answer(quick)), (B, 2, Expect::Answer(quick))]));
        assert_eq!(t.due(), Some(quick));
        assert!(!t.drew(A, 1, begun));
        assert_eq!(t.unanswered(), [B]);
        assert!(t.drew(B, 2, begun), "both answered");
        t.complete();

        start_with(&mut t, "both", &[(A, 3, Expect::Size), (B, 4, Expect::Answer(quick))]);
        assert!(t.due() > Some(quick), "a resize is waited for longer");
        assert!(!t.drew(A, 3, begun), "B is still waited for");
        assert_eq!(t.due(), Some(quick));
        assert!(t.drew(A, 3, quick), "but not after its own deadline");
        assert_eq!((t.missing(), t.unanswered()), (vec![], vec![B]));
    }

    #[test]
    fn answers_are_not_waited_for_once_that_is_called_off() {
        let mut t = Transactions::new("old");
        let quick = now() + Duration::from_millis(5);
        start_with(&mut t, "focus", &[(A, 1, Expect::Answer(quick)), (B, 2, Expect::Size)]);
        assert!(!t.stop_waiting_for_answers(), "B still has to draw its size");
        assert!(t.includes(A, 1), "A's answer is still held back");
        assert!(t.drew(B, 2, now()));
        assert_eq!(t.unanswered(), Vec::<WindowId>::new(), "A was not late");
        t.complete();
        start_with(&mut t, "focus", &[(A, 3, Expect::Answer(quick))]);
        assert!(t.stop_waiting_for_answers());
    }

    #[test]
    fn the_layout_just_completed_takes_in_what_its_windows_drew() {
        let mut t = Transactions::new("old");
        start(&mut t, "float", &[(A, 1)]);
        assert!(t.drew(A, 1, now()));
        assert!(t.complete());
        t.replace_current("float, as drawn");
        assert_eq!((*t.current(), *t.latest(), t.has_next()), ("float, as drawn", "float, as drawn", false));
    }

    #[test]
    fn an_answer_that_cannot_come_in_time_is_not_waited_for() {
        let mut t = Transactions::new("old");
        let past = now();
        assert!(start_with(&mut t, "focus", &[(A, 1, Expect::Answer(past))]));
        assert_eq!(*t.current(), "focus");
    }
}
