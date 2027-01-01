//! Screen casting (README decision 3): outputs, single windows and groups of windows (any container of the
//! tree) streamed through PipeWire, offered to apps through an xdg-desktop-portal ScreenCast backend.
//!
//! - [`portal`] answers xdg-desktop-portal and forwards `Start` here.
//! - [`picker`] lets the user choose (an overlay drawn by ri3); `ri3-msg -t screencast` can choose instead.
//! - [`target`] lists what can be shared and remembers choices for `persist_mode`.
//! - [`stream`] owns the PipeWire streams, [`capture`] draws each cast offscreen at its own size.
//!
//! A cast of a container follows it live: it shows the windows the container shows (the selected tab of tabbed
//! and stacked containers), cropped to their content, without titlebars, tabs or borders, so viewers see the
//! apps, not ri3's decorations nor the titles of the other tabs. It keeps rendering while the container is on a
//! hidden workspace, and changes size when the container does.
//!
//! Casts cost nothing while nothing changes: like outputs, they are looked at only after something in the
//! compositor changed ([`Ri3::damage_casts`]), at most at their frame rate, repaint only the damaged part of
//! their picture and send a frame only if there was any. Hidden windows a cast shows get their frame callbacks
//! at the cast's rate, so what they draw next brings the next frame.

mod capture;
mod picker;
pub use picker::Picker;
pub mod portal;
mod stream;
pub use stream::GpuMemory;
pub mod target;

use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use serde_json::{Value, json};
use smithay::desktop::Window;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::utils::{Clock, Logical, Monotonic, Point, Rectangle};

use ri3_tree::{ConId, Owner, Rect};

use self::capture::{CastRender, Outcome, Picture, Pointer};
pub use self::capture::{Geometry, Source};
use self::portal::{StartOutcome, StartRequest, StreamInfo};
use self::stream::{CastStream, Frame, PipeWire, State};
use self::target::{Kind, OutputInfo, Target};
use crate::backend::{AnyRenderer, RendererJob};
use crate::backend::cursor::CursorTheme;
use crate::frames::frame_time;
use crate::portal::ToPortal;
use crate::prompt::{Action, Question, View};
use crate::render::Scene;
use crate::state::Ri3;
use crate::timer::Alarm;

/// How long a new stream may take to show up in PipeWire.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// Pending `Start` reply waiting for PipeWire to assign a node ID.
enum CastReply {
    ScreenCast {
        reply: oneshot::Sender<StartOutcome>,
        info: StreamInfo,
        persist_mode: u32,
        restore: Option<String>,
    },
    RemoteDesktop {
        approved: crate::remote_desktop::ApprovedCast,
        info: StreamInfo,
        cast_restore: Option<String>,
    },
}

/// A running screen cast: one PipeWire stream.
struct Cast {
    id: u64,
    session: String,
    target: Target,
    /// The pointer is drawn into the frames.
    cursor: bool,
    stream: CastStream,
    picture: Option<Picture>,
    /// A frame the GPU is still drawing.
    unfinished: Option<(Frame, u64)>,
    /// Where it was last; still used when it shows nothing for a moment (an empty workspace).
    geometry: Geometry,
    swap_fallback: bool,
    /// Something changed since the last look.
    dirty: bool,
    /// When the cast was last drawn.
    last_look: Option<Instant>,
    /// Looks in a row that found no free buffer (a consumer that stopped reading): retry less and less often.
    stalled: u32,
    /// Frames sent.
    frames: u64,
    /// `Start`'s answer, sent once the stream has a PipeWire node.
    reply: Option<CastReply>,
    started: Instant,
    label: String,
    app_id: String,
}

pub struct ScreenCast {
    pipewire: Option<(PipeWire, RegistrationToken)>,
    casts: Vec<Cast>,
    next_id: u64,
    /// The next time casts are drawn, if anything is due. Registered with the first cast and kept: moved and disarmed,
    /// never taken out (see [`crate::timer`]).
    frame_timer: Option<Alarm>,
    /// The pointer image clients asked for, for casts with an embedded cursor.
    pub cursor_image: CursorImageStatus,
    cursor_theme: Option<CursorTheme>,
    /// Identifies this ri3 process in `restore_data`.
    instance: String,
}

impl Default for ScreenCast {
    fn default() -> ScreenCast {
        ScreenCast {
            pipewire: None,
            casts: Vec::new(),
            next_id: 0,
            frame_timer: None,
            cursor_image: CursorImageStatus::default_named(),
            cursor_theme: None,
            instance: format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
            ),
        }
    }
}

impl ScreenCast {
    /// The containers casts show, for the layout to include them.
    pub fn groups(&self) -> Vec<ConId> {
        let con = |cast: &Cast| match cast.target {
            Target::Con(con) => Some(con),
            Target::Output(_) | Target::Screen => None,
        };
        self.casts.iter().filter_map(con).collect()
    }

    /// The running casts and what each shows.
    pub fn shared(&self) -> impl Iterator<Item = (u64, String)> + '_ {
        self.casts.iter().map(|cast| (cast.id, cast.label.clone()))
    }

    pub fn is_casting(&self) -> bool {
        !self.casts.is_empty()
    }

    /// Whether a cast draws the pointer into its frames.
    pub fn shows_cursor(&self) -> bool {
        self.casts.iter().any(|cast| cast.cursor)
    }

    pub fn instance(&self) -> &str {
        &self.instance
    }
}

/// Renders the casts that are due with whatever renderer the backend has.
struct CastJob<'a, 'b> {
    scene: Scene<'a>,
    /// Only if a cast shows it.
    pointer: Option<Pointer<'b>>,
    casts: Vec<CastRender<'b>>,
}

impl RendererJob for CastJob<'_, '_> {
    type Output = Vec<Outcome>;

    fn run<R: AnyRenderer<T>, T: 'static>(mut self, renderer: &mut R) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        for cast in self.casts {
            let outcome =
                capture::render_frame::<R, T>(renderer, &mut self.scene, self.pointer.as_mut(), cast);
            outcomes.push(outcome.unwrap_or_else(|err| {
                tracing::warn!(%err, "screen cast frame failed");
                Outcome::Retry
            }));
        }
        outcomes
    }
}

impl Cast {
    fn interval(&self) -> Duration {
        let fps = self.stream.shared.borrow().format.map_or(stream::MAX_FPS, |f| f.max_fps);
        Duration::from_secs(1) / fps.max(1)
    }

    /// When to look at this cast next: never while nobody watches or nothing changed.
    fn due(&self, now: Instant) -> Option<Instant> {
        if !self.stream.is_streaming() || self.unfinished.is_some() {
            return None;
        }
        let wait = self.interval() * (1 << self.stalled.min(5));
        let earliest = self.last_look.map_or(now, |t| t + wait);
        let shared = self.stream.shared.borrow();
        if self.dirty || shared.needs_frame {
            return Some(earliest);
        }
        shared.repeats.first().map(|&at| at.max(earliest))
    }
}

impl Ri3 {
    /// The app closed its session: its casts end.
    pub fn close_casts(&mut self, session: &str) {
        let ids: Vec<u64> = self.screencast.casts.iter().filter(|c| c.session == session).map(|c| c.id).collect();
        for id in ids {
            self.end_cast(id, None);
        }
    }

    /// The outputs as the picker and restore data see them.
    pub fn output_infos(&self) -> Vec<OutputInfo> {
        self.space
            .outputs()
            .filter_map(|o| {
                let geo = self.space.output_geometry(o)?;
                let mode = o.current_mode()?;
                let size = o.current_transform().transform_size(mode.size);
                Some(OutputInfo {
                    name: o.name(),
                    rect: Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
                    pixels: (size.w, size.h),
                })
            })
            .collect()
    }

    /// An app wants to share something: ask what, unless it was told before.
    pub fn screencast_start(&mut self, request: StartRequest) {
        tracing::info!(session = %request.session, app = %request.app_id, options = ?request.options, "screen cast requested");
        if self.lock.locked {
            let _ = request.reply.send(StartOutcome::Failed("the session is locked".into()));
            return;
        }
        if let Some(data) = &request.options.restore
            && let Some(target) =
                target::restore_target(&self.tree, data, &self.screencast.instance, &self.output_infos())
        {
            tracing::info!(?target, "screen cast restored without asking");
            return self.begin_cast(request, target);
        }
        self.ask(Question::Cast(request));
    }

    /// The picker for `request`, if there is anything to share.
    pub fn cast_picker(&self, request: &StartRequest) -> Option<Picker> {
        let candidates = target::candidates(&self.tree, &self.output_infos(), request.options.types);
        let list_output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        // Sharing the group one is working in is the common case: highlight the innermost one around the focus.
        let focused = self.tree.focused(&Owner::User);
        let selected = candidates
            .iter()
            .rposition(|c| match c.target {
                Target::Con(con) => c.kind == Kind::Group && focused.is_some_and(|f| self.tree.has_ancestor(f, con)),
                Target::Output(_) | Target::Screen => false,
            })
            .unwrap_or(0);
        // Apps outside a sandbox often have no id.
        let app = if request.app_id.is_empty() { "an app" } else { &request.app_id };
        let title = format!("Share with {app}: press a key or click. Arrows and Enter work too, Escape cancels.");
        (!candidates.is_empty()).then(|| Picker::new(title, candidates, selected, list_output))
    }

    /// Starts streaming `target` for `request`; `Start` is answered once PipeWire knows the stream.
    pub fn begin_cast(&mut self, request: StartRequest, target: Target) {
        let cursor = request.options.cursor_mode & portal::CURSOR_EMBEDDED != 0;
        let id = match self.create_cast(&request.session, &request.app_id, cursor, target.clone()) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!(%err, "screen cast cannot start");
                let _ = request.reply.send(StartOutcome::Failed(err));
                return;
            }
        };
        tracing::info!(id, session = %request.session, "screen cast starting");
        let info = self.cast_stream_info(id);
        let restore = (request.options.persist_mode != 0)
            .then(|| target::restore_data(&self.tree, &target, &self.screencast.instance));
        if let Some(cast) = self.screencast.casts.iter_mut().find(|c| c.id == id) {
            cast.reply = Some(CastReply::ScreenCast {
                reply: request.reply,
                info,
                persist_mode: request.options.persist_mode,
                restore,
            });
        }
        self.check_casts();
    }

    /// Starts streaming `target` for a combined RemoteDesktop + ScreenCast session.
    pub fn create_cast_for_remote_desktop(
        &mut self,
        session: String,
        app_id: String,
        options: portal::SourceOptions,
        target: Target,
        approved: crate::remote_desktop::ApprovedCast,
        cast_restore: Option<String>,
    ) {
        let cursor = options.cursor_mode & portal::CURSOR_EMBEDDED != 0;
        let id = match self.create_cast(&session, &app_id, cursor, target) {
            Ok(id) => id,
            Err(err) => {
                tracing::warn!(%err, "remote desktop cast cannot start");
                let _ = approved.request.reply.send(crate::remote_desktop::portal::StartOutcome::Failed(err));
                return;
            }
        };
        tracing::info!(id, session = %session, "remote desktop screen cast starting");
        let info = self.cast_stream_info(id);
        if let Some(cast) = self.screencast.casts.iter_mut().find(|c| c.id == id) {
            cast.reply = Some(CastReply::RemoteDesktop { approved, info, cast_restore });
        }
        self.check_casts();
    }

    /// Logical rectangle of a PipeWire stream node belonging to `session`, for mapping absolute remote coordinates.
    pub fn cast_rect_for_node(&self, session: &str, node_id: u32) -> Option<Rect> {
        let cast = self
            .screencast
            .casts
            .iter()
            .find(|c| c.session == session && c.stream.node_id() == Some(node_id))?;
        Some(self.cast_source(&cast.target).map_or(cast.geometry.rect, |(_, g)| g.rect))
    }

    /// EIS absolute coordinate regions for the casts belonging to `session` (signed logical coordinates).
    pub fn cast_regions_for_session(&self, session: &str) -> Vec<crate::eis::RawEisRegion> {
        self.screencast
            .casts
            .iter()
            .filter(|c| c.session == session)
            .map(|c| {
                let geo = self.cast_source(&c.target).map_or(c.geometry, |(_, g)| g);
                crate::eis::RawEisRegion {
                    x: geo.rect.x,
                    y: geo.rect.y,
                    width: geo.rect.width.max(1) as u32,
                    height: geo.rect.height.max(1) as u32,
                    scale: geo.scale as f32,
                    mapping_id: Some(c.id.to_string()),
                }
            })
            .collect()
    }

    fn create_cast(&mut self, session: &str, app_id: &str, cursor: bool, target: Target) -> Result<u64, String> {
        let (_, geometry) = self.cast_source(&target).ok_or("nothing to show")?;
        if self.screencast.pipewire.as_ref().is_none_or(|(pw, _)| pw.failed.get()) {
            if let Some((_, token)) = self.screencast.pipewire.take() {
                self.loop_handle.remove(token);
            }
            let pipewire = PipeWire::connect()?;
            let token = self
                .loop_handle
                .insert_source(Generic::new(pipewire.fd().map_err(|e| e.to_string())?, Interest::READ, Mode::Level), |_, _, state| {
                    state.dispatch_pipewire();
                    Ok(PostAction::Continue)
                })
                .map_err(|e| e.to_string())?;
            self.screencast.pipewire = Some((pipewire, token));
        }
        self.screencast.next_id += 1;
        let id = self.screencast.next_id;
        let label = self.target_label(&target);
        let gpu = self.backend.gpus().and_then(|gpus| gpus.cast_memory()).map(Rc::new);
        let (pipewire, _) = self.screencast.pipewire.as_ref().expect("connected");
        let stream = pipewire.create_stream(
            &format!("ri3-screencast-{id}"),
            &format!("ri3: {label}"),
            (geometry.size.0 as u32, geometry.size.1 as u32),
            gpu,
        )?;
        self.screencast.casts.push(Cast {
            id,
            session: session.to_string(),
            target,
            cursor,
            stream,
            picture: None,
            unfinished: None,
            geometry,
            swap_fallback: false,
            dirty: true,
            last_look: None,
            stalled: 0,
            frames: 0,
            reply: None,
            started: Instant::now(),
            label,
            app_id: app_id.to_string(),
        });
        // From now on layouts include what the cast shows.
        self.apply_layout();
        self.tell_desktop();
        // Gives up on a stream PipeWire never sets up.
        let timeout = Timer::from_duration(START_TIMEOUT);
        let _ = self.loop_handle.insert_source(timeout, |_, _, state| {
            state.check_casts();
            TimeoutAction::Drop
        });
        Ok(id)
    }

    fn target_label(&self, target: &Target) -> String {
        match target {
            Target::Output(name) => name.clone(),
            Target::Screen => "all monitors".into(),
            Target::Con(con) => {
                let Some(c) = self.tree.try_get(*con) else { return String::new() };
                match &c.window {
                    Some(w) => w.class.clone().unwrap_or_default(),
                    None if c.kind == ri3_tree::ConKind::Workspace => format!("workspace {}", c.name()),
                    None => self.tree.layout_summary(*con),
                }
            }
        }
    }

    fn cast_stream_info(&self, id: u64) -> StreamInfo {
        let cast = self.screencast.casts.iter().find(|c| c.id == id).expect("cast exists");
        let rect = self.cast_source(&cast.target).map(|(_, g)| g.rect).unwrap_or_default();
        let (position, source_type) = match cast.target {
            Target::Output(_) | Target::Screen => (Some((rect.x, rect.y)), portal::SOURCE_MONITOR),
            Target::Con(_) => (None, portal::SOURCE_WINDOW),
        };
        StreamInfo { node_id: 0, id: id.to_string(), size: (rect.width, rect.height), position, source_type }
    }

    /// What `target` shows now and where, or `None` if it is gone or shows nothing.
    pub fn cast_source(&self, target: &Target) -> Option<(Source, Geometry)> {
        match target {
            Target::Screen => None,
            Target::Output(name) => {
                let output = self.space.outputs().find(|o| o.name() == *name)?.clone();
                let geo = self.space.output_geometry(&output)?;
                let mode = output.current_mode()?;
                let size = output.current_transform().transform_size(mode.size);
                let rect = Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h);
                let scale = output.current_scale().fractional_scale();
                Some((Source::Output(output), Geometry { rect, scale, size: (size.w, size.h) }))
            }
            Target::Con(con) => {
                // As laid out on screen; a cast that just starts is not part of that layout yet.
                let layout = self.layouts.current();
                let group = layout.group(*con).cloned().or_else(|| self.tree.exists(*con).then(|| self.tree.group(*con))?)?;
                let scale = self.output_of_con(*con).map_or(1.0, |o| o.current_scale().fractional_scale());
                let windows = group.windows.iter().filter_map(|(id, place)| Some((self.windows.get(*id)?.clone(), *place)));
                let (windows, rect) = (windows.collect(), group.rect);
                Some((Source::Windows(windows), Geometry::new(rect, scale)))
            }
        }
    }

    fn dispatch_pipewire(&mut self) {
        if let Some((pipewire, _)) = &self.screencast.pipewire {
            pipewire.dispatch();
        }
        self.check_casts();
        self.schedule_casts();
    }

    /// Answers `Start` for streams that got their node, and ends casts whose stream or target is gone.
    pub fn check_casts(&mut self) {
        let mut ended = Vec::new();
        let mut ready_rd = Vec::new();
        for cast in &mut self.screencast.casts {
            let state = cast.stream.state();
            if let Some(node) = cast.stream.node_id()
                && cast.reply.is_some()
                && matches!(state, State::Paused | State::Streaming)
            {
                match cast.reply.take().expect("checked") {
                    CastReply::ScreenCast { reply, mut info, persist_mode, restore } => {
                        info.node_id = node;
                        tracing::info!(id = cast.id, node, target = %cast.label, app = %cast.app_id, "screen cast started");
                        if reply.send(StartOutcome::Started { streams: vec![info], persist_mode, restore }).is_err() {
                            ended.push((cast.id, "the app stopped waiting".to_string()));
                        }
                    }
                    CastReply::RemoteDesktop { approved, mut info, cast_restore } => {
                        info.node_id = node;
                        tracing::info!(id = cast.id, node, target = %cast.label, app = %cast.app_id, "remote desktop cast started");
                        ready_rd.push((approved, info, cast_restore));
                    }
                }
            }
            if let State::Gone(why) = &state {
                ended.push((cast.id, why.clone()));
            } else if cast.reply.is_some() && cast.started.elapsed() >= START_TIMEOUT {
                ended.push((cast.id, "PipeWire did not set up the stream".into()));
            }
        }
        for (approved, info, cast_restore) in ready_rd {
            self.activate_remote_desktop(
                approved.request,
                vec![info],
                approved.remember,
                cast_restore,
                approved.restored_grant,
            );
        }
        for (id, why) in ended {
            self.end_cast(id, Some(&why));
        }
    }

    /// Stops all casts and tells the apps.
    pub fn end_casts(&mut self, reason: &str) {
        for id in self.screencast.casts.iter().map(|c| c.id).collect::<Vec<_>>() {
            self.end_cast(id, Some(reason));
        }
    }

    /// Stops a cast. With a reason (not asked by the app), the app is told its session ended.
    fn end_cast(&mut self, id: u64, reason: Option<&str>) {
        let Some(i) = self.screencast.casts.iter().position(|c| c.id == id) else { return };
        let cast = self.screencast.casts.remove(i);
        tracing::info!(id, target = %cast.label, reason = reason.unwrap_or("closed by the app"), "screen cast ended");
        if let Some(reply) = cast.reply {
            let msg = reason.unwrap_or("closed").to_string();
            match reply {
                CastReply::ScreenCast { reply, .. } => drop(reply.send(StartOutcome::Failed(msg))),
                CastReply::RemoteDesktop { approved, .. } => {
                    drop(approved.request.reply.send(crate::remote_desktop::portal::StartOutcome::Failed(msg)));
                }
            }
        }
        if reason.is_some() && !self.screencast.casts.iter().any(|c| c.session == cast.session) {
            if let Some(rd_id) = self.remote_desktop.sessions.iter().find(|s| s.session == cast.session).map(|s| s.id) {
                self.end_remote_desktop_by_id(rd_id, reason, reason == Some("stopped by the user"));
            } else {
                self.tell_portal(ToPortal::SessionClosed(cast.session));
            }
        }
        // Nothing to keep between casts: the PipeWire connection, its thread and cursor images go.
        drop(cast.stream);
        if self.screencast.casts.is_empty() {
            if let Some((pipewire, token)) = self.screencast.pipewire.take() {
                self.loop_handle.remove(token);
                drop(pipewire);
            }
            if let Some(timer) = &self.screencast.frame_timer {
                timer.cancel(&self.loop_handle);
            }
            self.screencast.cursor_theme = None;
        }
        self.tell_desktop();
    }

    /// Something on screen or in a window changed (called whenever outputs need a redraw): casts have to be
    /// looked at, and those whose target is gone end.
    pub fn damage_casts(&mut self) {
        if self.screencast.casts.is_empty() {
            return;
        }
        let gone: Vec<u64> = self
            .screencast
            .casts
            .iter()
            .filter(|cast| match &cast.target {
                Target::Con(con) => !self.tree.exists(*con),
                Target::Output(name) => !self.space.outputs().any(|o| o.name() == *name),
                Target::Screen => true,
            })
            .map(|cast| cast.id)
            .collect();
        for id in gone {
            self.end_cast(id, Some("what it showed is gone"));
        }
        for cast in &mut self.screencast.casts {
            cast.dirty = true;
        }
        self.schedule_casts();
    }

    /// Arranges for casts to be drawn when the first of them is due. No timer runs while none is. While the
    /// session is locked casts keep their last picture.
    fn schedule_casts(&mut self) {
        if self.lock.locked {
            return;
        }
        let now = Instant::now();
        let Some(next) = self.screencast.casts.iter().filter_map(|c| c.due(now)).min() else { return };
        if self.screencast.frame_timer.is_none() {
            self.screencast.frame_timer = Alarm::new(&self.loop_handle, |state| {
                state.render_casts();
                state.schedule_casts();
            });
        }
        if let Some(timer) = &self.screencast.frame_timer {
            timer.set_earlier(&self.loop_handle, next);
        }
    }

    /// Draws every cast that is due, sends what changed, and lets the hidden windows among them draw again.
    fn render_casts(&mut self) {
        if self.lock.locked {
            return;
        }
        self.apply_put_off_layout();
        let now = Instant::now();
        // A little early is on time, so timers that fire just before the deadline do not skip a frame.
        let soon = now + Duration::from_millis(1);
        let mut due: Vec<(usize, Source, Geometry)> = Vec::new();
        for (i, cast) in self.screencast.casts.iter().enumerate() {
            if cast.due(now).is_some_and(|at| at <= soon) {
                let (source, geometry) =
                    self.cast_source(&cast.target).unwrap_or((Source::Windows(Vec::new()), cast.geometry));
                due.push((i, source, geometry));
            }
        }
        if due.is_empty() {
            return;
        }
        let hidden: Vec<Window> = due
            .iter()
            .filter_map(|(_, source, _)| match source {
                Source::Windows(windows) => Some(windows),
                Source::Output(_) => None,
            })
            .flatten()
            .map(|(window, _)| window)
            .filter(|window| self.space.element_location(window).is_none())
            .cloned()
            .collect();
        let location = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let with_cursor: Vec<bool> =
            due.iter().map(|(i, _, geometry)| self.shows_pointer(&self.screencast.casts[*i], geometry, location)).collect();

        let layout = self.layouts.current();
        let Ri3 { windows, closing, decorations, colors, text, icons, config, lock, overlays, drag, input_method, backend, screencast, .. } = self;
        let ScreenCast { casts, cursor_image, cursor_theme, .. } = screencast;
        let pointer = with_cursor.contains(&true).then(|| Pointer {
            location,
            status: cursor_image,
            theme: cursor_theme.get_or_insert_with(CursorTheme::load),
        });
        let indices: Vec<usize> = due.iter().map(|(i, ..)| *i).collect();
        let mut due = due.into_iter().zip(with_cursor).peekable();
        let mut renders = Vec::new();
        for (i, cast) in casts.iter_mut().enumerate() {
            let Some(((_, source, geometry), cursor)) = due.next_if(|((j, ..), _)| *j == i) else { continue };
            cast.dirty = false;
            cast.last_look = Some(now);
            {
                let mut shared = cast.stream.shared.borrow_mut();
                if shared.repeats.iter().any(|&at| at <= soon) {
                    shared.repeats.retain(|&at| at > soon);
                    shared.needs_frame = true;
                }
            }
            cast.geometry = geometry;
            cast.stream.offer_size(geometry.size.0 as u32, geometry.size.1 as u32);
            renders.push(CastRender {
                stream: &cast.stream,
                picture: &mut cast.picture,
                swap_fallback: &mut cast.swap_fallback,
                source,
                geometry,
                cursor,
            });
        }
        let scene = Scene {
            layout,
            windows,
            closing,
            decorations,
            colors,
            text,
            icons,
            config: &config.config,
            lock,
            overlays,
            above: crate::above::surfaces(drag, input_method, location),
            prompts: None,
            release_shm: backend.releases_shm_early(),
        };
        let outcomes = match backend.with_renderer(CastJob { scene, pointer, casts: renders }) {
            Ok(outcomes) => outcomes,
            Err(err) => {
                tracing::warn!(%err, "screen cast: no renderer");
                indices.iter().map(|_| Outcome::Retry).collect()
            }
        };
        for (i, outcome) in indices.into_iter().zip(outcomes) {
            let cast = &mut self.screencast.casts[i];
            match outcome {
                Outcome::Unchanged => cast.stalled = 0,
                Outcome::Drawn { frame, picture, fence } => {
                    cast.stalled = 0;
                    cast.unfinished = Some((frame, picture));
                    let id = cast.id;
                    self.send_when_finished(id, fence);
                }
                Outcome::Retry => {
                    cast.stalled += 1;
                    cast.dirty = true;
                }
            }
        }

        // Frame callbacks at the cast's rate instead of the 1 Hz of other hidden windows.
        if let Some(output) = self.space.outputs().next().cloned() {
            let elapsed = frame_time();
            for window in hidden {
                window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| None);
            }
        }
    }

    /// Sends a cast's frame once the GPU has drawn it: consumers should not have to wait for it, and not every
    /// driver makes them.
    fn send_when_finished(&mut self, id: u64, fence: Option<OwnedFd>) {
        if let Some(fence) = fence {
            let waiting = self.loop_handle.insert_source(Generic::new(fence, Interest::READ, Mode::OneShot), move |_, _, state| {
                state.send_frame(id);
                state.schedule_casts();
                Ok(PostAction::Remove)
            });
            match waiting {
                Ok(_) => return,
                Err(err) => tracing::warn!(%err, "screen cast: cannot wait for the GPU"),
            }
        }
        self.send_frame(id);
    }

    fn send_frame(&mut self, id: u64) {
        let Some(cast) = self.screencast.casts.iter_mut().find(|c| c.id == id) else { return };
        let Some((frame, picture)) = cast.unfinished.take() else { return };
        let now = Duration::from(Clock::<Monotonic>::new().now()).as_nanos() as i64;
        cast.stream.queue(frame, picture, cast.frames, now);
        cast.frames += 1;
    }

    /// Whether the pointer is drawn into a cast: asked for, and over what the cast shows on screen.
    fn shows_pointer(&self, cast: &Cast, geometry: &Geometry, at: Point<f64, Logical>) -> bool {
        let on_screen = match cast.target {
            Target::Output(_) | Target::Screen => true,
            Target::Con(con) => self.tree.is_window_visible(con),
        };
        let r = geometry.rect;
        cast.cursor && on_screen && Rectangle::new((r.x, r.y).into(), (r.width, r.height).into()).to_f64().contains(at)
    }

    /// `ri3-msg -t screencast [JSON]`: the state of screen casting, and the picker's choice for tests and
    /// scripts. Requests: `{}` or `{"action":"status"}`; `{"action":"candidates","types":3}`;
    /// `{"action":"pick","hint":"c"}`, `{"action":"pick","con_id":12}`, `{"action":"pick","output":"DP-1"}`;
    /// `{"action":"cancel"}`; `{"action":"stop","cast":1}`.
    pub fn handle_screencast_ipc(&mut self, payload: &[u8]) -> Value {
        let request: Value = if payload.iter().all(u8::is_ascii_whitespace) {
            json!({})
        } else {
            match serde_json::from_slice(payload) {
                Ok(v) => v,
                Err(err) => return json!({ "success": false, "error": format!("invalid JSON: {err}") }),
            }
        };
        match request["action"].as_str().unwrap_or("status") {
            "status" => self.screencast_status(),
            "candidates" => {
                let types = request["types"].as_u64().unwrap_or(3) as u32;
                let list = target::candidates(&self.tree, &self.output_infos(), types);
                json!({ "success": true, "candidates": list.iter().map(|c| c.to_json()).collect::<Vec<_>>() })
            }
            "pick" => {
                let Some((Question::Cast(_), View::Picker(picker))) = self.prompts.open() else {
                    return json!({ "success": false, "error": "no screen cast is waiting for a choice" });
                };
                match picker.find(&request) {
                    Some(i) => {
                        self.prompt_action(Action::Choose(i));
                        json!({ "success": true })
                    }
                    None => json!({ "success": false, "error": "no such choice" }),
                }
            }
            "cancel" => {
                if !matches!(self.prompts.open(), Some((Question::Cast(_), _))) {
                    return json!({ "success": false, "error": "no picker is open" });
                }
                self.prompt_action(Action::Cancel);
                json!({ "success": true })
            }
            "stop" => {
                let Some(id) = request["cast"].as_u64() else {
                    return json!({ "success": false, "error": "which cast? give \"cast\": ID" });
                };
                if !self.screencast.casts.iter().any(|c| c.id == id) {
                    return json!({ "success": false, "error": "no such cast" });
                }
                self.end_cast(id, Some("stopped by the user"));
                json!({ "success": true })
            }
            other => json!({ "success": false, "error": format!("unknown action {other:?}") }),
        }
    }

    fn screencast_status(&self) -> Value {
        let picker = match self.prompts.open() {
            Some((Question::Cast(request), View::Picker(picker))) => {
                let mut picker = picker.to_json();
                picker["session"] = json!(request.session);
                picker
            }
            _ => Value::Null,
        };
        let casts: Vec<Value> = self
            .screencast
            .casts
            .iter()
            .map(|c| {
                let shared = c.stream.shared.borrow();
                let (kind, con, output) = match &c.target {
                    Target::Output(name) => ("output", None, Some(name.clone())),
                    Target::Screen => ("screen", None, None),
                    Target::Con(con) => ("con", Some(con.0), None),
                };
                json!({
                    "id": c.id,
                    "session": c.session,
                    "app_id": c.app_id,
                    "target": { "kind": kind, "con_id": con, "output": output },
                    "label": self.target_label(&c.target),
                    "node_id": shared.node_id,
                    "state": format!("{:?}", shared.state),
                    "size": shared.format.map(|f| [f.width, f.height]),
                    "frames": c.frames,
                    "gpu_buffers": shared.format.is_some_and(|f| f.modifier.is_some()),
                    "cursor": c.cursor,
                })
            })
            .collect();
        json!({
            "success": true,
            "portal": self.portal.is_some(),
            "picker": picker,
            "casts": casts,
        })
    }
}
