//! Layout transactions: a new layout is shown only once every window it resizes has drawn itself at its new
//! size, so the screen goes from one complete layout to the next without half-resized frames in between.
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
    /// Windows asked for a new size: the configure serial to wait for, and whether they drew it.
    windows: HashMap<WindowId, Wait>,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Wait {
    serial: u32,
    ready: bool,
    /// Whether the layout waits for the window. Others only have their commits held back until it is shown.
    waited: bool,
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

    /// The newest layout, whether or not it is on screen yet.
    pub fn latest(&self) -> &L {
        self.queued.as_ref().or(self.in_flight.as_ref().map(|t| &t.layout)).unwrap_or(&self.current)
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Whether the transaction in flight waits for `window` to draw.
    pub fn is_waiting(&self, window: WindowId) -> bool {
        self.in_flight.as_ref().is_some_and(|t| t.windows.contains_key(&window))
    }

    /// Queues a layout, replacing one that was queued before. Start it with [`Transactions::take_next`] and
    /// [`Transactions::begin`].
    pub fn queue(&mut self, layout: L) {
        self.queued = Some(layout);
    }

    /// The queued layout, if nothing is in flight. The caller configures its windows, then calls
    /// [`Transactions::begin`].
    pub fn take_next(&mut self) -> Option<L> {
        if self.in_flight.is_some() { None } else { self.queued.take() }
    }

    /// Starts a transaction that waits for `windows` (with their configure serials) until `deadline`. Without
    /// windows to wait for, the layout is current at once; returns whether that happened.
    pub fn begin(&mut self, layout: L, windows: impl IntoIterator<Item = (WindowId, u32)>, deadline: Instant) -> bool {
        self.begin_holding(layout, windows, [], deadline)
    }

    /// Like [`Transactions::begin`], and holds back the commits that answer the configures of `held` too, without
    /// waiting for them: windows the layout hides, or too slow to be waited for, would show their new size in the old
    /// layout otherwise.
    pub fn begin_holding(
        &mut self,
        layout: L,
        waited: impl IntoIterator<Item = (WindowId, u32)>,
        held: impl IntoIterator<Item = (WindowId, u32)>,
        deadline: Instant,
    ) -> bool {
        debug_assert!(self.in_flight.is_none(), "one transaction at a time");
        let wait = |waited| move |(id, serial)| (id, Wait { serial, ready: false, waited });
        let mut windows: HashMap<WindowId, Wait> = held.into_iter().map(wait(false)).collect();
        windows.extend(waited.into_iter().map(wait(true)));
        if !windows.values().any(|w| w.waited) {
            self.current = layout;
            return true;
        }
        self.in_flight = Some(InFlight { layout, windows, deadline });
        false
    }

    /// Whether a commit of `window`, made after it acknowledged the configure `serial`, has its contents for the
    /// layout in flight. Such commits are held back until the transaction completes.
    pub fn includes(&self, window: WindowId, serial: u32) -> bool {
        let wait = self.in_flight.as_ref().and_then(|t| t.windows.get(&window));
        wait.is_some_and(|wait| reached(serial, wait.serial))
    }

    /// A window finished drawing contents that the transaction [includes](Transactions::includes). Returns
    /// whether it was the last one, so the transaction can complete now.
    pub fn drew(&mut self, window: WindowId, serial: u32) -> bool {
        if !self.includes(window, serial) {
            return false;
        }
        let Some(t) = &mut self.in_flight else { return false };
        if let Some(wait) = t.windows.get_mut(&window) {
            wait.ready = true;
        }
        t.is_complete()
    }

    /// Stops waiting for a window that went away. Returns whether the transaction can complete now.
    pub fn forget(&mut self, window: WindowId) -> bool {
        let Some(t) = &mut self.in_flight else { return false };
        t.windows.remove(&window).is_some() && t.is_complete()
    }

    /// When the transaction in flight gives up waiting.
    pub fn deadline(&self) -> Option<Instant> {
        self.in_flight.as_ref().map(|t| t.deadline)
    }

    /// The windows that have not drawn their new size yet.
    pub fn missing(&self) -> Vec<WindowId> {
        let waiting = self.in_flight.iter().flat_map(|t| t.windows.iter());
        waiting.filter(|(_, w)| w.waited && !w.ready).map(|(id, _)| *id).collect()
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
    fn is_complete(&self) -> bool {
        self.windows.values().all(|w| w.ready || !w.waited)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const A: WindowId = WindowId(1);
    const B: WindowId = WindowId(2);

    fn soon() -> Instant {
        Instant::now() + Duration::from_millis(200)
    }

    /// Queues and starts a layout, like the compositor does when nothing is in flight.
    fn start(t: &mut Transactions<&'static str>, layout: &'static str, windows: &[(WindowId, u32)]) -> bool {
        t.queue(layout);
        let next = t.take_next().expect("nothing in flight");
        t.begin(next, windows.iter().copied(), soon())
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
        assert!(t.includes(A, 10) && !t.drew(A, 10));
        assert_eq!(*t.current(), "old", "A alone must not show the new layout");
        assert_eq!(t.missing(), [B]);
        assert!(t.drew(B, 11));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
    }

    #[test]
    fn commits_for_older_configures_do_not_count() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 10)]);
        assert!(!t.includes(A, 9));
        assert!(!t.includes(B, 10), "B is not resized");
        assert!(t.drew(A, 12), "a newer configure includes the older one");
    }

    #[test]
    fn held_windows_are_held_but_not_waited_for() {
        let mut t = Transactions::new("old");
        t.queue("new");
        let next = t.take_next().unwrap();
        assert!(!t.begin_holding(next, [(A, 10)], [(B, 4)], soon()));
        assert!(t.includes(B, 4), "B's commit for the new layout is held back");
        assert_eq!(t.missing(), [A], "but not waited for");
        assert!(!t.drew(B, 4));
        assert!(t.drew(A, 10));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
    }

    #[test]
    fn a_layout_that_only_holds_is_current_at_once() {
        let mut t = Transactions::new("old");
        t.queue("new");
        let next = t.take_next().unwrap();
        assert!(t.begin_holding(next, [], [(B, 4)], soon()));
        assert_eq!(*t.current(), "new");
        assert!(!t.includes(B, 4));
    }

    #[test]
    fn serials_wrap_around() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, u32::MAX)]);
        assert!(!t.includes(A, u32::MAX - 1));
        assert!(t.drew(A, 3));
    }

    #[test]
    fn layouts_computed_meanwhile_collapse_into_the_latest() {
        let mut t = Transactions::new("old");
        start(&mut t, "first", &[(A, 1)]);
        t.queue("second");
        t.queue("third");
        assert_eq!(t.take_next(), None, "one transaction at a time");
        assert_eq!(*t.latest(), "third");
        assert!(t.drew(A, 1));
        t.complete();
        assert_eq!(*t.current(), "first");
        assert_eq!(t.take_next(), Some("third"));
    }

    #[test]
    fn a_closed_window_is_not_waited_for() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        assert!(t.includes(A, 1) && !t.drew(A, 1));
        assert!(t.forget(B));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
        assert!(!t.forget(B), "nothing left to complete");
    }

    #[test]
    fn at_the_deadline_the_layout_is_shown_without_the_missing_windows() {
        let mut t = Transactions::new("old");
        start(&mut t, "new", &[(A, 1), (B, 2)]);
        assert!(t.deadline().is_some());
        assert!(t.includes(A, 1) && !t.drew(A, 1));
        assert!(t.complete());
        assert_eq!(*t.current(), "new");
        assert_eq!(t.deadline(), None);
        assert!(!t.includes(B, 2), "B's late commit simply applies");
        assert!(!t.drew(B, 2), "its GPU finishing later changes nothing");
    }
}
