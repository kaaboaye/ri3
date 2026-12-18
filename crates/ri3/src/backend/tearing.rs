//! Only the first change after a discrete action on a quiet monitor may tear.
//! The start of an animation triggered by a click is indistinguishable from a single change.

use std::time::Duration;

const QUIET: Duration = Duration::from_millis(100);
const RESPONSE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Changes {
    last: Option<Duration>,
}

impl Changes {
    pub fn isolated(&self, action: Option<Duration>, now: Duration) -> bool {
        let Some(action) = action else { return false };
        now.saturating_sub(action) <= RESPONSE && self.last.is_some_and(|last| action.saturating_sub(last) >= QUIET)
    }

    pub fn queued(&mut self, now: Duration) {
        self.last = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Duration as D;

    #[test]
    fn only_a_fresh_action_after_quiet_can_tear() {
        let mut changes = Changes::default();
        let action = Some(D::from_millis(200));
        assert!(!changes.isolated(action, D::from_millis(210)));
        changes.queued(D::ZERO);
        assert!(!changes.isolated(None, D::from_millis(210)));
        assert!(!changes.isolated(action, D::from_millis(301)));
        assert!(changes.isolated(action, D::from_millis(210)));
        changes.queued(D::from_millis(210));
        assert!(!changes.isolated(action, D::from_millis(220)));
        for ms in (230..900).step_by(20) {
            let now = D::from_millis(ms);
            assert!(!changes.isolated(Some(now), now));
            changes.queued(now);
        }
        assert!(changes.isolated(Some(D::from_secs(1)), D::from_secs(1)));
    }
}
