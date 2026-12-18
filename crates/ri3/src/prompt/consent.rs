//! Explicit on-screen consent dialog for security-sensitive portals (RemoteDesktop and InputCapture).
//!
//! Like [`crate::app_shortcuts::question::KeyList`], keys and clicks that would allow are ignored for [`PAUSE`] after
//! the prompt appears (and extended on every key or click during the grace period) so the user cannot grant remote
//! control while typing or clicking in another window; saying no (`Escape`, the Deny or Block button) always works.
//! `Enter` does nothing on purpose; allowing once requires pressing `A` (or clicking "Allow once: A"), and persisting
//! permission (`restore_token`) requires pressing `R` (or clicking "Allow & remember: R") when the app requested
//! `persist_mode != 0`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ri3_tree::Rect;
use serde_json::{Value, json};
use smithay::input::keyboard::Keysym;
use smithay::utils::{Logical, Point};

use crate::prompt::Action;
use crate::prompt::draw::{BORDER, Canvas, DIM, GREY, WHITE, hit};

/// High-contrast accent colors for the consent buttons.
const ALLOW: [f32; 4] = [0.18, 0.49, 0.25, 1.0];
const WARN: [f32; 4] = [0.898, 0.647, 0.039, 1.0];
const DENY: [f32; 4] = [0.60, 0.16, 0.16, 1.0];

/// Keys and clicks are ignored for this long after the dialog opens or after typing during the grace period.
const PAUSE: Duration = Duration::from_millis(600);

pub struct Consent {
    pub title: String,
    pub detail: String,
    pub warning: String,
    pub allow_persist: bool,
    output: String,
    quiet_since: Instant,
    targets: HashMap<String, Vec<(Rect, Action)>>,
}

impl Consent {
    pub fn new(
        title: String,
        detail: String,
        warning: String,
        allow_persist: bool,
        output: String,
        now: Instant,
    ) -> Consent {
        Consent { title, detail, warning, allow_persist, output, quiet_since: now, targets: HashMap::new() }
    }

    pub fn key(&mut self, sym: Keysym) -> Action {
        self.key_at(sym, Instant::now())
    }

    fn key_at(&mut self, sym: Keysym, now: Instant) -> Action {
        if sym == Keysym::Escape {
            return Action::Cancel;
        }
        if now.duration_since(self.quiet_since) < PAUSE {
            self.quiet_since = now;
            return Action::None;
        }
        match sym {
            Keysym::a | Keysym::A => Action::Allow,
            Keysym::r | Keysym::R if self.allow_persist => Action::AllowPersist,
            // Enter is deliberately ignored so an accidental Enter while typing never grants desktop control.
            _ => Action::None,
        }
    }

    pub fn click(&mut self, at: Point<f64, Logical>) -> Action {
        self.click_at(at, Instant::now())
    }

    fn click_at(&mut self, at: Point<f64, Logical>, now: Instant) -> Action {
        let action = self.targets.values().find_map(|targets| hit(targets, at)).unwrap_or(Action::None);
        if matches!(action, Action::Cancel | Action::Block) {
            return action;
        }
        if now.duration_since(self.quiet_since) < PAUSE {
            self.quiet_since = now;
            return Action::None;
        }
        action
    }

    pub fn to_json(&self) -> Value {
        json!({
            "title": self.title,
            "detail": self.detail,
            "warning": self.warning,
            "allow_persist": self.allow_persist,
        })
    }

    pub fn draw(&mut self, canvas: &mut Canvas) {
        let screen = canvas.output;
        let mut targets = Vec::new();
        if canvas.name == self.output {
            let line = canvas.line_height() + 10;
            let width = (screen.width - 40).clamp(320, 780);
            let height = line * 5 + 24;
            let panel = Rect::new(
                screen.x + (screen.width - width) / 2,
                screen.y + (screen.height - height) / 2,
                width,
                height,
            );
            let (left, inner) = (panel.x + 16, width - 32);
            let mut y = panel.y + 12;
            canvas.text(&self.title, WHITE, Rect::new(left, y, inner, line));
            y += line;
            canvas.text(&self.detail, GREY, Rect::new(left, y, inner, line));
            y += line;
            canvas.text(&self.warning, WARN, Rect::new(left, y, inner, line));
            y += line + 12;

            let mut buttons: Vec<(&str, [f32; 4], Action)> = vec![("Allow once: A", ALLOW, Action::Allow)];
            if self.allow_persist {
                buttons.push(("Allow & remember: R", BORDER, Action::AllowPersist));
            }
            buttons.push(("Deny: Escape", DENY, Action::Cancel));
            buttons.push(("Block app: Shift+Escape", DENY, Action::Block));

            let mut x = left;
            for (label, color, action) in buttons {
                let button = Rect::new(x, y, canvas.text_width(label) + 24, line);
                canvas.text(label, WHITE, Rect::new(button.x + 12, button.y, button.width - 12, line));
                canvas.fill(button, color);
                targets.push((button, action));
                x += button.width + 12;
            }
            canvas.panel(panel);
        }
        canvas.behind();
        canvas.fill(screen, DIM);
        self.targets.insert(canvas.name.clone(), targets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn consent(allow_persist: bool, start: Instant) -> Consent {
        Consent::new("Allow?".into(), "Devices: Keyboard".into(), "Warning".into(), allow_persist, "OUT".into(), start)
    }

    #[test]
    fn ignores_keys_during_grace_period_and_ignores_enter() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut c = consent(true, start);
        assert_eq!(c.key_at(Keysym::a, at(100)), Action::None);
        assert_eq!(c.key_at(Keysym::a, at(650)), Action::None, "grace resets while typing");
        assert_eq!(c.key_at(Keysym::Escape, at(700)), Action::Cancel, "no is always heard");
        assert_eq!(c.key_at(Keysym::Return, at(1300)), Action::None, "Enter must never approve");
        assert_eq!(c.key_at(Keysym::KP_Enter, at(1300)), Action::None);
        assert_eq!(c.key_at(Keysym::a, at(1300)), Action::Allow);
        assert_eq!(c.key_at(Keysym::A, at(1300)), Action::Allow);
        assert_eq!(c.key_at(Keysym::r, at(1300)), Action::AllowPersist);
        assert_eq!(c.key_at(Keysym::Escape, at(1300)), Action::Cancel);
    }

    #[test]
    fn clicks_during_grace_period_extend_it() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut c = consent(false, start);
        c.targets.insert(
            "OUT".into(),
            vec![(Rect::new(0, 0, 100, 50), Action::Allow), (Rect::new(0, 100, 100, 50), Action::Cancel)],
        );
        let pt: Point<f64, Logical> = (10.0, 10.0).into();
        assert_eq!(c.click_at(pt, at(200)), Action::None);
        assert_eq!(c.click_at(pt, at(700)), Action::None, "click at 200 ms extended grace to 800 ms");
        assert_eq!(c.click_at((10.0, 110.0).into(), at(750)), Action::Cancel, "Deny works at once");
        assert_eq!(c.click_at(pt, at(1400)), Action::Allow);
    }

    #[test]
    fn persist_key_only_works_when_offered() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut c = consent(false, start);
        assert_eq!(c.key_at(Keysym::r, later), Action::None);
        assert_eq!(c.key_at(Keysym::Return, later), Action::None);
        assert_eq!(c.key_at(Keysym::a, later), Action::Allow);
    }
}
