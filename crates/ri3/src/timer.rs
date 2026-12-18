//! A one-shot calloop timer that stays registered on the event loop once created.
//!
//! Removing a timer whose event is already queued in the current `poll()` batch makes calloop warn
//! `Received an event for non-existent source`. Updating the deadline of an existing source in place
//! (or disarming it without removing it) avoids that race and avoids re-registering sources on every
//! layout or frame.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use smithay::reexports::calloop::timer::Timer;
use smithay::reexports::calloop::{
    EventSource, LoopHandle, Poll, PostAction, Readiness, RegistrationToken, Token, TokenFactory,
};

struct AlarmInner {
    due: Rc<Cell<Option<Instant>>>,
    token: RegistrationToken,
}

/// A reusable one-shot timer registered once on the event loop.
///
/// The callback given to the first [`Alarm::set`] (or [`Alarm::set_earlier`]) is kept for the lifetime
/// of the alarm; subsequent calls only update the deadline.
#[derive(Default)]
pub struct Alarm {
    inner: Option<AlarmInner>,
}

impl Alarm {
    /// When the alarm is currently due to fire, if armed.
    pub fn deadline(&self) -> Option<Instant> {
        self.inner.as_ref().and_then(|inner| inner.due.get())
    }

    /// Whether the alarm is currently armed.
    pub fn is_armed(&self) -> bool {
        self.deadline().is_some()
    }

    /// Arms or reschedules the alarm for `due`. Returns `false` only if inserting the source on the
    /// first call fails.
    pub fn set<D: 'static>(
        &mut self,
        handle: &LoopHandle<'static, D>,
        due: Instant,
        mut on_fire: impl FnMut(&mut D) + 'static,
    ) -> bool {
        if let Some(inner) = &self.inner {
            inner.due.set(Some(due));
            return handle.update(&inner.token).is_ok();
        }
        let shared = Rc::new(Cell::new(Some(due)));
        let source = AlarmSource { timer: Timer::from_deadline(due), due: shared.clone() };
        match handle.insert_source(source, move |(), &mut (), data| on_fire(data)) {
            Ok(token) => {
                self.inner = Some(AlarmInner { due: shared, token });
                true
            }
            Err(_) => false,
        }
    }

    /// Arms or pulls the alarm earlier to `due`, leaving an already-earlier deadline alone.
    pub fn set_earlier<D: 'static>(
        &mut self,
        handle: &LoopHandle<'static, D>,
        due: Instant,
        on_fire: impl FnMut(&mut D) + 'static,
    ) -> bool {
        if self.deadline().is_some_and(|at| at <= due) {
            return true;
        }
        self.set(handle, due, on_fire)
    }

    /// Disarms the alarm without removing its source from the event loop.
    pub fn cancel<D>(&mut self, handle: &LoopHandle<'static, D>) {
        if let Some(inner) = &self.inner
            && inner.due.take().is_some()
        {
            let _ = handle.update(&inner.token);
        }
    }

    /// Permanently removes the source from the event loop (for owners that are going away, such as a
    /// disconnected monitor).
    pub fn remove<D>(&mut self, handle: &LoopHandle<'static, D>) {
        if let Some(inner) = self.inner.take() {
            inner.due.set(None);
            handle.remove(inner.token);
        }
    }
}

struct AlarmSource {
    timer: Timer,
    due: Rc<Cell<Option<Instant>>>,
}

impl EventSource for AlarmSource {
    type Event = ();
    type Metadata = ();
    type Ret = ();
    type Error = std::io::Error;

    fn process_events<F>(&mut self, _readiness: Readiness, _token: Token, mut callback: F) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let Some(deadline) = self.due.get() else {
            // Disarmed by an earlier callback in the same poll() batch.
            return Ok(PostAction::Continue);
        };
        if Instant::now() < deadline {
            // Moved to a later deadline by an earlier callback in the same poll() batch.
            return Ok(PostAction::Reregister);
        }
        self.due.set(None);
        callback((), &mut ());
        Ok(PostAction::Reregister)
    }

    fn register(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> smithay::reexports::calloop::Result<()> {
        if let Some(deadline) = self.due.get() {
            self.timer.set_deadline(deadline);
            self.timer.register(poll, token_factory)?;
        }
        Ok(())
    }

    fn reregister(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> smithay::reexports::calloop::Result<()> {
        self.timer.unregister(poll)?;
        self.register(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
        self.timer.unregister(poll)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::SubscriberExt;

    use super::Alarm;

    struct Capture(Arc<Mutex<Vec<String>>>);

    struct Message(String);

    impl Visit for Message {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.0 = format!("{value:?}");
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: tracing_subscriber::layer::Context<'_, S>) {
            let mut msg = Message(String::new());
            event.record(&mut msg);
            self.0.lock().unwrap().push(msg.0);
        }
    }

    fn capture_logs(f: impl FnOnce()) -> Vec<String> {
        let messages = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Capture(messages.clone()));
        tracing::subscriber::with_default(subscriber, f);
        let guard = messages.lock().unwrap();
        guard.clone()
    }

    #[test]
    fn cancelling_ready_timer_in_same_batch_does_not_warn() {
        // First confirm the race with raw Timer::remove: removing a ready timer from an earlier callback
        // in the same poll() batch logs "Received an event for non-existent source".
        let raw_logs = capture_logs(|| {
            let mut event_loop: EventLoop<'static, Option<smithay::reexports::calloop::RegistrationToken>> =
                EventLoop::try_new().unwrap();
            let handle = event_loop.handle();
            let now = Instant::now();
            let second = handle.insert_source(Timer::from_deadline(now - Duration::from_millis(1)), |_, _, _| TimeoutAction::Drop).unwrap();
            let h = handle.clone();
            handle
                .insert_source(Timer::from_deadline(now - Duration::from_millis(2)), move |_, _, token| {
                    if let Some(t) = token.take() {
                        h.remove(t);
                    }
                    TimeoutAction::Drop
                })
                .unwrap();
            let mut state = Some(second);
            event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
        });
        assert!(
            raw_logs.iter().any(|m| m.contains("Received an event for non-existent source")),
            "expected calloop warning with raw remove, got {raw_logs:?}"
        );

        // With Alarm::cancel, the same batch emits no warning and never fires the cancelled alarm.
        struct State {
            alarm: Alarm,
            fired: usize,
        }
        let mut fired = 0;
        let alarm_logs = capture_logs(|| {
            let mut event_loop: EventLoop<'static, State> = EventLoop::try_new().unwrap();
            let handle = event_loop.handle();
            let now = Instant::now();
            let mut state = State { alarm: Alarm::default(), fired: 0 };
            assert!(state.alarm.set(&handle, now - Duration::from_millis(1), |s| s.fired += 1));
            let h = handle.clone();
            handle
                .insert_source(Timer::from_deadline(now - Duration::from_millis(2)), move |_, _, s| {
                    s.alarm.cancel(&h);
                    TimeoutAction::Drop
                })
                .unwrap();
            event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
            fired = state.fired;
        });
        assert_eq!(fired, 0);
        assert!(
            !alarm_logs.iter().any(|m| m.contains("Received an event for non-existent source")),
            "unexpected calloop warning with Alarm::cancel: {alarm_logs:?}"
        );
    }

    #[test]
    fn rescheduling_ready_alarm_in_same_batch_fires_at_new_deadline() {
        struct State {
            alarm: Alarm,
            fired: usize,
        }
        let mut fired_immediately = 0;
        let mut fired_after = 0;
        let mut elapsed = Duration::ZERO;
        let logs = capture_logs(|| {
            let mut event_loop: EventLoop<'static, State> = EventLoop::try_new().unwrap();
            let handle = event_loop.handle();
            let now = Instant::now();
            let mut state = State { alarm: Alarm::default(), fired: 0 };
            assert!(state.alarm.set(&handle, now - Duration::from_millis(1), |s| s.fired += 1));
            let h = handle.clone();
            let moved_at = Instant::now();
            handle
                .insert_source(Timer::from_deadline(now - Duration::from_millis(2)), move |_, _, s| {
                    s.alarm.set(&h, Instant::now() + Duration::from_millis(25), |s| s.fired += 1);
                    TimeoutAction::Drop
                })
                .unwrap();
            event_loop.dispatch(Duration::ZERO, &mut state).unwrap();
            fired_immediately = state.fired;
            while state.fired == 0 && moved_at.elapsed() < Duration::from_millis(300) {
                event_loop.dispatch(Duration::from_millis(50), &mut state).unwrap();
            }
            fired_after = state.fired;
            elapsed = moved_at.elapsed();
        });
        assert_eq!(fired_immediately, 0);
        assert_eq!(fired_after, 1);
        assert!(elapsed >= Duration::from_millis(20), "fired too early: {elapsed:?}");
        assert!(
            !logs.iter().any(|m| m.contains("Received an event for non-existent source")),
            "unexpected calloop warning: {logs:?}"
        );
    }

    #[test]
    fn rearming_alarm_from_its_own_callback_works() {
        struct State {
            alarm: Alarm,
            handle: smithay::reexports::calloop::LoopHandle<'static, State>,
            fired: usize,
        }
        let logs = capture_logs(|| {
            let mut event_loop: EventLoop<'static, State> = EventLoop::try_new().unwrap();
            let handle = event_loop.handle();
            let mut state = State { alarm: Alarm::default(), handle: handle.clone(), fired: 0 };
            fn on_fire(s: &mut State) {
                s.fired += 1;
                if s.fired < 3 {
                    let h = s.handle.clone();
                    s.alarm.set(&h, Instant::now() + Duration::from_millis(5), on_fire);
                }
            }
            assert!(state.alarm.set(&handle, Instant::now(), on_fire));
            let start = Instant::now();
            while state.fired < 3 && start.elapsed() < Duration::from_millis(300) {
                event_loop.dispatch(Duration::from_millis(50), &mut state).unwrap();
            }
            assert_eq!(state.fired, 3);
            assert!(!state.alarm.is_armed());
        });
        assert!(
            !logs.iter().any(|m| m.contains("Received an event for non-existent source")),
            "unexpected calloop warning: {logs:?}"
        );
    }
}
