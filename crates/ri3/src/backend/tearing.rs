//! Only the answer to a discrete action on a quiet monitor may tear, as on i3 without a compositor, where whatever is
//! drawn in answer to a key shows at once. Its first frame, whatever it shows, and after that only frames with a part of
//! the answer: a new layout, or what a window that the change told something (a new size, the focus) or brought into
//! view draws in answer to it, which often comes a frame later: a terminal's text after its first picture, a toolkit's
//! second picture after a new size, a tab that draws itself after the layout did not wait for it. Kept in step with
//! vblank, each of those would come a refresh after the frame before. Each window answers with two pictures at most,
//! its answer and the one after it (one it drew for the layout, which waited for it, is in the layout's own frame); what
//! it draws after that, and what windows draw that nobody told anything (scrolling, a terminal's output, a video, an
//! animation), stays in step with the monitor, as does everything on a monitor that keeps its own pace. Only shortly
//! after the action, and only a few frames.
//!
//! A window that opens on a workspace that is shown counts as an action of its own (`Ri3::note_window_opened`), unless
//! frames already answer one: an app that takes longer than `RESPONSE` to open its window after the key that started it.
//!
//! Each of those frames would be a tear of its own. So a frame with what one window drew waits for the others that were
//! told something by the same change and have not drawn it yet, but not longer than it would have waited for the
//! monitor anyway (`Layouts::answers_owed`).

use std::time::Duration;

const QUIET: Duration = Duration::from_millis(100);
/// How long after the action frames may still answer it.
pub(crate) const RESPONSE: Duration = Duration::from_millis(100);
/// How many frames the answer to one action may have at most.
const FRAMES: u8 = 8;

#[derive(Default)]
pub(crate) struct Changes {
    last: Option<Duration>,
    /// The action the frames since then answered, and how many there were.
    answered: Option<(Duration, u8)>,
}

impl Changes {
    /// Whether a frame drawn `now` answers the `action` (when a key or button went down, or a command came) on a
    /// quiet monitor, so that it may be shown at once: the first one after it, and after that one with an `answer`
    /// in it.
    pub fn isolated(&self, action: Option<Duration>, now: Duration, answer: bool) -> bool {
        let Some(action) = action else { return false };
        if now.saturating_sub(action) > RESPONSE {
            return false;
        }
        match self.answered {
            Some((answered, frames)) if answered == action => answer && frames < FRAMES,
            _ => self.last.is_some_and(|last| action.saturating_sub(last) >= QUIET),
        }
    }

    /// A frame was queued at `now`, as an answer to `action` if it was [isolated](Changes::isolated).
    pub fn queued(&mut self, now: Duration, action: Option<Duration>) {
        self.last = Some(now);
        self.count(action);
    }

    /// A frame drawn as an answer to `action` showed nothing new. It still counts: whatever comes next is no longer
    /// the first frame of the answer.
    pub fn unchanged(&mut self, action: Option<Duration>) {
        if action.is_some() {
            self.count(action);
        }
    }

    /// Whether frames have already been queued as answers to `action`.
    pub fn is_answering(&self, action: Duration) -> bool {
        self.answered.is_some_and(|(answered, _)| answered == action)
    }

    fn count(&mut self, action: Option<Duration>) {
        self.answered = action.map(|action| match self.answered {
            Some((answered, frames)) if answered == action => (action, frames.saturating_add(1)),
            _ => (action, 1),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Duration as D;

    /// Queues a frame at `now`, with an answer in it or not, and returns whether it was isolated.
    fn frame(changes: &mut Changes, action: Option<D>, now: D, answer: bool) -> bool {
        let isolated = changes.isolated(action, now, answer);
        changes.queued(now, action.filter(|_| isolated));
        isolated
    }

    #[test]
    fn only_a_fresh_action_after_quiet_can_tear() {
        let mut changes = Changes::default();
        let action = Some(D::from_millis(200));
        assert!(!changes.isolated(action, D::from_millis(210), true));
        changes.queued(D::ZERO, None);
        assert!(!changes.isolated(None, D::from_millis(210), true));
        assert!(!changes.isolated(action, D::from_millis(301), true));
        assert!(frame(&mut changes, action, D::from_millis(210), false), "the first frame, whatever it shows");
        for ms in (230..900).step_by(20) {
            let now = D::from_millis(ms);
            assert!(!frame(&mut changes, Some(now - D::from_millis(5)), now, true), "{ms}: keeps changing");
        }
        assert!(changes.isolated(Some(D::from_secs(1)), D::from_secs(1), false));
    }

    #[test]
    fn after_its_first_frame_only_frames_with_an_answer_in_them_answer_an_action() {
        let mut changes = Changes::default();
        changes.queued(D::ZERO, None);
        let action = Some(D::from_millis(500));
        assert!(frame(&mut changes, action, D::from_millis(505), false), "the first frame");
        assert!(!changes.isolated(action, D::from_millis(507), false), "a window nobody told anything, scrolling");
        assert!(frame(&mut changes, action, D::from_millis(512), true), "what a window told something drew");
        for ms in [520, 530, 540, 550, 560, 570] {
            assert!(frame(&mut changes, action, D::from_millis(ms), true), "{ms}");
        }
        assert!(!frame(&mut changes, action, D::from_millis(575), true), "no more than eight");
        assert!(!changes.isolated(action, D::from_millis(580), true));

        let action = Some(D::from_secs(1));
        assert!(frame(&mut changes, action, D::from_millis(1010), true));
        assert!(!changes.isolated(action, D::from_millis(1101), true), "too long after the action");
        let next = Some(D::from_millis(1020));
        assert!(!frame(&mut changes, next, D::from_millis(1025), true), "a second action right after the first");
        assert!(!changes.isolated(action, D::from_millis(1030), true), "and its frame ended the first answer");
    }

    #[test]
    fn a_frame_that_showed_nothing_new_was_the_first_one() {
        let mut changes = Changes::default();
        changes.queued(D::ZERO, None);
        let action = Some(D::from_millis(500));
        assert!(changes.isolated(action, D::from_millis(501), false));
        changes.unchanged(action);
        assert!(!changes.isolated(action, D::from_millis(502), false), "a window committing nothing on every frame");
        assert!(changes.isolated(action, D::from_millis(503), true), "but its answer may still come at once");
        changes.unchanged(None);
        assert!(changes.isolated(action, D::from_millis(504), true), "a frame that answered nothing changes nothing");
    }

    #[test]
    fn is_answering_tracks_whether_action_already_produced_a_frame() {
        let mut changes = Changes::default();
        changes.queued(D::ZERO, None);
        let action = D::from_millis(500);
        assert!(!changes.is_answering(action));
        assert!(frame(&mut changes, Some(action), D::from_millis(505), true));
        assert!(changes.is_answering(action));
        assert!(!changes.is_answering(D::from_millis(600)));
    }
}
