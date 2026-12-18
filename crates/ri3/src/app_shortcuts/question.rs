//! The question which keys an app may have: a list of its shortcuts with the keys it proposes, which can be changed by
//! pressing others. Also opens to change the keys later.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ri3_tree::Rect;
use smithay::input::keyboard::Keysym;
use smithay::utils::{Logical, Point};

use super::portal::{BindRequest, Wanted};
use super::trigger::{Trigger, modifier_of};
use crate::prompt::draw::{BORDER, Canvas, DIM, GREY, SELECTED_ROW, WHITE, hit};
use crate::prompt::{Action, Key};

const KEYS: [f32; 4] = [0.561, 0.702, 0.224, 1.0];
const NOTE: [f32; 4] = [0.898, 0.647, 0.039, 1.0];

/// The question comes while the user may be typing. It takes keys only after a pause this long, so that nobody agrees by
/// accident.
const PAUSE: Duration = Duration::from_millis(600);

/// What is asked.
pub struct Asked {
    pub app_id: String,
    /// The app's call that waits for the answer. None if the user only looks at the keys and changes them.
    pub request: Option<BindRequest>,
    pub shortcuts: Vec<Wanted>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub description: String,
    pub trigger: Option<Trigger>,
    /// What the user should know about the keys.
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Target {
    Row(usize),
    Keys(usize),
    Button(Action),
}

pub struct KeyList {
    title: String,
    pub rows: Vec<Row>,
    selected: usize,
    /// The next keys pressed are for the selected shortcut.
    recording: bool,
    /// A modifier pressed while recording. Released before any other key, it is the key itself.
    modifier: Option<(u32, Trigger)>,
    /// When the question appeared or the user last typed into it by accident.
    quiet_since: Instant,
    buttons: &'static [(&'static str, Action)],
    /// The output showing the list.
    output: String,
    targets: HashMap<String, Vec<(Rect, Target)>>,
}

impl KeyList {
    /// `asks`: an app waits for the answer.
    pub fn new(app_id: &str, rows: Vec<Row>, asks: bool, output: String, now: Instant) -> KeyList {
        let title = match asks {
            true => format!("{app_id} wants these keys to work everywhere, also while you use other windows."),
            false => format!("Keys of {app_id} that work everywhere."),
        };
        let buttons: &[(&str, Action)] = match asks {
            true => &[("Allow: Enter", Action::Allow), ("Not now: Escape", Action::Cancel), ("Never: N", Action::Never)],
            false => &[("Save: Enter", Action::Allow), ("Cancel: Escape", Action::Cancel)],
        };
        KeyList {
            title,
            rows,
            selected: 0,
            recording: false,
            modifier: None,
            quiet_since: now,
            buttons,
            output,
            targets: HashMap::new(),
        }
    }

    /// Whether the next keys are for the selected shortcut.
    pub fn is_recording(&self) -> bool {
        self.recording
    }

    pub fn selected(&self) -> &Row {
        &self.rows[self.selected]
    }

    pub fn key(&mut self, key: Key) -> Action {
        self.key_at(key, Instant::now())
    }

    fn key_at(&mut self, key: Key, now: Instant) -> Action {
        if self.recording {
            if modifier_of(key.plain) != 0 {
                self.modifier = Some((key.code, Trigger::new(key.modifiers, key.plain)));
                return Action::None;
            }
            self.modifier = None;
            self.recording = false;
            if key.plain == Keysym::Escape && key.modifiers == 0 {
                return Action::Redraw;
            }
            return Action::Keys(Trigger::new(key.modifiers, key.plain));
        }
        // No is always heard: the pause only keeps keys typed for another window from saying yes or changing keys.
        if key.sym == Keysym::Escape {
            return Action::Cancel;
        }
        if now.duration_since(self.quiet_since) < PAUSE {
            self.quiet_since = now;
            return Action::None;
        }
        let rows = self.rows.len().max(1);
        match key.sym {
            Keysym::Return | Keysym::KP_Enter => Action::Allow,
            Keysym::Escape => Action::Cancel,
            Keysym::n | Keysym::N if self.buttons.iter().any(|(_, action)| *action == Action::Never) => Action::Never,
            Keysym::Up => self.select((self.selected + rows - 1) % rows),
            Keysym::Down | Keysym::Tab => self.select((self.selected + 1) % rows),
            Keysym::space | Keysym::F2 => self.record(self.selected),
            Keysym::Delete | Keysym::BackSpace => self.set_keys(None, String::new()),
            _ => Action::None,
        }
    }

    /// A key was released: a modifier pressed alone while recording is what the user wants.
    pub fn key_released(&mut self, code: u32) -> Action {
        match self.modifier {
            Some((pressed, trigger)) if pressed == code && self.recording => {
                (self.recording, self.modifier) = (false, None);
                Action::Keys(trigger)
            }
            _ => Action::None,
        }
    }

    pub fn click(&mut self, at: Point<f64, Logical>) -> Action {
        self.click_at(at, Instant::now())
    }

    fn click_at(&mut self, at: Point<f64, Logical>, now: Instant) -> Action {
        let target = self.targets.values().find_map(|targets| hit(targets, at));
        if target == Some(Target::Button(Action::Cancel)) {
            return Action::Cancel;
        }
        if now.duration_since(self.quiet_since) < PAUSE {
            return Action::None;
        }
        match target {
            Some(Target::Row(i)) => self.select(i),
            Some(Target::Keys(i)) => self.record(i),
            Some(Target::Button(action)) => action,
            None => Action::None,
        }
    }

    fn select(&mut self, row: usize) -> Action {
        self.selected = row.min(self.rows.len().saturating_sub(1));
        self.recording = false;
        Action::Redraw
    }

    fn record(&mut self, row: usize) -> Action {
        self.select(row);
        self.recording = !self.rows.is_empty();
        self.modifier = None;
        Action::Redraw
    }

    /// Gives the selected shortcut these keys.
    pub fn set_keys(&mut self, trigger: Option<Trigger>, note: String) -> Action {
        if let Some(row) = self.rows.get_mut(self.selected) {
            (row.trigger, row.note) = (trigger, note);
        }
        Action::Redraw
    }

    /// Says why the selected shortcut keeps its keys.
    pub fn refuse_keys(&mut self, why: String) {
        if let Some(row) = self.rows.get_mut(self.selected) {
            row.note = why;
        }
    }

    /// Another shortcut in the list that has these keys.
    pub fn holder(&self, trigger: &Trigger) -> Option<&Row> {
        let others = self.rows.iter().enumerate().filter(|(i, _)| *i != self.selected);
        others.map(|(_, row)| row).find(|row| row.trigger.as_ref() == Some(trigger))
    }

    pub fn draw(&mut self, canvas: &mut Canvas) {
        let screen = canvas.output;
        let mut targets = Vec::new();
        if canvas.name == self.output {
            let line = canvas.line_height() + 10;
            let width = (screen.width - 40).clamp(200, 820);
            let height_of = |row: &Row| if row.note.is_empty() { line } else { 2 * line };
            // As many rows as fit, with the selected one among them.
            let space = screen.height - 80 - 4 * line;
            let mut first = 0;
            while first < self.selected && self.rows[first..=self.selected].iter().map(height_of).sum::<i32>() > space {
                first += 1;
            }
            let mut used = 0;
            let shown = self.rows[first..].iter().take_while(|row| {
                used += height_of(row);
                used <= space
            });
            let shown = shown.count().max(1).min(self.rows.len() - first);
            let rows_height: i32 = self.rows[first..first + shown].iter().map(height_of).sum();
            let height = rows_height + 4 * line;
            let panel =
                Rect::new(screen.x + (screen.width - width) / 2, screen.y + (screen.height - height) / 2, width, height);
            let (left, inner) = (panel.x + 14, width - 28);
            canvas.text(&self.title, WHITE, Rect::new(left, panel.y + line / 4, inner, line));

            let keys_width = inner * 2 / 5;
            let mut y = panel.y + line * 3 / 2;
            for (i, row) in self.rows.iter().enumerate().skip(first).take(shown) {
                let recording = self.recording && i == self.selected;
                let keys = match &row.trigger {
                    _ if recording => "press the new keys".to_string(),
                    Some(trigger) => trigger.description(),
                    None => "no keys".to_string(),
                };
                let color = if recording || row.trigger.is_none() { GREY } else { KEYS };
                canvas.text(&keys, color, Rect::new(left, y, keys_width - 12, line));
                canvas.text(&row.description, WHITE, Rect::new(left + keys_width, y, inner - keys_width, line));
                canvas.text(&row.note, NOTE, Rect::new(left + keys_width, y + line, inner - keys_width, line));
                let height = height_of(row);
                if i == self.selected {
                    canvas.fill(Rect::new(panel.x + 4, y, width - 8, height), SELECTED_ROW);
                }
                targets.push((Rect::new(panel.x + 4, y, keys_width, line), Target::Keys(i)));
                targets.push((Rect::new(panel.x + 4, y, width - 8, height), Target::Row(i)));
                y += height;
            }
            let hint = match self.recording {
                true => "Press the keys together, or one modifier alone. Escape keeps the old ones.",
                false => "Space or a click on the keys changes them, Delete takes them away.",
            };
            canvas.text(hint, GREY, Rect::new(left, y, inner, line));

            let mut x = left;
            for (label, action) in self.buttons {
                let button = Rect::new(x, y + line * 5 / 4, canvas.text_width(label) + 24, line);
                canvas.text(label, WHITE, Rect::new(button.x + 12, button.y, button.width - 12, line));
                canvas.fill(button, BORDER);
                targets.push((button, Target::Button(*action)));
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

    const CTRL: u32 = 1 << 2;

    fn list(start: Instant) -> KeyList {
        let row = |id: &str, trigger: Option<&str>| Row {
            id: id.into(),
            description: id.into(),
            trigger: trigger.map(|t| Trigger::parse(t).unwrap()),
            note: String::new(),
        };
        KeyList::new("app", vec![row("talk", Some("Scroll_Lock")), row("undo", None)], true, "OUT".into(), start)
    }

    fn key(sym: Keysym, modifiers: u32) -> Key {
        Key { code: 1, sym, plain: sym, modifiers }
    }

    #[test]
    fn keys_count_after_a_pause_only() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut list = list(start);
        assert_eq!(list.key_at(key(Keysym::Return, 0), at(100)), Action::None, "typed for another window");
        assert_eq!(list.key_at(key(Keysym::Return, 0), at(650)), Action::None, "still typing");
        assert_eq!(list.key_at(key(Keysym::Escape, 0), at(700)), Action::Cancel, "no is always heard");
        assert_eq!(list.key_at(key(Keysym::Return, 0), at(1300)), Action::Allow);
        assert_eq!(list.key_at(key(Keysym::Escape, 0), at(1300)), Action::Cancel);
        assert_eq!(list.key_at(key(Keysym::n, 0), at(1300)), Action::Never);
    }

    #[test]
    fn records_keys_for_a_row() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut list = list(start);
        list.key_at(key(Keysym::Down, 0), later);
        assert_eq!(list.selected().id, "undo");
        list.key_at(key(Keysym::space, 0), later);
        assert_eq!(list.key_at(key(Keysym::Control_L, CTRL), later), Action::None, "there may be more to come");
        assert_eq!(list.key_at(key(Keysym::Return, CTRL), later), Action::Keys(Trigger::parse("CTRL+Return").unwrap()));
        // Not recording anymore.
        assert_eq!(list.key_at(key(Keysym::Escape, 0), later), Action::Cancel);

        list.key_at(key(Keysym::space, 0), later);
        assert_eq!(list.key_at(key(Keysym::Escape, 0), later), Action::Redraw, "keeps the old keys");
    }

    #[test]
    fn a_modifier_alone_can_be_the_key() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut list = list(start);
        list.key_at(key(Keysym::space, 0), later);
        list.key_at(Key { code: 105, ..key(Keysym::Control_R, CTRL) }, later);
        assert_eq!(list.key_released(65), Action::None, "the space bar that started it");
        assert_eq!(list.key_released(105), Action::Keys(Trigger::parse("Control_R").unwrap()));
    }

    #[test]
    fn finds_duplicates_and_clicks() {
        let start = Instant::now();
        let mut list = list(start);
        let scroll_lock = Trigger::parse("Scroll_Lock").unwrap();
        assert!(list.holder(&scroll_lock).is_none(), "its own");
        list.select(1);
        assert_eq!(list.holder(&scroll_lock).map(|row| row.id.as_str()), Some("talk"));
        let button = (Rect::new(0, 0, 10, 10), Target::Button(Action::Allow));
        list.targets.insert("OUT".into(), vec![button, (Rect::new(0, 20, 10, 10), Target::Keys(0))]);
        assert_eq!(list.click_at((5.0, 5.0).into(), start), Action::None, "it just appeared under the pointer");
        let later = start + Duration::from_secs(1);
        assert_eq!(list.click_at((5.0, 5.0).into(), later), Action::Allow);
        assert_eq!(list.click_at((5.0, 25.0).into(), later), Action::Redraw);
        assert!(list.recording && list.selected == 0);
    }
}
