//! Screenshots and colors for apps, through xdg-desktop-portal. (Programs like `grim` use the protocols in
//! `screencopy.rs`.)
//!
//! - [`portal`] answers xdg-desktop-portal.
//! - [`picture`] puts pictures of several monitors together and keeps the files.
//! - [`color`] is the magnifying glass.
//!
//! What to show is chosen with the picker of screen casts, or by dragging over an area. Pictures are drawn anew from what
//! the screen shows, without the question on it. Behind the lock screen nothing is taken.

pub mod color;
mod picture;
pub mod portal;

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Physical, Point, Rectangle};

use ri3_tree::Rect;

use self::color::PIXELS;
use self::picture::Monitor;
use self::portal::{ColorRequest, Outcome, ShotRequest};
use crate::backend::{AnyRenderer, RendererJob, Screenshot, render_to_image};
use crate::prompt::{Action, Question, View};
use crate::render::{Origin, push_window};
use crate::screencast::{Geometry, Picker, Source};
use crate::screencast::portal::{SOURCE_MONITOR, SOURCE_WINDOW};
use crate::screencast::target::{self, Candidate, Target};
use crate::state::Ri3;

/// An app that takes the whole screen without a question may have had one right before: the frontend's dialog, or a window
/// of its own that it hid. They get this long to go away.
const SETTLE: Duration = Duration::from_millis(100);
/// How long to wait for windows that are still finding their places.
const SETTLE_AT_MOST: Duration = Duration::from_millis(600);

#[derive(Default)]
pub struct Screenshots {
    /// Pictures to take once the screen has settled, and since when they wait.
    waiting: Vec<(ShotRequest, Instant)>,
    /// The magnifying glass was drawn anew a moment ago; whether something changed since.
    glass: Option<bool>,
}

/// How often the magnifying glass looks again while something changes.
const GLASS_INTERVAL: Duration = Duration::from_millis(8);

/// Draws windows offscreen, wherever they are.
struct WindowsPicture<'a> {
    /// Front to back, with their places.
    windows: &'a [(Window, Rect)],
    geometry: Geometry,
}

impl RendererJob for WindowsPicture<'_> {
    type Output = Result<Screenshot, String>;

    fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) -> Self::Output {
        let Geometry { rect, scale, size } = self.geometry;
        let origin = Origin { x: rect.x, y: rect.y, scale };
        let mut elements = Vec::new();
        for (window, place) in self.windows {
            push_window(renderer, window, *place, origin, false, false, &mut elements);
        }
        render_to_image::<R, T, _>(renderer, &elements, size.into(), scale)
    }
}

impl Ri3 {
    pub fn screenshot_request(&mut self, request: ShotRequest) {
        tracing::info!(app = %request.app_id, ask = request.ask, "screenshot requested");
        if self.lock.locked {
            let _ = request.reply.send(Outcome::Failed("the session is locked".into()));
        } else if request.ask {
            self.ask(Question::Screenshot(request));
        } else {
            self.screenshots.waiting.push((request, Instant::now()));
            let settled = Timer::from_duration(SETTLE);
            let _ = self.loop_handle.insert_source(settled, |_, _, state| state.take_waiting_screenshots());
        }
    }

    fn take_waiting_screenshots(&mut self) -> TimeoutAction {
        let settled = self.layouts.is_settled();
        let due = |(_, since): &mut (ShotRequest, Instant)| {
            since.elapsed() >= SETTLE_AT_MOST || (settled && since.elapsed() >= SETTLE)
        };
        for (request, _) in self.screenshots.waiting.extract_if(.., due).collect::<Vec<_>>() {
            self.take_screenshot(request, &Target::Screen);
        }
        if self.screenshots.waiting.is_empty() { TimeoutAction::Drop } else { TimeoutAction::ToDuration(Duration::from_millis(20)) }
    }

    pub fn cancel_waiting_screenshots(&mut self, handle: &str) {
        self.screenshots.waiting.retain(|(request, _)| request.handle != handle);
    }

    /// The picker for a screenshot.
    pub fn screenshot_picker(&self, request: &ShotRequest) -> Picker {
        let outputs = self.output_infos();
        let mut candidates = Vec::new();
        if outputs.len() > 1 {
            let names: Vec<&str> = outputs.iter().map(|o| o.name.as_str()).collect();
            candidates.push(Candidate::screen(&names));
        }
        candidates.extend(target::candidates(&self.tree, &outputs, SOURCE_MONITOR | SOURCE_WINDOW));
        target::assign_hints(&mut candidates);
        let list_output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        let focused = candidates.iter().position(|c| c.target == Target::Output(list_output.clone()));
        let app = if request.app_id.is_empty() { "an app" } else { &request.app_id };
        let title = format!("Screenshot for {app}: press a key, click, or drag over an area. Escape cancels.");
        Picker::new(title, candidates, focused.unwrap_or(0), list_output).with_areas()
    }

    /// Takes the picture and tells the app where it is.
    pub fn take_screenshot(&mut self, request: ShotRequest, target: &Target) {
        let picture = self.picture_of(target);
        self.deliver(request, picture);
    }

    pub fn take_screenshot_of_area(&mut self, request: ShotRequest, area: Rectangle<f64, Logical>) {
        let picture = self.picture_of_area(area);
        self.deliver(request, picture);
    }

    fn deliver(&self, request: ShotRequest, picture: Result<Screenshot, String>) {
        let picture = match picture {
            Ok(picture) => picture,
            Err(err) => return drop(request.reply.send(Outcome::Failed(err))),
        };
        // Writing a large picture takes longer than a frame.
        std::thread::spawn(move || {
            let outcome = match picture::save(&picture, &picture::directory()) {
                Ok(path) => Outcome::Done(picture::uri(&path)),
                Err(err) => Outcome::Failed(format!("cannot write the file: {err}")),
            };
            let _ = request.reply.send(outcome);
        });
    }

    fn picture_of(&mut self, target: &Target) -> Result<Screenshot, String> {
        if self.lock.locked {
            return Err("the session is locked".into());
        }
        match target {
            Target::Screen => {
                let area = picture::whole(&self.monitors().1).ok_or("no monitors")?;
                self.picture_of_area(area)
            }
            Target::Output(name) => {
                let output = self.space.outputs().find(|o| o.name() == *name).cloned().ok_or("the monitor is gone")?;
                let (mut scene, backend) = self.scene();
                backend.screenshot(&mut scene, &output)
            }
            Target::Con(_) => {
                let (source, geometry) = self.cast_source(target).ok_or("the window is gone")?;
                let Source::Windows(windows) = source else { return Err("not a window".into()) };
                self.backend.with_renderer(WindowsPicture { windows: &windows, geometry })?
            }
        }
    }

    fn picture_of_area(&mut self, area: Rectangle<f64, Logical>) -> Result<Screenshot, String> {
        if self.lock.locked {
            return Err("the session is locked".into());
        }
        let (outputs, monitors) = self.monitors();
        let plan = picture::plan(&monitors, area).ok_or("nothing is there")?;
        let mut parts = Vec::new();
        for part in plan.parts {
            let (mut scene, backend) = self.scene();
            parts.push((backend.screenshot_of(&mut scene, &outputs[part.monitor], part.source)?, part.target));
        }
        Ok(picture::compose(plan.size, parts))
    }

    /// The monitors, and where each is.
    fn monitors(&self) -> (Vec<Output>, Vec<Monitor>) {
        let monitor = |info: target::OutputInfo| {
            let output = self.space.outputs().find(|o| o.name() == info.name)?.clone();
            let scale = output.current_scale().fractional_scale();
            Some((output, Monitor { rect: info.rect, scale, pixels: info.pixels }))
        };
        self.output_infos().into_iter().filter_map(monitor).unzip()
    }

    // ----- colors -----

    pub fn color_request(&mut self, request: ColorRequest) {
        tracing::info!(app = %request.app_id, "color requested");
        if self.lock.locked {
            let _ = request.reply.send(Outcome::Failed("the session is locked".into()));
            return;
        }
        self.ask(Question::Color(request));
    }

    /// What is around a place on the screen, without the question on it: `PIXELS` in both directions, or only the pixel
    /// there.
    fn pixels_around(&mut self, at: Point<f64, Logical>, count: i32) -> Result<Screenshot, String> {
        if self.lock.locked {
            return Err("the session is locked".into());
        }
        let output = self.space.output_under(at).next().cloned().ok_or("no monitor is there")?;
        let origin = self.space.output_geometry(&output).ok_or("no monitor is there")?.loc.to_f64();
        let pixel = (at - origin).to_physical(output.current_scale().fractional_scale()).to_i32_floor::<i32>();
        let corner = pixel - Point::<i32, Physical>::from((count / 2, count / 2));
        let (mut scene, backend) = self.scene();
        scene.prompts = None;
        backend.screenshot_of(&mut scene, &output, Rectangle::new(corner, (count, count).into()))
    }

    /// The color at a place is chosen.
    pub fn answer_color(&mut self, request: ColorRequest, at: Point<f64, Logical>) {
        let outcome = match self.pixels_around(at, 1) {
            Ok(pixel) => Outcome::Done(color::middle(&pixel)),
            Err(err) => Outcome::Failed(err),
        };
        let _ = request.reply.send(outcome);
    }

    /// The pointer moved, or the screen changed: the magnifying glass, if there is one, shows what is there now.
    pub fn update_glass(&mut self) {
        let at = self.seat.get_pointer().unwrap().current_location();
        let Some(picker) = self.prompts.color_picker() else { return };
        self.needs_redraw |= picker.move_to(at);
        if let Some(moved) = &mut self.screenshots.glass {
            *moved = true;
            return;
        }
        let around = self.pixels_around(at, PIXELS).ok();
        if let Some(picker) = self.prompts.color_picker() {
            self.needs_redraw |= picker.show(around);
        }
        // A fast mouse moves a thousand times a second.
        let timer = Timer::from_duration(GLASS_INTERVAL);
        let again = self.loop_handle.insert_source(timer, |_, _, state| {
            if state.screenshots.glass.take() == Some(true) {
                state.update_glass();
            }
            TimeoutAction::Drop
        });
        self.screenshots.glass = again.is_ok().then_some(false);
    }

    /// Moves the pointer by pixels of the monitor it is on.
    pub fn nudge_pointer(&mut self, dx: i32, dy: i32) {
        let at = self.seat.get_pointer().unwrap().current_location();
        let scale = self.space.output_under(at).next().map_or(1.0, |o| o.current_scale().fractional_scale());
        let to = at + Point::from((f64::from(dx) / scale, f64::from(dy) / scale));
        self.pointer_motion_to(self.clamp_to_outputs(at, to), smithay::backend::input::InputTime::now());
    }

    // ----- ri3-msg -----

    /// `ri3-msg -t screenshot [JSON]`: answers the open question of an app for tests and scripts. Without an action what is
    /// asked, else `{"action":"pick", …}` with `"hint":"c"`, `"con_id":12`, `"output":"DP-1"` (`"*"` for all),
    /// `"area":[X,Y,WIDTH,HEIGHT]` or, for a color, `"point":[X,Y]`; `{"action":"cancel"}`.
    pub fn handle_screenshot_ipc(&mut self, payload: &[u8]) -> Value {
        let request: Value = match payload.iter().all(u8::is_ascii_whitespace) {
            true => json!({}),
            false => match serde_json::from_slice(payload) {
                Ok(request) => request,
                Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
            },
        };
        let error = |text: String| json!({ "success": false, "error": text });
        let numbers = |name: &str| request[name].as_array().map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>());
        let action = match (request["action"].as_str().unwrap_or("status"), self.prompts.open()) {
            ("status", open) => {
                let question = match open {
                    Some((Question::Screenshot(asked), View::Picker(picker))) => {
                        json!({ "app_id": asked.app_id, "wanted": "picture", "picker": picker.to_json() })
                    }
                    Some((Question::Color(asked), View::Color(picker))) => {
                        json!({ "app_id": asked.app_id, "wanted": "color", "color": picker.shown() })
                    }
                    _ => Value::Null,
                };
                return json!({ "success": true, "portal": self.portal.is_some(), "question": question });
            }
            ("cancel", Some((Question::Screenshot(_) | Question::Color(_), _))) => Action::Cancel,
            ("pick", Some((Question::Color(_), _))) => match numbers("point").as_deref() {
                Some(&[x, y]) => Action::Point((x, y).into()),
                _ => return error("which color? give \"point\": [X, Y]".into()),
            },
            ("pick", Some((Question::Screenshot(_), View::Picker(picker)))) => {
                match (numbers("area").as_deref(), picker.find(&request)) {
                    (Some(&[x, y, w, h]), _) => Action::Area(Rectangle::new((x, y).into(), (w, h).into())),
                    (None, Some(i)) => Action::Choose(i),
                    _ => return error("no such choice".into()),
                }
            }
            ("pick" | "cancel", _) => return error("no app waits for a screenshot".into()),
            (other, _) => return error(format!("unknown action {other:?}")),
        };
        self.prompt_action(action);
        json!({ "success": true })
    }

    /// Nobody is left to read them.
    pub fn delete_screenshots(&self) {
        let _ = std::fs::remove_dir_all(picture::directory());
    }
}
