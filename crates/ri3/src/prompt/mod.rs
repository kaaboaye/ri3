//! Questions on the screen: what to share or take a picture of, which keys an app may have. One at a time, the others wait. While one is open
//! it gets all keys and clicks, and no binding runs. Nothing is asked while the session is locked; locking takes open
//! questions back.
//!
//! An app has at most one question open or waiting; it is turned down for a while after the user says no (see
//! [`refusals`]); `Shift+Escape` says no and blocks the app until ri3 restarts. `Escape` says no at once, also in the
//! pause after a question appears.

pub mod consent;
pub mod draw;
pub mod indicator;
pub mod refusals;

use std::collections::VecDeque;
use std::time::Instant;

use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::input::keyboard::Keysym;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};
use smithay::utils::{Logical, Point, Rectangle};

use ri3_config::config::Modifiers;
use ri3_tree::Rect;

use self::draw::{Canvas, Solids};
use crate::render::{Origin, OutputElements};
use crate::screencast::portal::{StartOutcome, StartRequest};
use crate::screencast::{self};
use crate::screenshot::color::ColorPicker;
use crate::screenshot::portal::{ColorRequest, Outcome, ShotRequest};
use crate::app_shortcuts::question::{Asked, KeyList};
use crate::app_shortcuts::trigger::Trigger;
use crate::input_capture::portal::{StartOutcome as CaptureOutcome, StartRequest as CaptureRequest};
use crate::remote_desktop::ApprovedCast;
use crate::remote_desktop::portal::{StartOutcome as RemoteOutcome, StartRequest as RemoteRequest};
use crate::state::Ri3;
use crate::text::Text;

/// What somebody waits for.
pub enum Question {
    /// What to share.
    Cast(StartRequest),
    /// What to take a picture of.
    Screenshot(ShotRequest),
    /// Which color.
    Color(ColorRequest),
    /// Which keys an app gets.
    Shortcuts(Asked),
    /// Whether an app may remotely control the desktop.
    RemoteDesktop(RemoteRequest),
    /// What to share for a combined RemoteDesktop + ScreenCast session.
    RemoteDesktopCast(ApprovedCast),
    /// Whether an app may capture input at screen edges.
    InputCapture(CaptureRequest),
}

impl Question {
    /// The portal request it answers. Empty if ri3 asks by itself.
    pub fn handle(&self) -> &str {
        match self {
            Question::Cast(request) => &request.handle,
            Question::Screenshot(request) => &request.handle,
            Question::Color(request) => &request.handle,
            Question::Shortcuts(asked) => asked.request.as_ref().map_or("", |r| &r.handle),
            Question::RemoteDesktop(request) => &request.handle,
            Question::RemoteDesktopCast(approved) => &approved.request.handle,
            Question::InputCapture(request) => &request.handle,
        }
    }

    pub fn session(&self) -> Option<&str> {
        match self {
            Question::Cast(request) => Some(&request.session),
            Question::Shortcuts(asked) => asked.request.as_ref().map(|r| r.session.as_str()),
            Question::RemoteDesktop(request) => Some(&request.session),
            Question::RemoteDesktopCast(approved) => Some(&approved.request.session),
            Question::InputCapture(request) => Some(&request.session),
            Question::Screenshot(_) | Question::Color(_) => None,
        }
    }

    /// Whether it can be asked later: apps ask for their shortcuts once, when they start, perhaps behind the lock
    /// screen.
    fn can_wait(&self) -> bool {
        matches!(self, Question::Shortcuts(_))
    }

    /// The app that asks. `None` if ri3 asks by itself.
    pub fn app_id(&self) -> Option<&str> {
        match self {
            Question::Cast(request) => Some(&request.app_id),
            Question::Screenshot(request) => Some(&request.app_id),
            Question::Color(request) => Some(&request.app_id),
            Question::Shortcuts(asked) => asked.request.as_ref().map(|_| asked.app_id.as_str()),
            Question::RemoteDesktop(request) => Some(&request.app_id),
            Question::RemoteDesktopCast(approved) => Some(&approved.request.app_id),
            Question::InputCapture(request) => Some(&request.app_id),
        }
    }

    /// Whether the first no in a row costs the app nothing: one may well cancel what to share or take a picture of,
    /// or which keys, and try again at once. Remote control and input capture are asked for by the app, not the user.
    fn first_refusal_free(&self) -> bool {
        !matches!(self, Question::RemoteDesktop(_) | Question::InputCapture(_))
    }
}

/// How a question looks and what it does with keys and clicks.
pub enum View {
    Picker(screencast::Picker),
    Color(ColorPicker),
    KeyList(KeyList),
    Consent(consent::Consent),
}

/// What a key or click did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    None,
    Redraw,
    Cancel,
    /// The picker's choice with this number.
    Choose(usize),
    /// An area of the screen.
    Area(Rectangle<f64, Logical>),
    /// The color here.
    Point(Point<f64, Logical>),
    /// The pointer goes this many pixels further.
    Move(i32, i32),
    /// These keys were pressed for the shortcut being changed.
    Keys(Trigger),
    /// The app gets the shortcuts as listed, or one-shot portal consent.
    Allow,
    /// Portal consent granted with explicit user choice to remember (`restore_token`).
    AllowPersist,
    /// The app gets nothing and need not ask again.
    Never,
    /// No, and ri3 asks nothing more for this app until it restarts.
    Block,
}

/// A key press for a question.
#[derive(Debug, Clone, Copy)]
pub struct Key {
    pub code: u32,
    /// With and without the modifiers applied.
    pub sym: Keysym,
    pub plain: Keysym,
    /// The modifiers held, as i3's mask.
    pub modifiers: u32,
}

#[derive(Default)]
pub struct Prompts {
    open: Option<(Question, View)>,
    waiting: VecDeque<Question>,
    refusals: refusals::Refusals,
    solids: Solids,
    pub indicator: indicator::Indicator,
    pub indicator_pills: Vec<indicator::Pill>,
}

impl Prompts {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub fn open(&self) -> Option<(&Question, &View)> {
        self.open.as_ref().map(|(question, view)| (question, view))
    }

    /// The open list of an app's keys.
    pub fn key_list(&mut self) -> Option<&mut KeyList> {
        match &mut self.open {
            Some((_, View::KeyList(list))) => Some(list),
            _ => None,
        }
    }

    pub fn color_picker(&mut self) -> Option<&mut ColorPicker> {
        match &mut self.open {
            Some((_, View::Color(picker))) => Some(picker),
            _ => None,
        }
    }

    /// The elements of the open question (and active portal indicator pills) on an output, front to back.
    pub fn elements<R>(
        &mut self,
        renderer: &mut R,
        output: &str,
        rect: Rect,
        origin: Origin,
        text: &mut Text,
        font: Option<&str>,
    ) -> Vec<OutputElements<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        if self.open.is_none() && self.indicator_pills.is_empty() {
            self.indicator.clear();
            return Vec::new();
        }
        let mut canvas = Canvas::new(output.to_string(), rect, origin, font, text, &mut self.solids);
        if let Some((_, view)) = &mut self.open {
            match view {
                View::Picker(picker) => picker.draw(&mut canvas),
                View::Color(picker) => picker.draw(&mut canvas),
                View::KeyList(list) => list.draw(&mut canvas),
                View::Consent(consent) => consent.draw(&mut canvas),
            }
            if !self.indicator_pills.is_empty() {
                canvas.behind();
            }
        }
        if !self.indicator_pills.is_empty() {
            self.indicator.draw(&mut canvas, &self.indicator_pills);
        } else {
            self.indicator.clear();
        }
        canvas.elements(renderer)
    }
}

impl Ri3 {
    /// Asks the user, after the questions before this one, unless the app has a question already or is turned down.
    pub fn ask(&mut self, question: Question) {
        if let Some(app) = question.app_id() {
            let asking = |q: &Question| q.app_id() == Some(app);
            let why = if self.prompts.open.as_ref().is_some_and(|(q, _)| asking(q)) || self.prompts.waiting.iter().any(asking) {
                Some("it has a question already".to_string())
            } else {
                self.prompts.refusals.turned_down(app, Instant::now())
            };
            if let Some(why) = why {
                tracing::info!(app, why, "not asking the user");
                self.refuse(question);
                return;
            }
        }
        self.prompts.waiting.push_back(question);
        self.ask_next();
    }

    /// Opens the next question, if none is open and nobody locked the screen.
    pub fn ask_next(&mut self) {
        while self.prompts.open.is_none()
            && !self.lock.locked
            && let Some(question) = self.prompts.waiting.pop_front()
        {
            let view = match &question {
                Question::Cast(request) => self.cast_picker(request).map(View::Picker),
                Question::Screenshot(request) => Some(View::Picker(self.screenshot_picker(request))),
                Question::Color(request) => {
                    let at = self.seat.get_pointer().unwrap().current_location();
                    let app = if request.app_id.is_empty() { "an app" } else { &request.app_id };
                    Some(View::Color(ColorPicker::new(app, at)))
                }
                Question::Shortcuts(asked) => Some(View::KeyList(self.shortcuts_list(asked))),
                Question::RemoteDesktop(request) => Some(View::Consent(self.remote_desktop_consent(request))),
                Question::RemoteDesktopCast(approved) => self.remote_desktop_cast_picker(approved).map(View::Picker),
                Question::InputCapture(request) => Some(View::Consent(self.input_capture_consent(request))),
            };
            let Some(view) = view else {
                self.refuse(question);
                continue;
            };
            tracing::info!(app = question.app_id().unwrap_or("ri3"), "asking the user");
            self.prompts.open = Some((question, view));
            self.cancel_mouse_drag();
            self.prompt_changed();
        }
    }

    /// A question appeared or went away: the keyboard and pointer go to it or back to the windows.
    fn prompt_changed(&mut self) {
        self.update_keyboard_focus();
        let aims = match &self.prompts.open {
            Some((_, View::Picker(picker))) => picker.takes_areas(),
            Some((_, View::Color(_))) => true,
            _ => false,
        };
        self.refresh_pointer_focus();
        if self.prompts.is_open() {
            let icon = if aims { CursorIcon::Crosshair } else { CursorIcon::Default };
            self.set_cursor_image(CursorImageStatus::Named(icon));
        }
        if self.prompts.color_picker().is_some() {
            self.update_glass();
        }
        self.needs_redraw = true;
    }

    /// Answers that the user said no, or could not be asked.
    fn refuse(&mut self, question: Question) {
        match question {
            Question::Cast(request) => drop(request.reply.send(StartOutcome::Cancelled)),
            Question::Screenshot(request) => drop(request.reply.send(Outcome::Cancelled)),
            Question::Color(request) => drop(request.reply.send(Outcome::Cancelled)),
            Question::Shortcuts(asked) => self.refuse_shortcuts(asked, false),
            Question::RemoteDesktop(request) => drop(request.reply.send(RemoteOutcome::Cancelled)),
            Question::RemoteDesktopCast(approved) => drop(approved.request.reply.send(RemoteOutcome::Cancelled)),
            Question::InputCapture(request) => drop(request.reply.send(CaptureOutcome::Cancelled)),
        }
    }

    /// The session gets locked: nobody can answer anything behind the lock screen.
    pub fn suspend_questions(&mut self) {
        if let Some((question, _)) = self.prompts.open.take() {
            self.prompts.waiting.push_front(question);
            self.prompt_changed();
        }
        self.cancel_questions(|question| !question.can_wait());
    }

    /// Takes back questions nobody waits for anymore. An open one counts as turned down for its app (see
    /// [`refusals`]): an app that keeps taking its question back and asking again would take the screen all the same.
    pub fn cancel_questions(&mut self, which: impl Fn(&Question) -> bool) {
        self.take_back_questions(which, true);
    }

    /// Takes back questions nobody can answer anymore, without counting it against their apps.
    pub fn drop_questions(&mut self, which: impl Fn(&Question) -> bool) {
        self.take_back_questions(which, false);
    }

    fn take_back_questions(&mut self, which: impl Fn(&Question) -> bool, counts: bool) {
        let waiting = std::mem::take(&mut self.prompts.waiting).into_iter();
        let (cancelled, waiting): (VecDeque<_>, VecDeque<_>) = waiting.partition(&which);
        self.prompts.waiting = waiting;
        for question in cancelled {
            self.refuse(question);
        }
        if !self.prompts.open.as_ref().is_some_and(|(question, _)| which(question)) {
            return;
        }
        if counts {
            return self.prompt_action(Action::Cancel);
        }
        if let Some((question, _)) = self.prompts.open.take() {
            self.set_cursor_image(CursorImageStatus::default_named());
            self.prompt_changed();
            self.refuse(question);
            self.ask_next();
        }
    }

    pub fn prompt_action(&mut self, action: Action) {
        match action {
            Action::None => return,
            Action::Redraw => {
                self.needs_redraw = true;
                return;
            }
            Action::Keys(trigger) => return self.change_listed_keys(trigger),
            Action::Move(dx, dy) => return self.nudge_pointer(dx, dy),
            Action::Cancel
            | Action::Choose(_)
            | Action::Area(_)
            | Action::Point(_)
            | Action::Allow
            | Action::AllowPersist
            | Action::Never
            | Action::Block => {}
        }
        let Some((question, view)) = self.prompts.open.take() else { return };
        // The window under the pointer changes it as it likes.
        self.set_cursor_image(CursorImageStatus::default_named());
        self.prompt_changed();
        let app = question.app_id().map(str::to_string);
        let first_free = question.first_refusal_free();
        if let Some(app) = &app {
            match action {
                Action::Cancel | Action::Never => {
                    let quiet = self.prompts.refusals.refused(app, first_free, Instant::now());
                    tracing::info!(app, quiet_s = quiet.as_secs(), "the user said no");
                }
                Action::Block => {
                    self.prompts.refusals.block(app);
                    tracing::warn!(app, "the user blocked the app's questions until ri3 restarts");
                    self.cancel_questions(|q| q.app_id() == Some(app.as_str()));
                }
                _ => self.prompts.refusals.allowed(app),
            }
        }
        match (question, view, action) {
            (Question::Cast(request), View::Picker(picker), Action::Choose(i)) => {
                self.begin_cast(request, picker.candidates[i].target.clone());
            }
            (Question::Screenshot(request), View::Picker(picker), Action::Choose(i)) => {
                self.take_screenshot(request, &picker.candidates[i].target);
            }
            (Question::Screenshot(request), _, Action::Area(area)) => self.take_screenshot_of_area(request, area),
            (Question::Color(request), _, Action::Point(at)) => self.answer_color(request, at),
            (Question::Shortcuts(asked), View::KeyList(list), Action::Allow) => self.allow_shortcuts(asked, list),
            (Question::Shortcuts(asked), _, Action::Never) => self.refuse_shortcuts(asked, true),
            (Question::RemoteDesktop(request), View::Consent(_), Action::Allow) => {
                self.allow_remote_desktop(request, false);
            }
            (Question::RemoteDesktop(request), View::Consent(_), Action::AllowPersist) => {
                self.allow_remote_desktop(request, true);
            }
            (Question::RemoteDesktopCast(approved), View::Picker(picker), Action::Choose(i)) => {
                self.begin_remote_desktop_cast(approved, picker.candidates[i].target.clone());
            }
            (Question::InputCapture(request), View::Consent(_), Action::Allow) => {
                self.allow_input_capture(request, false, None);
            }
            (Question::InputCapture(request), View::Consent(_), Action::AllowPersist) => {
                self.allow_input_capture(request, true, None);
            }
            (question, ..) => self.refuse(question),
        }
        self.ask_next();
    }

    /// A key press while a question is open.
    pub fn prompt_key(&mut self, key: Key) {
        let recording = self.prompts.open.as_ref().is_some_and(|(_, view)| matches!(view, View::KeyList(list) if list.is_recording()));
        if key.plain == Keysym::Escape && key.modifiers & Modifiers::SHIFT.bits() != 0 && !recording {
            return self.prompt_action(Action::Block);
        }
        let action = match &mut self.prompts.open {
            Some((_, View::Picker(picker))) => picker.key(key.sym),
            Some((_, View::Color(picker))) => picker.key(key.sym),
            Some((_, View::KeyList(list))) => list.key(key),
            Some((_, View::Consent(consent))) => consent.key(key.sym),
            None => Action::None,
        };
        self.prompt_action(action);
    }

    pub fn prompt_key_released(&mut self, code: u32) {
        if let Some((_, View::KeyList(list))) = &mut self.prompts.open {
            let action = list.key_released(code);
            self.prompt_action(action);
        }
    }

    /// A button press while a question is open.
    pub fn prompt_click(&mut self, at: Point<f64, Logical>) {
        let action = match &mut self.prompts.open {
            Some((_, View::Picker(picker))) => picker.click(at),
            Some((_, View::Color(_))) => Action::Point(at),
            Some((_, View::KeyList(list))) => list.click(at),
            Some((_, View::Consent(consent))) => consent.click(at),
            None => Action::None,
        };
        self.prompt_action(action);
    }

    /// The pointer moved, with or without a button, while a question may be open.
    pub fn prompt_motion(&mut self, at: Point<f64, Logical>) {
        match &mut self.prompts.open {
            Some((_, View::Picker(picker))) => {
                let action = picker.motion(at);
                self.prompt_action(action);
            }
            Some((_, View::Color(_))) => self.update_glass(),
            _ => {}
        }
    }

    pub fn prompt_button_released(&mut self, at: Point<f64, Logical>) {
        if let Some((_, View::Picker(picker))) = &mut self.prompts.open {
            let action = picker.release(at);
            self.prompt_action(action);
        }
    }

    /// Refreshes the on-screen status pills for active RemoteDesktop and InputCapture sessions.
    pub fn sync_portal_indicators(&mut self) {
        if !self.remote_desktop.is_active() && !self.input_capture.has_enabled() {
            self.prompts.indicator_pills.clear();
            return;
        }
        let mut pills = Vec::new();
        for s in &self.remote_desktop.sessions {
            let app = if s.app_id.is_empty() { "an app" } else { &s.app_id };
            pills.push(indicator::Pill {
                label: format!("Remote control: {app} · Super+Esc to stop"),
                urgent: true,
                stop: indicator::StopTarget::RemoteDesktop(s.id),
            });
        }
        let active_capture = self.input_capture.active_session();
        for s in &self.input_capture.sessions {
            if !s.started || !s.enabled {
                continue;
            }
            let app = if s.app_id.is_empty() { "an app" } else { &s.app_id };
            let capturing = active_capture == Some(s.session.as_str());
            let label = if capturing {
                format!("Input captured: {app} · Super+Esc to release")
            } else {
                format!("Input capture armed: {app}")
            };
            pills.push(indicator::Pill { label, urgent: capturing, stop: indicator::StopTarget::InputCapture(s.id) });
        }
        self.prompts.indicator_pills = pills;
    }
}
