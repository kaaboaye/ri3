//! How long changes take from what caused them to the monitor, and what they waited for. `ri3-msg -t timings` prints
//! the last ones, so a desktop that feels slow can be looked at while it is used: nothing has to be turned on first,
//! because keeping this costs nothing worth mentioning. `tests/perf/latency.py` reads it too.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ri3_tree::WindowId;
use serde::{Serialize, Serializer};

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
    /// When the windows were asked for their new sizes: later than 0 if another layout was in the way.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<f64>,
    /// The windows that had to draw a new size, and when they had. `null`: not yet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    windows: Vec<Drawn>,
    /// When the layout became the one to draw.
    #[serde(skip_serializing_if = "Option::is_none")]
    shown: Option<f64>,
    /// When the first picture with it was on a monitor. Missing if it looked the same as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    presented: Option<f64>,
    #[serde(skip)]
    state: State,
}

#[derive(Debug, Serialize)]
struct Drawn {
    window: String,
    drew: Option<f64>,
    #[serde(skip)]
    id: WindowId,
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
    /// What happened last, and when.
    cause: Option<(String, Instant)>,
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
        if self.cause.as_ref().is_none_or(|(_, at)| now.duration_since(*at) >= RELATED) {
            self.cause = Some((what.into(), now));
        }
    }

    /// There is a new layout to show.
    pub fn queued(&mut self) {
        let now = Instant::now();
        let related = self.cause.take().filter(|(_, at)| now.duration_since(*at) < RELATED);
        let (cause, at) = related.unwrap_or_else(|| ("a window".into(), now));
        if self.changes.len() == KEPT {
            self.changes.pop_front();
        }
        let (asked, shown, presented) = (None, None, None);
        self.changes.push_back(Change { cause, at, asked, windows: Vec::new(), shown, presented, state: State::Queued });
    }

    /// The queued layout (and those it replaced) got its turn: these windows have to draw a new size.
    pub fn asked(&mut self, windows: &[(WindowId, String)]) {
        let now = Instant::now();
        for change in self.changes.iter_mut().filter(|c| c.state == State::Queued) {
            change.state = State::Asked;
            change.asked = Some(ms(change.at, now));
            change.windows = windows.iter().map(|(id, name)| Drawn { window: name.clone(), drew: None, id: *id }).collect();
        }
    }

    /// A window drew the size it was asked for last, in time for its layout or late.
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
        for change in self.changes.iter_mut().filter(|c| c.state == State::Shown) {
            change.state = if damage { State::Rendered } else { State::Done };
        }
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
        let class = self.tree.find_window(id).and_then(|con| self.tree.get(con).window.as_ref()?.class.clone());
        format!("{}#{}", class.unwrap_or_default(), id.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WindowId = WindowId(1);

    #[test]
    fn a_layout_is_followed_to_the_monitor() {
        let mut t = Timings::default();
        t.cause("split h");
        t.queued();
        t.asked(&[(A, "a".into())]);
        t.queued();
        t.drew(A);
        t.shown();
        t.rendered(true);
        t.presented(Duration::ZERO);
        let first = &t.changes[0];
        assert_eq!((first.cause.as_str(), first.state), ("split h", State::Done));
        assert!(first.windows[0].drew.is_some() && first.shown.is_some() && first.presented.is_some());
        let second = &t.changes[1];
        assert_eq!((second.cause.as_str(), second.state, second.asked), ("a window", State::Queued, None));
    }

    #[test]
    fn a_late_window_counts_for_every_layout_that_waits_for_it() {
        let mut t = Timings::default();
        for _ in 0..2 {
            t.queued();
            t.asked(&[(A, "a".into())]);
            t.shown();
        }
        t.drew(A);
        assert!(t.changes.iter().all(|c| c.windows[0].drew.is_some()));
    }
}
