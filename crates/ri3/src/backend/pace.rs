//! When to draw the next frame for a monitor.
//!
//! A frame drawn at once is queued long before the monitor takes it, and whatever happens after that has to wait for
//! the refresh after it: what windows draw in answer to a change of focus or workspace, the next key, a key right after
//! the pointer moved. So frames are drawn as late as possible, also after a pause, with time in reserve for drawing
//! them. Nobody can tell how much the GPU needs, so a frame that came too late makes the reserve larger, if need be
//! until frames are drawn at once again.
//!
//! When the monitor refreshes comes from the kernel: the time of the last vblank, see `udev::last_vblank`.

use std::time::Duration;

/// The reserve on top of what drawing takes the processor: for the GPU, the kernel, and timers that fire late. At most
/// a third of the refresh, so that monitors at 144 Hz or more still have time to wait.
const RESERVE: Duration = Duration::from_micros(2_500);
/// How much more there is after a frame came too late (at most a fifth of the refresh)…
const STEP: Duration = Duration::from_millis(2);
/// … until none did for this long.
const FORGIVEN: Duration = Duration::from_secs(30);
/// Less than this is not worth waiting for.
const SHORTEST: Duration = Duration::from_micros(500);
/// How many of the last frames tell how long drawing takes.
const RECENT: usize = 8;
/// How long the time of a vblank tells when the next ones come, where the kernel cannot be asked. The monitor's clock
/// is not the processor's.
const TRUSTED: Duration = Duration::from_secs(1);
/// A monitor that showed no frame for this many refreshes is quiet (see [`Pace::quiet`]).
const QUIET: u32 = 4;

/// The rhythm of a monitor's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// From one vblank to the next.
    pub refresh: Duration,
    /// The blanking interval. The kernel tells the time of a vblank as when the monitor starts showing the new picture,
    /// at its end, but a frame has to be there at its start.
    pub blanking: Duration,
}

impl Timing {
    /// From a mode's pixel clock in kHz and its lines.
    pub fn of_mode(clock: u32, htotal: u16, vtotal: u16, vdisplay: u16) -> Option<Timing> {
        let lines = |count: u16| Duration::from_nanos(u64::from(htotal) * u64::from(count) * 1_000_000 / u64::from(clock.max(1)));
        let refresh = lines(vtotal);
        (!refresh.is_zero()).then(|| Timing { refresh, blanking: lines(vtotal.saturating_sub(vdisplay)) })
    }

    fn reserve(&self) -> Duration {
        RESERVE.min(self.refresh / 3)
    }

    fn step(&self) -> Duration {
        STEP.min(self.refresh / 5)
    }
}

/// The pace of one monitor. Times are those of the kernel's monotonic clock.
#[derive(Debug, Default)]
pub struct Pace {
    /// How long the last frames took to draw on the processor.
    recent: [Duration; RECENT],
    /// How many frames are in `recent` (at most [`RECENT`]).
    drawn: usize,
    slot: usize,
    /// The extra reserve, and since when it has not been touched.
    extra: Duration,
    since: Duration,
    /// The last vblank the monitor reported.
    last_vblank: Option<Duration>,
    /// The vblank the frame that waits for its time to be drawn is meant for.
    aim: Option<Duration>,
    /// When the frame on its way should be on the monitor, if it was drawn in time for that.
    expected: Option<Duration>,
}

impl Pace {
    fn slowest(&self) -> Duration {
        self.recent.iter().copied().max().unwrap_or_default()
    }

    /// The quickest of the last frames, once there were a few: how soon a frame started now can be on its way at best.
    fn quickest(&self) -> Duration {
        if self.drawn < RECENT / 2 {
            return Duration::ZERO;
        }
        self.recent[..self.drawn].iter().copied().min().unwrap_or_default()
    }

    /// A frame was on the monitor at `vblank`: if it came a refresh later than it was meant to, the reserve grows.
    pub fn presented(&mut self, vblank: Duration, timing: Timing) {
        self.last_vblank = Some(vblank);
        if self.expected.take().is_some_and(|expected| vblank > expected + timing.refresh / 2) {
            self.extra = (self.extra + timing.step()).min(timing.refresh);
            self.since = vblank;
        } else if vblank.saturating_sub(self.since) > FORGIVEN {
            self.extra = self.extra.saturating_sub(timing.step());
            self.since = vblank;
        }
    }

    /// Whether it is known when the monitor refreshes: by the kernel's `last` vblank or a recent one it reported.
    pub fn knows_rhythm(&self, last: Option<Duration>, now: Duration) -> bool {
        last.is_some() || self.last_vblank.is_some_and(|vblank| now.saturating_sub(vblank) < TRUSTED)
    }

    /// Whether the monitor showed no frame in its last few refreshes, as far as it was told.
    pub fn quiet(&self, now: Duration, timing: Timing) -> bool {
        self.last_vblank.is_none_or(|vblank| now.saturating_sub(vblank) > timing.refresh * QUIET)
    }

    /// Whether the last vblank reported by the kernel is recent enough that another `wait_vblank` ioctl is unnecessary.
    pub fn has_fresh_vblank(&self, now: Duration) -> bool {
        self.last_vblank.is_some_and(|vblank| now.saturating_sub(vblank) < Duration::from_millis(100))
    }

    /// The first vblank after `now` a frame drawn now can reach, by the kernel's `last` vblank or the last one this
    /// monitor reported. With a frame `queued`, the one after the vblank that frame waits for.
    fn next_vblank(&self, last: Option<Duration>, timing: Timing, now: Duration, queued: bool) -> Option<Duration> {
        let last = last.or(self.last_vblank.filter(|vblank| now.saturating_sub(*vblank) < TRUSTED))?;
        // Inside the blanking interval the kernel already tells the end of it, which may still be to come.
        let refreshes = now.saturating_sub(last).as_nanos() / timing.refresh.as_nanos() + 1 + u128::from(queued);
        Some(last + timing.refresh * u32::try_from(refreshes).ok()?)
    }

    /// The last moment drawing a frame can start so that it is on the monitor at the next vblank it can still reach.
    /// `None` if that has passed, or nobody knows when the monitor refreshes.
    pub fn deadline(&self, last: Option<Duration>, timing: Timing, now: Duration, queued: bool) -> Option<Duration> {
        let next = self.next_vblank(last, timing, now, queued)?;
        self.start_for(next, timing, now)
    }

    /// Until when windows may be waited for to draw what a new layout told them (a new focus), on a monitor in step with
    /// vblank: as [`Pace::deadline`], but where not even the quickest of the last frames would reach the next vblank
    /// any more, for the one after it. The layout shown at once would only reach that one as well, and what the windows
    /// draw would come a refresh after it.
    pub fn answer_deadline(&self, last: Option<Duration>, timing: Timing, now: Duration, queued: bool) -> Option<Duration> {
        let mut next = self.next_vblank(last, timing, now, queued)?;
        // At most a quarter of the refresh: after a few slow frames, a quick one could still reach the next vblank.
        let unreachable = (timing.blanking + self.quickest()).min(timing.refresh / 4);
        if !queued && next.saturating_sub(now) < unreachable {
            next += timing.refresh;
        }
        self.start_for(next, timing, now)
    }

    /// The last moment drawing a frame can start so that it is on the monitor at the vblank `next`.
    fn start_for(&self, next: Duration, timing: Timing, now: Duration) -> Option<Duration> {
        let start = next.checked_sub(timing.blanking + timing.reserve() + self.slowest() + self.extra)?;
        (start >= now + SHORTEST).then_some(start)
    }

    /// When to start drawing the next frame, if that is not now.
    pub fn start(&mut self, last: Option<Duration>, timing: Timing, now: Duration) -> Option<Duration> {
        let start = self.deadline(last, timing, now, false);
        self.aim = start.and_then(|_| self.next_vblank(last, timing, now, false));
        start
    }

    /// A frame was drawn and is on its way to the monitor. `paced`: it waited for the time [`Pace::start`] gave.
    pub fn queued(&mut self, started: Duration, finished: Duration, paced: bool) {
        let before = self.slowest();
        let took = finished.saturating_sub(started);
        self.recent[self.slot] = took;
        self.slot = (self.slot + 1) % RECENT;
        self.drawn = (self.drawn + 1).min(RECENT);
        let aim = self.aim.take();
        // Only a frame that waited, and was drawn as quickly as the ones before, says anything about the reserve: a
        // frame that took longer already makes drawing count longer for the next ones.
        self.expected = aim.filter(|next| paced && took <= before + SHORTEST && finished < *next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ_60: Timing = Timing { refresh: Duration::from_micros(16_667), blanking: Duration::ZERO };
    const HZ_144: Timing = Timing { refresh: Duration::from_micros(6_944), blanking: Duration::ZERO };
    const HZ_240: Timing = Timing { refresh: Duration::from_micros(4_167), blanking: Duration::ZERO };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_timing_of_a_mode() {
        // 1024x768 at 60 Hz (VESA): 1344 × 806 pixels at 65 MHz.
        let timing = Timing::of_mode(65_000, 1344, 806, 768).unwrap();
        assert_eq!(timing.refresh.as_micros(), 16_665);
        assert_eq!(timing.blanking.as_micros(), 785);
        assert_eq!(Timing::of_mode(65_000, 0, 806, 768), None);
    }

    #[test]
    fn a_frame_is_drawn_late() {
        let mut pace = Pace::default();
        pace.presented(ms(1000), HZ_60);
        let first = ms(1000) + HZ_60.refresh - RESERVE;
        assert_eq!(pace.start(None, HZ_60, ms(1000)), Some(first));
        pace.queued(first, first + ms(2), true);
        pace.presented(ms(1000) + HZ_60.refresh, HZ_60);
        let start = pace.start(None, HZ_60, ms(1017)).unwrap();
        assert_eq!(start, ms(1000) + HZ_60.refresh * 2 - RESERVE - ms(2), "drawing took 2 ms");
    }

    #[test]
    fn a_monitor_without_frames_for_a_few_refreshes_is_quiet() {
        let mut pace = Pace::default();
        assert!(pace.quiet(ms(1000), HZ_60), "it never showed a frame");
        pace.presented(ms(1000), HZ_60);
        assert!(!pace.quiet(ms(1000) + HZ_60.refresh * 2, HZ_60), "frames follow each other");
        assert!(pace.quiet(ms(1000) + HZ_60.refresh * 5, HZ_60));
    }

    #[test]
    fn after_a_pause_by_the_kernels_vblank() {
        let mut pace = Pace::default();
        assert_eq!(pace.start(None, HZ_60, ms(1002)), None, "nobody knows when the monitor refreshes");
        let start = pace.start(Some(ms(1000) - HZ_60.refresh * 30), HZ_60, ms(1002)).unwrap();
        assert_eq!(start, ms(1000) + HZ_60.refresh - RESERVE);
        assert_eq!(pace.start(Some(ms(1000)), HZ_60, ms(1015)), None, "too late to wait");
        pace.presented(ms(1000), HZ_60);
        assert!(pace.start(None, HZ_60, ms(1002)).is_some(), "the last vblank the monitor reported");
        assert_eq!(pace.start(None, HZ_60, ms(1002) + TRUSTED), None, "but not for long");
    }

    #[test]
    fn the_frame_has_to_be_there_when_blanking_starts() {
        let timing = Timing { blanking: ms(1), ..HZ_60 };
        let pace = Pace::default();
        assert_eq!(pace.deadline(Some(ms(1000)), timing, ms(1002), false), Some(ms(1000) + HZ_60.refresh - RESERVE - ms(1)));
    }

    #[test]
    fn after_a_queued_frame_the_vblank_after() {
        let pace = Pace::default();
        let deadline = pace.deadline(Some(ms(1000)), HZ_60, ms(1003), false).unwrap();
        assert_eq!(pace.deadline(Some(ms(1000)), HZ_60, ms(1003), true), Some(deadline + HZ_60.refresh));
        let later = ms(1003) + HZ_60.refresh * 100;
        assert_eq!(pace.deadline(Some(ms(1000)), HZ_60, later, false), Some(deadline + HZ_60.refresh * 100));
    }

    #[test]
    fn fast_monitors_wait_too() {
        let mut pace = Pace::default();
        pace.queued(ms(100), ms(101), false);
        let start = pace.start(Some(ms(1000)), HZ_144, ms(1000)).expect("144 Hz");
        assert!(start > ms(1002) && start < ms(1004), "{start:?}");
        let start = pace.start(Some(ms(1000)), HZ_240, ms(1000)).expect("240 Hz");
        assert!(start > ms(1001) && start < ms(1003), "{start:?}");
    }

    #[test]
    fn a_frame_drawn_at_once_cannot_be_late() {
        let mut pace = Pace::default();
        pace.presented(ms(1000), HZ_60);
        assert_eq!(pace.start(None, HZ_60, ms(1016)), None);
        pace.queued(ms(1016), ms(1016) + Duration::from_micros(500), false);
        pace.presented(ms(1000) + HZ_60.refresh * 2, HZ_60);
        assert_eq!(pace.extra, Duration::ZERO);
    }

    #[test]
    fn missed_frames_make_it_careful_for_a_while() {
        let mut pace = Pace::default();
        let mut vblank = ms(1000);
        pace.presented(vblank, HZ_60);
        let mut start = pace.start(None, HZ_60, vblank);
        for _ in 0..10 {
            let Some(at) = start else { break };
            pace.queued(at, at, true);
            vblank += HZ_60.refresh * 2;
            pace.presented(vblank, HZ_60);
            start = pace.start(None, HZ_60, vblank);
        }
        assert_eq!(start, None, "back to drawing at once");
        for _ in 0..10 {
            vblank += FORGIVEN + ms(1);
            pace.presented(vblank, HZ_60);
        }
        assert!(pace.start(None, HZ_60, vblank).is_some(), "tries again");
    }

    #[test]
    fn slow_drawing_is_not_blamed_on_the_reserve() {
        let mut pace = Pace::default();
        pace.presented(ms(1000), HZ_60);
        let start = pace.start(None, HZ_60, ms(1000)).unwrap();
        pace.queued(start, start + ms(5), true);
        pace.presented(ms(1000) + HZ_60.refresh * 2, HZ_60);
        assert_eq!(pace.extra, Duration::ZERO);
        assert_eq!(pace.slowest(), ms(5));
    }

    #[test]
    fn a_slow_frame_is_forgotten() {
        let mut pace = Pace::default();
        pace.queued(ms(100), ms(108), true);
        for i in 0..RECENT as u64 {
            pace.queued(ms(200 + i * 16), ms(201 + i * 16), true);
        }
        assert_eq!(pace.slowest(), ms(1));
    }

    /// Eight frames drawn in `took` each.
    fn drawing_takes(took: Duration) -> Pace {
        let mut pace = Pace::default();
        for i in 0..RECENT as u64 {
            pace.queued(ms(100 + i * 17), ms(100 + i * 17) + took, false);
        }
        pace
    }

    #[test]
    fn answers_are_waited_for_until_the_refresh_after_one_no_frame_can_reach() {
        let timing = Timing { blanking: ms(1), ..HZ_60 };
        let pace = drawing_takes(ms(2));
        let (v1, v2) = (ms(1000) + timing.refresh, ms(1000) + timing.refresh * 2);
        let wait_for = |vblank: Duration| Some(vblank - timing.blanking - RESERVE - ms(2));
        // 2 ms before v1: the blanking interval (1 ms) and the quickest frame (2 ms) do not fit in.
        let now = v1 - ms(2);
        assert_eq!(pace.deadline(Some(ms(1000)), timing, now, false), None, "a frame is drawn at once");
        assert_eq!(pace.answer_deadline(Some(ms(1000)), timing, now, false), wait_for(v2));
        // With a frame queued for v1, the next one it can reach is v2 already.
        assert_eq!(pace.answer_deadline(Some(ms(1000)), timing, now, true), wait_for(v2));
        // 4 ms before v1 a quick frame still reaches it: the first change is not put off.
        assert_eq!(pace.answer_deadline(Some(ms(1000)), timing, v1 - ms(4), false), None);
        // Early enough: as for any frame.
        assert_eq!(pace.answer_deadline(Some(ms(1000)), timing, ms(1002), false), wait_for(v1));
    }

    #[test]
    fn no_refresh_is_given_up_before_a_few_frames_tell_how_quick_drawing_is() {
        let mut pace = Pace::default();
        for i in 0..RECENT as u64 / 2 - 1 {
            pace.queued(ms(100 + i * 17), ms(102 + i * 17), false);
        }
        let v1 = ms(1000) + HZ_60.refresh;
        assert_eq!(pace.answer_deadline(Some(ms(1000)), HZ_60, v1 - ms(1), false), None);
        pace.queued(ms(200), ms(202), false);
        assert!(pace.answer_deadline(Some(ms(1000)), HZ_60, v1 - ms(1), false).is_some());
    }

    #[test]
    fn slow_frames_give_up_at_most_a_quarter_of_the_refresh() {
        // After slow frames (8 ms) the next vblank is given up only within its last quarter of a refresh, and here not
        // waited for at all, as without answers.
        let pace = drawing_takes(ms(8));
        for timing in [HZ_60, HZ_144, HZ_240] {
            let v1 = ms(1000) + timing.refresh;
            let now = v1 - timing.refresh / 4;
            assert_eq!(pace.answer_deadline(Some(ms(1000)), timing, now, false), None, "{timing:?}");
        }
        let pace = drawing_takes(Duration::from_micros(300));
        let v1 = ms(1000) + HZ_144.refresh;
        let now = v1 - Duration::from_micros(200);
        let deadline = pace.answer_deadline(Some(ms(1000)), HZ_144, now, false).expect("144 Hz");
        assert_eq!(deadline, v1 + HZ_144.refresh - HZ_144.reserve() - Duration::from_micros(300));
    }
}
