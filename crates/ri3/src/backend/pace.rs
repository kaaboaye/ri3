//! When to draw the next frame after one reached the monitor.
//!
//! Drawing at once would be the safe choice, but whatever happens after that has to wait for the frame after it: while
//! something moves on the screen, the answer to a key press would come a whole refresh later than it could. So the next
//! frame is drawn as late as possible, with time in reserve for drawing it. Nobody can tell how much the GPU needs, so
//! a frame that came too late makes the reserve larger, if need be until frames are drawn at once again.

use std::time::Duration;

/// The reserve on top of what drawing takes the processor: for the GPU, the kernel, and timers that fire late.
const RESERVE: Duration = Duration::from_millis(5);
/// How much more there is after a frame came too late…
const STEP: Duration = Duration::from_millis(3);
/// … until none did for this long.
const FORGIVEN: Duration = Duration::from_secs(120);
/// Less than this is not worth waiting for.
const SHORTEST: Duration = Duration::from_millis(1);

/// The pace of one monitor. Times are those of the kernel's monotonic clock.
#[derive(Debug, Default)]
pub struct Pace {
    /// How long the slowest of the last frames took to draw.
    slowest: Duration,
    /// The extra reserve, and since when it has not been touched.
    extra: Duration,
    since: Duration,
    /// When the monitor shows the next picture.
    next: Option<Duration>,
    /// When the frame on its way should be on the monitor, if it was drawn in time for that.
    expected: Option<Duration>,
}

impl Pace {
    /// A frame was on the monitor at `vblank`. Returns when to start drawing the next one, if that is not now.
    pub fn presented(&mut self, vblank: Duration, refresh: Duration, now: Duration) -> Option<Duration> {
        if self.expected.take().is_some_and(|expected| vblank > expected + refresh / 2) {
            self.extra = (self.extra + STEP).min(refresh);
            self.since = vblank;
        } else if vblank.saturating_sub(self.since) > FORGIVEN {
            self.extra = self.extra.saturating_sub(STEP);
            self.since = vblank;
        }
        let next = vblank + refresh;
        self.next = Some(next);
        let start = next.checked_sub(RESERVE + self.slowest + self.extra)?;
        (start >= now + SHORTEST).then_some(start)
    }

    /// A frame was drawn and is on its way to the monitor.
    pub fn queued(&mut self, started: Duration, finished: Duration) {
        let took = finished.saturating_sub(started);
        self.slowest = took.max(self.slowest.mul_f64(0.98));
        self.expected = self.next.take().filter(|next| finished < *next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFRESH: Duration = Duration::from_micros(16_667);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_frame_is_drawn_late() {
        let mut pace = Pace::default();
        assert_eq!(pace.presented(ms(1000), REFRESH, ms(1000)), Some(ms(1000) + REFRESH - RESERVE));
        pace.queued(ms(1011), ms(1013));
        let start = pace.presented(ms(1000) + REFRESH, REFRESH, ms(1017)).unwrap();
        assert_eq!(start, ms(1000) + REFRESH * 2 - RESERVE - ms(2), "drawing took 2 ms");
    }

    #[test]
    fn a_fast_monitor_leaves_no_time_to_wait() {
        let mut pace = Pace::default();
        assert_eq!(pace.presented(ms(1000), Duration::from_micros(5500), ms(1000)), None);
    }

    #[test]
    fn missed_frames_make_it_careful_for_a_while() {
        let mut pace = Pace::default();
        let mut vblank = ms(1000);
        let mut start = pace.presented(vblank, REFRESH, vblank);
        for _ in 0..5 {
            let Some(at) = start else { break };
            pace.queued(at, at);
            vblank += REFRESH * 2;
            start = pace.presented(vblank, REFRESH, vblank);
        }
        assert_eq!(start, None, "back to drawing at once");
        for _ in 0..7 {
            vblank += FORGIVEN + ms(1);
            start = pace.presented(vblank, REFRESH, vblank);
        }
        assert!(start.is_some(), "tries again");
    }

    #[test]
    fn a_frame_drawn_after_a_pause_cannot_be_late() {
        let mut pace = Pace::default();
        pace.presented(ms(1000), REFRESH, ms(1000));
        pace.queued(ms(5000), ms(5001));
        pace.presented(ms(5030), REFRESH, ms(5030));
        assert_eq!(pace.extra, Duration::ZERO);
    }
}
