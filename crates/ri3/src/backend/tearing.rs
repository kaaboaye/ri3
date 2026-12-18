//! Only the answer to a discrete action on a quiet monitor may tear: the first frames after it, as on i3 without a
//! compositor, where whatever is drawn in answer to a key shows at once. That is the new layout, and what windows draw
//! next, often a frame later: a terminal's text after its first picture, a toolkit's second picture after a new size, a
//! tab that comes into view and draws itself after the layout did not wait for it. Kept in step with vblank, each of those
//! would come a refresh after the one before. Only a few frames, and only shortly after the action: anything that keeps
//! changing stays in step. The start of an animation triggered by a click is indistinguishable from such an answer.
//!
//! Each of those frames would be a tear of its own. So a frame with what one window drew waits for the others that were
//! told something by the same change and have not drawn it yet, at most until it would have come in step with the
//! monitor (`Layouts::answers_owed_until`): windows the layout did not wait for, because they were slow before, come in
//! one frame after it, not one each.

use std::time::Duration;

const QUIET: Duration = Duration::from_millis(100);
const RESPONSE: Duration = Duration::from_millis(100);
/// How many frames the answer to one action may have: the new layout, and two or three of every window, which draws a
/// new size or focus, and then perhaps its contents. An animation at 60 Hz has no more within [`RESPONSE`].
const FRAMES: u8 = 8;

#[derive(Default)]
pub(crate) struct Changes {
    last: Option<Duration>,
    /// The action the frames since then answered, and how many there were.
    answered: Option<(Duration, u8)>,
}

impl Changes {
    /// Whether a frame drawn `now` answers the `action` (when a key or button went down, or a command came) on a
    /// quiet monitor, so that it may be shown at once.
    pub fn isolated(&self, action: Option<Duration>, now: Duration) -> bool {
        let Some(action) = action else { return false };
        if now.saturating_sub(action) > RESPONSE {
            return false;
        }
        match self.answered {
            Some((answered, frames)) if answered == action => frames < FRAMES,
            _ => self.last.is_some_and(|last| action.saturating_sub(last) >= QUIET),
        }
    }

    /// A frame was queued at `now`, as an answer to `action` if it was [isolated](Changes::isolated).
    pub fn queued(&mut self, now: Duration, action: Option<Duration>) {
        self.last = Some(now);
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

    /// Queues a frame at `now`, isolated or not, and returns whether it was.
    fn frame(changes: &mut Changes, action: Option<D>, now: D) -> bool {
        let isolated = changes.isolated(action, now);
        changes.queued(now, action.filter(|_| isolated));
        isolated
    }

    #[test]
    fn only_a_fresh_action_after_quiet_can_tear() {
        let mut changes = Changes::default();
        let action = Some(D::from_millis(200));
        assert!(!changes.isolated(action, D::from_millis(210)));
        changes.queued(D::ZERO, None);
        assert!(!changes.isolated(None, D::from_millis(210)));
        assert!(!changes.isolated(action, D::from_millis(301)));
        assert!(frame(&mut changes, action, D::from_millis(210)));
        for ms in (230..900).step_by(20) {
            let now = D::from_millis(ms);
            assert!(!frame(&mut changes, Some(now - D::from_millis(5)), now), "{ms}: keeps changing");
        }
        assert!(changes.isolated(Some(D::from_secs(1)), D::from_secs(1)));
    }

    #[test]
    fn the_answer_to_an_action_may_take_a_few_frames() {
        let mut changes = Changes::default();
        changes.queued(D::ZERO, None);
        let action = Some(D::from_millis(500));
        assert!(frame(&mut changes, action, D::from_millis(505)), "the new layout");
        assert!(frame(&mut changes, action, D::from_millis(512)), "what a window drew next");
        for ms in [520, 530, 540, 550, 560, 570] {
            assert!(frame(&mut changes, action, D::from_millis(ms)), "{ms}");
        }
        assert!(!frame(&mut changes, action, D::from_millis(575)), "an animation goes on in step");
        assert!(!frame(&mut changes, action, D::from_millis(580)));

        let action = Some(D::from_secs(1));
        assert!(frame(&mut changes, action, D::from_millis(1010)));
        assert!(!changes.isolated(action, D::from_millis(1101)), "too long after the action");
        let next = Some(D::from_millis(1020));
        assert!(!frame(&mut changes, next, D::from_millis(1025)), "a second action right after the first");
        assert!(!changes.isolated(action, D::from_millis(1030)), "and its frame ended the first answer");
    }
}
