//! What holds up the whole desktop: a turn of the event loop that takes longer than [`LONG`] says so in the log, with
//! how long it took and the step it spent most of that in (`a turn of the event loop took long`), and so does a single
//! wait for Xwayland on one of ri3's own connections, with what it asked (`waited long for Xwayland`, see
//! `ri3_keeper::x11::on_slow_wait`). smithay's window manager waits for Xwayland without telling: that shows as the
//! step `X11 events`.
//!
//! Steps are named where ri3 handles an event source or does a part of the work after them; time in sources without a
//! name counts as [`UNNAMED`]. A step costs two readings of the kernel's coarse clock (without the hardware clock) and
//! nothing else, and nothing wakes up for it: the turn itself is timed by the watchdog's heartbeat, which reads that
//! clock anyway (see `crate::watchdog`), so turns are measured where the watchdog runs (with Xwayland or under
//! ri3-session).

use std::cell::Cell;
use std::time::Duration;

/// A turn or a wait this long holds up keys and pictures noticeably.
pub const LONG: Duration = Duration::from_millis(100);

/// What a turn does outside of the named steps.
const UNNAMED: &str = "an event source without a name";

/// The step a turn is in: what, since when, and whether it lasts until the next one begins (see [`begin`]).
#[derive(Clone, Copy)]
struct Current {
    what: &'static str,
    since: Duration,
    open: bool,
}

thread_local! {
    /// When the turn going on began; `None` between turns, and on other threads.
    static BEGAN: Cell<Option<Duration>> = const { Cell::new(None) };
    static CURRENT: Cell<Current> = const { Cell::new(Current { what: UNNAMED, since: Duration::ZERO, open: false }) };
    /// The longest stretch of one step in this turn.
    static LONGEST: Cell<(&'static str, Duration)> = const { Cell::new(("", Duration::ZERO)) };
    /// What this turn waited for Xwayland in waits longer than [`LONG`].
    static X11_WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// The monotonic clock to a few milliseconds, which the kernel gives without reading the hardware clock.
pub fn now() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // Safety: a plain system call (in the vDSO) that writes `time`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// The event loop woke up at `now` (a [`now`]).
pub fn turn_began(now: Duration) {
    BEGAN.set(Some(now));
    CURRENT.set(Current { what: UNNAMED, since: now, open: false });
    LONGEST.set(("", Duration::ZERO));
    X11_WAITED.set(Duration::ZERO);
}

/// The event loop is about to sleep at `now`: tells about the turn if it took long.
pub fn turn_ended(now: Duration) {
    switch(UNNAMED, false, now);
    let Some(began) = BEGAN.take() else { return };
    let took = now.saturating_sub(began);
    if took > LONG {
        let (step, step_took) = LONGEST.get();
        let waited_for_x11 = X11_WAITED.get();
        tracing::info!(?took, step, ?step_took, ?waited_for_x11, "a turn of the event loop took long");
    }
}

/// Names what the turn does until the guard goes away. Then it goes on with the step it was in before.
#[must_use]
pub fn step(what: &'static str) -> Step {
    Step(switch(what, false, now()))
}

/// Names what the turn does from now on until another step begins: for where ri3 cannot hold a guard, as when smithay
/// calls it for an X11 event after it waited for Xwayland. Inside a step of [`step`] it changes nothing (smithay asks for
/// its window manager while it handles Wayland clients too).
pub fn begin(what: &'static str) {
    let current = CURRENT.get();
    if current.open || current.what == UNNAMED {
        switch(what, true, now());
    }
}

/// See [`step`].
pub struct Step(Current);

impl Drop for Step {
    fn drop(&mut self) {
        // An open step ended where this one began.
        let outer = if self.0.open { UNNAMED } else { self.0.what };
        switch(outer, false, now());
    }
}

/// Ends the step going on at `now` and begins `what`. Returns the step that ended.
fn switch(what: &'static str, open: bool, now: Duration) -> Current {
    let ended = CURRENT.get();
    if BEGAN.get().is_some() {
        let took = now.saturating_sub(ended.since);
        if took > LONGEST.get().1 {
            LONGEST.set((ended.what, took));
        }
    }
    CURRENT.set(Current { what, since: now, open });
    ended
}

/// One wait for Xwayland on one of ri3's connections took longer than [`LONG`] (`ri3_keeper::x11::on_slow_wait`), on
/// any thread.
pub fn slow_x11_wait(waited: Duration, what: &'static str) {
    let in_turn = BEGAN.get().is_some();
    X11_WAITED.set(X11_WAITED.get() + waited);
    let step = if in_turn { CURRENT.get().what } else { "" };
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("?");
    tracing::info!(?waited, what, thread, step, "waited long for Xwayland");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn the_longest_stretch_counts() {
        turn_began(at(1000));
        switch("Wayland clients", false, at(1010));
        switch("X11 events", true, at(1020));
        // A nested step returns to the unnamed rest, not to an open one.
        let ended = switch("drawing", false, at(1500));
        assert_eq!(ended.what, "X11 events");
        let outer = if ended.open { UNNAMED } else { ended.what };
        switch(outer, false, at(1510));
        assert_eq!(CURRENT.get().what, UNNAMED);
        assert_eq!(LONGEST.get(), ("X11 events", at(480)));
        turn_ended(at(1600));
        assert_eq!(BEGAN.get(), None);
    }

    #[test]
    fn an_open_step_does_not_take_over_a_named_one() {
        turn_began(at(2000));
        let named = switch("Wayland clients", false, at(2000));
        begin("X11 events");
        assert_eq!(CURRENT.get().what, "Wayland clients");
        drop(Step(named));
        begin("X11 events");
        assert_eq!(CURRENT.get().what, "X11 events");
        turn_ended(at(2001));
    }

    #[test]
    fn steps_outside_of_turns_are_not_counted() {
        BEGAN.set(None);
        LONGEST.set(("", Duration::ZERO));
        let step = step("looking around");
        drop(step);
        assert_eq!(LONGEST.get(), ("", Duration::ZERO));
    }
}
