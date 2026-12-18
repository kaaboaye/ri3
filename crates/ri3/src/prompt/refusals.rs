//! What keeps an app from filling the screen with questions: every question takes the keyboard and the pointer, and an
//! app can ask again as soon as it is told no (closing the session and opening a new one, so the limit on sessions does
//! not stop it). After the user turns an app down, ri3 turns it down by itself for a while, longer each time; the user
//! can also block an app until ri3 restarts.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long ri3 turns an app down after the first refusal that counts; it doubles with each further one.
const QUIET: Duration = Duration::from_secs(30);
/// The longest it turns an app down at a time.
const MAX_QUIET: Duration = Duration::from_secs(15 * 60);
/// After this long without being turned down, an app starts afresh.
const FORGET: Duration = Duration::from_secs(60 * 60);

struct Refused {
    /// Refusals in a row, without anything allowed in between.
    count: u32,
    last: Instant,
    quiet_until: Instant,
}

#[derive(Default)]
pub struct Refusals {
    apps: HashMap<String, Refused>,
    /// Apps the user blocked: ri3 asks nothing for them until it restarts.
    blocked: HashSet<String>,
}

impl Refusals {
    /// Why ri3 turns `app` down without asking now, if it does.
    pub fn turned_down(&self, app: &str, now: Instant) -> Option<String> {
        if self.blocked.contains(app) {
            return Some("blocked until ri3 restarts".into());
        }
        let refused = self.apps.get(app)?;
        let left = refused.quiet_until.checked_duration_since(now).filter(|left| !left.is_zero())?;
        Some(format!("turned down ({} in a row), quiet for {} s more", refused.count, left.as_secs() + 1))
    }

    /// The user (or the app, taking its question back) said no to `app`. `first_free`: the first no in a row costs
    /// nothing, for questions one may well cancel and ask again at once, such as what to share.
    pub fn refused(&mut self, app: &str, first_free: bool, now: Instant) -> Duration {
        let refused = self.apps.entry(app.to_string()).or_insert(Refused { count: 0, last: now, quiet_until: now });
        if now.duration_since(refused.last) > FORGET {
            refused.count = 0;
        }
        refused.count += 1;
        refused.last = now;
        let steps = refused.count - u32::from(first_free);
        let quiet = match steps {
            0 => Duration::ZERO,
            n => QUIET.saturating_mul(1 << (n - 1).min(10)).min(MAX_QUIET),
        };
        refused.quiet_until = now + quiet;
        quiet
    }

    /// The user allowed `app` something: it starts afresh.
    pub fn allowed(&mut self, app: &str) {
        self.apps.remove(app);
    }

    pub fn block(&mut self, app: &str) {
        self.blocked.insert(app.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_turned_down_is_quiet_for_longer_each_time() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut r = Refusals::default();
        assert!(r.turned_down("app", start).is_none());
        assert_eq!(r.refused("app", false, start), QUIET);
        assert!(r.turned_down("app", at(29)).is_some());
        assert!(r.turned_down("other", at(29)).is_none(), "other apps may ask");
        assert!(r.turned_down("app", at(31)).is_none());
        assert_eq!(r.refused("app", false, at(31)), QUIET * 2);
        assert_eq!(r.refused("app", false, at(100)), QUIET * 4);
        for s in 0..20 {
            r.refused("app", false, at(200 + s));
        }
        assert_eq!(r.refused("app", false, at(300)), MAX_QUIET);
        r.allowed("app");
        assert!(r.turned_down("app", at(301)).is_none(), "allowing starts afresh");
        assert_eq!(r.refused("app", false, at(302)), QUIET);
    }

    #[test]
    fn the_first_no_may_be_free_and_old_ones_are_forgotten() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut r = Refusals::default();
        assert_eq!(r.refused("app", true, start), Duration::ZERO);
        assert!(r.turned_down("app", start).is_none());
        assert_eq!(r.refused("app", true, at(1)), QUIET);
        assert_eq!(r.refused("app", true, at(2 + FORGET.as_secs())), Duration::ZERO, "an hour later it starts afresh");
    }

    #[test]
    fn a_blocked_app_stays_blocked() {
        let start = Instant::now();
        let mut r = Refusals::default();
        r.block("app");
        r.allowed("app");
        assert!(r.turned_down("app", start + MAX_QUIET * 10).is_some());
    }
}
