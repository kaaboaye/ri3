//! How long changes take from what caused them to the monitor, and what they waited for. `ri3-msg -t timings` prints
//! the last ones, so a desktop that feels slow can be looked at while it is used: nothing has to be turned on first,
//! because keeping this costs nothing worth mentioning. `tests/perf/latency.py` reads it too.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ri3_tree::WindowId;
use smithay::backend::input::InputTime;
use serde::{Serialize, Serializer};

use crate::frames::frame_time;
use crate::state::Ri3;

/// How many changes are kept.
const KEPT: usize = 300;
/// A layout later than this after a command is not its doing.
const RELATED: Duration = Duration::from_millis(5);

/// One new layout on its way to the screen. Times are milliseconds since `at`.
#[derive(Debug, Serialize)]
struct Change {
    /// The command, or what a window did.
    cause: String,
    /// How long ago that was when somebody asked for this list.
    #[serde(serialize_with = "ago", rename = "ago")]
    at: Instant,
    /// When the key or button that caused it went down, by the kernel's clock: negative, by as long as it waited to be
    /// handled.
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<f64>,
    /// When the windows were asked for their new sizes: later than 0 if another layout was in the way.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<f64>,
    /// The windows that had to draw a new size or focus, and when they had. `null`: not yet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    windows: Vec<Drawn>,
    /// When the layout became the one to draw.
    #[serde(skip_serializing_if = "Option::is_none")]
    shown: Option<f64>,
    /// When the first picture with it was drawn and on its way to a monitor.
    #[serde(skip_serializing_if = "Option::is_none")]
    rendered: Option<f64>,
    /// When the first picture with it was on a monitor. Missing if it looked the same as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    presented: Option<f64>,
    #[serde(skip)]
    state: State,
}

#[derive(Debug, Serialize)]
struct Drawn {
    #[serde(serialize_with = "ser_rc_str")]
    window: Rc<str>,
    drew: Option<f64>,
    #[serde(skip)]
    id: WindowId,
}

fn ser_rc_str<S: Serializer>(s: &Rc<str>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(s)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Another layout is in the way.
    Queued,
    /// Waiting for its windows.
    Asked,
    Shown,
    /// Part of a frame that is on its way to the monitor.
    Rendered,
    Done,
}

#[derive(Default)]
pub struct Timings {
    changes: VecDeque<Change>,
    /// What happened last, when, and when the input that led to it happened (ms before).
    cause: Option<(String, Instant, Option<f64>)>,
    /// When the key or button being handled went down (`CLOCK_MONOTONIC`).
    input: Option<Duration>,
    /// Cached `"{class}#{id}"` labels per window so layout changes do not allocate strings.
    window_names: HashMap<WindowId, Rc<str>>,
}

fn ms(since: Instant, until: Instant) -> f64 {
    (until.saturating_duration_since(since).as_secs_f64() * 10_000.0).round() / 10.0
}

fn ago<S: Serializer>(at: &Instant, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_f64(ms(*at, Instant::now()))
}

impl Timings {
    /// Something happens that may change the layout. The first cause counts: a command may lead to others.
    pub fn cause(&mut self, what: impl Into<String>) {
        let now = Instant::now();
        if self.cause.as_ref().is_none_or(|(_, at, _)| now.duration_since(*at) >= RELATED) {
            let input = self.input.map(|at| -(frame_time().saturating_sub(at).as_secs_f64() * 10_000.0).round() / 10.0);
            self.cause = Some((what.into(), now, input));
        }
    }

    /// A key or button went down or up at `time`, and is being handled until [`Timings::handled`].
    pub fn input(&mut self, time: InputTime) {
        self.input = Some(Duration::from_micros(time.micros()));
    }

    pub fn handled(&mut self) {
        self.input = None;
    }

    /// There is a new layout to show.
    pub fn queued(&mut self) {
        let now = Instant::now();
        let related = self.cause.take().filter(|(_, at, _)| now.duration_since(*at) < RELATED);
        let (cause, at, input) = related.unwrap_or_else(|| ("a window".into(), now, None));
        if self.changes.len() == KEPT {
            self.changes.pop_front();
        }
        let (asked, shown, rendered, presented, windows) = (None, None, None, None, Vec::new());
        self.changes.push_back(Change { cause, at, input, asked, windows, shown, rendered, presented, state: State::Queued });
    }

    /// The queued layout (and those it replaced) got its turn: these windows have to draw a new size or focus.
    pub fn asked<'a>(&mut self, windows: impl IntoIterator<Item = (WindowId, Option<&'a str>)>) {
        let now = Instant::now();
        let queued = self.changes.iter().filter(|c| c.state == State::Queued).count();
        if queued == 0 {
            return;
        }
        let mut drawn: Vec<Drawn> = Vec::new();
        for (id, class) in windows {
            let class = class.unwrap_or("");
            let label = match self.window_names.get(&id) {
                Some(cached) if cached.rfind('#').is_some_and(|i| &cached[..i] == class) => {
                    cached.clone()
                }
                _ => {
                    let s: Rc<str> = format!("{class}#{}", id.0).into();
                    self.window_names.insert(id, s.clone());
                    s
                }
            };
            drawn.push(Drawn { window: label, drew: None, id });
        }
        let mut remaining = queued;
        for change in self.changes.iter_mut().filter(|c| c.state == State::Queued) {
            change.state = State::Asked;
            change.asked = Some(ms(change.at, now));
            remaining -= 1;
            change.windows = if remaining == 0 {
                std::mem::take(&mut drawn)
            } else {
                drawn.iter().map(|d| Drawn { window: d.window.clone(), drew: None, id: d.id }).collect()
            };
        }
    }

    pub fn forget(&mut self, window: WindowId) {
        self.window_names.remove(&window);
    }

    /// A window drew the size or focus it was told last, in time for its layout or late.
    pub fn drew(&mut self, window: WindowId) {
        let now = Instant::now();
        for change in self.changes.iter_mut().rev().filter(|c| c.state != State::Queued) {
            let Some(drawn) = change.windows.iter_mut().find(|w| w.id == window) else { continue };
            if drawn.drew.is_some() {
                break;
            }
            drawn.drew = Some(ms(change.at, now));
        }
    }

    /// The layout the windows were asked for is now the one to draw.
    pub fn shown(&mut self) {
        let now = Instant::now();
        for change in self.changes.iter_mut().filter(|c| c.state == State::Asked) {
            change.state = State::Shown;
            change.shown = Some(ms(change.at, now));
        }
    }

    /// A frame was drawn: it is on its way to the monitor, or no different from the one that is there.
    pub fn rendered(&mut self, damage: bool) {
        let now = Instant::now();
        for change in self.changes.iter_mut().filter(|c| c.state == State::Shown) {
            change.state = if damage { State::Rendered } else { State::Done };
            change.rendered = damage.then(|| ms(change.at, now));
        }
    }

    /// A change waits to hear when its frame reached the monitor.
    pub fn awaits_presentation(&self) -> bool {
        self.changes.iter().any(|c| c.state == State::Rendered)
    }

    /// The last frame was on the monitor `late` ago.
    pub fn presented(&mut self, late: Duration) {
        let at = Instant::now().checked_sub(late).unwrap_or_else(Instant::now);
        for change in self.changes.iter_mut().filter(|c| c.state == State::Rendered) {
            change.state = State::Done;
            change.presented = Some(ms(change.at, at));
        }
    }
}

impl Ri3 {
    /// Answers `ri3-msg -t timings`: the last changes, the oldest first. `clear` as the payload forgets them.
    pub fn timings_reply(&mut self, payload: &[u8]) -> Vec<u8> {
        let reply = serde_json::to_vec(&self.timings.changes).expect("timings serialize");
        if payload == b"clear" {
            self.timings.changes.clear();
        }
        reply
    }

    /// A window's name in the list.
    pub fn name_in_timings(&self, id: WindowId) -> String {
        let class = self.tree.find_window(id).and_then(|con| self.tree.get(con).window.as_ref()?.class.as_deref());
        format!("{}#{}", class.unwrap_or(""), id.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WindowId = WindowId(1);

    #[test]
    fn a_layout_is_followed_to_the_monitor() {
        let mut t = Timings::default();
        t.input(InputTime::from_micros(frame_time().saturating_sub(Duration::from_millis(2)).as_micros() as u64));
        t.cause("split h");
        t.handled();
        t.queued();
        t.asked([(A, Some("a"))]);
        t.queued();
        t.drew(A);
        t.shown();
        t.rendered(true);
        t.presented(Duration::ZERO);
        let first = &t.changes[0];
        assert_eq!((first.cause.as_str(), first.state), ("split h", State::Done));
        assert!(first.windows[0].drew.is_some() && first.shown.is_some() && first.presented.is_some());
        assert!(first.rendered.is_some() && first.input.is_some_and(|ms| ms <= -2.0), "{first:?}");
        let second = &t.changes[1];
        assert_eq!((second.cause.as_str(), second.state, second.asked, second.input), ("a window", State::Queued, None, None));
    }

    #[test]
    fn a_late_window_counts_for_every_layout_that_waits_for_it() {
        let mut t = Timings::default();
        for _ in 0..2 {
            t.queued();
            t.asked([(A, Some("a"))]);
            t.shown();
        }
        t.drew(A);
        assert!(t.changes.iter().all(|c| c.windows[0].drew.is_some()));
    }

    #[test]
    fn window_label_updates_when_class_with_hash_shortens() {
        let mut t = Timings::default();
        t.queued();
        t.asked([(A, Some("a#b"))]);
        assert_eq!(t.changes[0].windows[0].window.as_ref(), "a#b#1");
        t.queued();
        t.asked([(A, Some("a"))]);
        assert_eq!(t.changes[1].windows[0].window.as_ref(), "a#1");
    }
}
