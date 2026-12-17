//! Screen casting (README decision 3): outputs, single windows and groups of windows (any container of the
//! tree) streamed through PipeWire, offered to apps through an xdg-desktop-portal ScreenCast backend.
//!
//! - [`portal`] answers xdg-desktop-portal on the session bus and forwards `Start` here.
//! - [`picker`] lets the user choose (an overlay drawn by ri3); `ri3-msg -t screencast` can choose instead.
//! - [`target`] lists what can be shared and remembers choices for `persist_mode`.
//! - [`stream`] owns the PipeWire streams, [`capture`] draws each cast offscreen at its own size.
//!
//! A cast of a container follows it live: it shows the windows the container shows (the selected tab of tabbed
//! and stacked containers), cropped to their content, without titlebars, tabs or borders, so viewers see the
//! apps, not ri3's decorations nor the titles of the other tabs. It keeps rendering while the container is on a
//! hidden workspace, and changes size when the container does.

mod capture;
mod picker;
pub use picker::Picker;
pub mod portal;
mod stream;
pub mod target;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use serde_json::{Value, json};
use smithay::backend::input::{ButtonState, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent};
use smithay::backend::renderer::{Bind, ExportMem, ImportAll, ImportMem, Offscreen, Renderer, Texture};
use smithay::input::keyboard::{FilterResult, Keysym};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::calloop::channel::{Channel, Event as ChannelEvent};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::utils::SERIAL_COUNTER;

use ri3_tree::Rect;

use self::capture::{CastRender, Geometry, OffscreenFrame, Pointer, Source};
use self::picker::Action;
use self::portal::{Portal, SourceOptions, StartOutcome, StreamInfo, ToCompositor};
use self::stream::{CastStream, PipeWire, State};
use self::target::{OutputInfo, Target};
use crate::backend::RendererJob;
use crate::backend::cursor::CursorTheme;
use crate::render::Scene;
use crate::state::Ri3;

/// How often casts look for changes; each cast sends at most its negotiated frame rate.
const TICK: Duration = Duration::from_millis(1000 / stream::MAX_FPS as u64);
/// How long a new stream may take to show up in PipeWire.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// A `Start` call waiting for the user's choice.
struct StartRequest {
    session: String,
    app_id: String,
    options: SourceOptions,
    reply: oneshot::Sender<StartOutcome>,
}

/// A running screen cast: one PipeWire stream.
struct Cast {
    id: u64,
    session: String,
    target: Target,
    /// The pointer is drawn into the frames.
    cursor: bool,
    stream: CastStream,
    offscreen: Option<OffscreenFrame>,
    swap_fallback: bool,
    seq: u64,
    last_frame: Option<Instant>,
    /// `Start`'s answer, sent once the stream has a PipeWire node.
    reply: Option<(oneshot::Sender<StartOutcome>, StreamInfo, u32, Option<String>)>,
    started: Instant,
    label: String,
    app_id: String,
}

pub struct ScreenCast {
    portal: Option<Portal>,
    pipewire: Option<(PipeWire, RegistrationToken)>,
    casts: Vec<Cast>,
    next_id: u64,
    pub picker: Option<Picker>,
    /// Further `Start` calls while the picker is open; they get the picker in turn.
    waiting: VecDeque<StartRequest>,
    /// The request the open picker answers.
    picking: Option<StartRequest>,
    timer: Option<RegistrationToken>,
    /// The pointer image clients asked for, for casts with an embedded cursor.
    pub cursor_image: CursorImageStatus,
    cursor_theme: Option<CursorTheme>,
    /// Identifies this ri3 process in `restore_data`.
    instance: String,
}

impl Default for ScreenCast {
    fn default() -> ScreenCast {
        ScreenCast {
            portal: None,
            pipewire: None,
            casts: Vec::new(),
            next_id: 0,
            picker: None,
            waiting: VecDeque::new(),
            picking: None,
            timer: None,
            cursor_image: CursorImageStatus::default_named(),
            cursor_theme: None,
            instance: String::new(),
        }
    }
}

/// Renders the casts that are due with whatever renderer the backend has.
struct CastJob<'a, 'b> {
    scene: Scene<'a>,
    pointer: Pointer<'b>,
    casts: Vec<CastRender<'b>>,
    pts: i64,
}

impl RendererJob for CastJob<'_, '_> {
    type Output = Vec<bool>;

    fn run<R, T>(mut self, renderer: &mut R) -> Vec<bool>
    where
        R: Renderer + ImportAll + ImportMem + Offscreen<T> + Bind<T> + ExportMem,
        R::TextureId: Send + Clone + Texture + 'static,
        T: 'static,
    {
        let mut sent = Vec::new();
        for cast in self.casts {
            match capture::render_frame::<R, T>(renderer, &mut self.scene, &mut self.pointer, cast, self.pts) {
                Ok(s) => sent.push(s),
                Err(err) => {
                    tracing::warn!(%err, "screen cast frame failed");
                    sent.push(false);
                }
            }
        }
        sent
    }
}

impl Ri3 {
    /// Offers screen casting on the session bus (the user's session only; agent sessions have no screen to
    /// share with apps outside).
    pub fn start_screencast(&mut self) {
        if self.agent_name.is_some() {
            return;
        }
        self.screencast.instance = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
        );
        let (tx, channel): (_, Channel<ToCompositor>) = smithay::reexports::calloop::channel::channel();
        let inserted = self.loop_handle.insert_source(channel, |event, _, state| {
            if let ChannelEvent::Msg(message) = event {
                state.portal_request(message);
            }
        });
        if let Err(err) = inserted {
            tracing::warn!(%err, "screen cast: cannot listen to the portal");
            return;
        }
        self.screencast.portal = Some(Portal::spawn(tx));
    }

    fn portal_request(&mut self, message: ToCompositor) {
        match message {
            ToCompositor::Start { session, app_id, options, reply } => {
                self.screencast_start(StartRequest { session, app_id, options, reply })
            }
            ToCompositor::CancelStart { session } => self.cancel_requests(&session),
            ToCompositor::CloseSession { session } => {
                self.cancel_requests(&session);
                let ids: Vec<u64> = self.screencast.casts.iter().filter(|c| c.session == session).map(|c| c.id).collect();
                for id in ids {
                    self.end_cast(id, None);
                }
            }
        }
    }

    /// Drops pending `Start` calls of `session`, closing the picker if it was for it.
    fn cancel_requests(&mut self, session: &str) {
        self.screencast.waiting.retain(|r| r.session != session);
        if self.screencast.picking.as_ref().is_some_and(|r| r.session == session) {
            self.close_picker(StartOutcome::Cancelled);
        }
    }

    /// The outputs as the picker and restore data see them.
    fn output_infos(&self) -> Vec<OutputInfo> {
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

    fn screencast_start(&mut self, request: StartRequest) {
        tracing::info!(session = %request.session, app = %request.app_id, options = ?request.options, "screen cast requested");
        if let Some(data) = &request.options.restore
            && let Some(target) =
                target::restore_target(&self.tree, data, &self.screencast.instance, &self.output_infos())
        {
            tracing::info!(?target, "screen cast restored without asking");
            return self.begin_cast(request, target);
        }
        if self.screencast.picking.is_some() {
            self.screencast.waiting.push_back(request);
        } else {
            self.open_picker(request);
        }
    }

    fn open_picker(&mut self, request: StartRequest) {
        let candidates = target::candidates(&self.tree, &self.output_infos(), request.options.types);
        if candidates.is_empty() {
            let _ = request.reply.send(StartOutcome::Failed("nothing to share".into()));
            return;
        }
        let list_output = self.focused_output().map(|o| o.name()).unwrap_or_default();
        self.screencast.picker = Some(Picker::new(request.session.clone(), candidates, list_output));
        self.screencast.picking = Some(request);
        self.needs_redraw = true;
    }

    /// Closes the picker without a choice, answering its request with `outcome`, and shows the next one.
    fn close_picker(&mut self, outcome: StartOutcome) {
        self.screencast.picker = None;
        if let Some(request) = self.screencast.picking.take() {
            let _ = request.reply.send(outcome);
        }
        self.needs_redraw = true;
        if let Some(next) = self.screencast.waiting.pop_front() {
            self.open_picker(next);
        }
    }

    fn picker_choose(&mut self, index: usize) {
        let Some(target) = self.screencast.picker.as_ref().and_then(|p| p.candidates.get(index)).map(|c| c.target.clone())
        else {
            return;
        };
        self.screencast.picker = None;
        self.needs_redraw = true;
        if let Some(request) = self.screencast.picking.take() {
            self.begin_cast(request, target);
        }
        if let Some(next) = self.screencast.waiting.pop_front() {
            self.open_picker(next);
        }
    }

    fn picker_action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Redraw => self.needs_redraw = true,
            Action::Choose(i) => self.picker_choose(i),
            Action::Cancel => self.close_picker(StartOutcome::Cancelled),
        }
    }

    /// While the picker is open it takes the keyboard and clicks. Returns the event if it is not for the picker.
    pub fn picker_input<I: InputBackend>(&mut self, event: InputEvent<I>) -> Option<InputEvent<I>> {
        if self.screencast.picker.is_none() {
            return Some(event);
        }
        match event {
            InputEvent::Keyboard { event, .. } => {
                let keyboard = self.seat.get_keyboard().unwrap();
                let pressed = event.state() == KeyState::Pressed;
                let serial = SERIAL_COUNTER.next_serial();
                let sym = keyboard.input::<Keysym, _>(self, event.key_code(), event.state(), serial, Event::time(&event), |_, _, handle| {
                    FilterResult::Intercept(handle.modified_sym())
                });
                if pressed && let Some(sym) = sym {
                    let action = self.screencast.picker.as_mut().map_or(Action::None, |p| p.key(sym));
                    self.picker_action(action);
                }
                None
            }
            InputEvent::PointerButton { event, .. } => {
                if event.state() == ButtonState::Pressed {
                    let at = self.seat.get_pointer().unwrap().current_location();
                    let action = self.screencast.picker.as_ref().map_or(Action::None, |p| p.click(at));
                    self.picker_action(action);
                }
                None
            }
            event => Some(event),
        }
    }

    /// Starts streaming `target` for `request`; `Start` is answered once PipeWire knows the stream.
    fn begin_cast(&mut self, request: StartRequest, target: Target) {
        let id = match self.create_cast(&request, target.clone()) {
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
            cast.reply = Some((request.reply, info, request.options.persist_mode, restore));
        }
        self.check_casts();
    }

    fn create_cast(&mut self, request: &StartRequest, target: Target) -> Result<u64, String> {
        let (_, geometry) = self.cast_source(&target).ok_or("nothing to show")?;
        if self.screencast.pipewire.as_ref().is_none_or(|(pw, _)| pw.failed.get()) {
            if let Some((_, token)) = self.screencast.pipewire.take() {
                self.loop_handle.remove(token);
            }
            let pipewire = PipeWire::connect()?;
            let token = self
                .loop_handle
                .insert_source(Generic::new(pipewire.fd(), Interest::READ, Mode::Level), |_, _, state| {
                    state.dispatch_pipewire();
                    Ok(PostAction::Continue)
                })
                .map_err(|e| e.to_string())?;
            self.screencast.pipewire = Some((pipewire, token));
        }
        self.screencast.next_id += 1;
        let id = self.screencast.next_id;
        let label = self.target_label(&target);
        let (pipewire, _) = self.screencast.pipewire.as_ref().expect("connected");
        let stream = pipewire.create_stream(
            &format!("ri3-screencast-{id}"),
            &format!("ri3: {label}"),
            geometry.size.0 as u32,
            geometry.size.1 as u32,
        )?;
        self.screencast.casts.push(Cast {
            id,
            session: request.session.clone(),
            target,
            cursor: request.options.cursor_mode & portal::CURSOR_EMBEDDED != 0,
            stream,
            offscreen: None,
            swap_fallback: false,
            seq: 0,
            last_frame: None,
            reply: None,
            started: Instant::now(),
            label,
            app_id: request.app_id.clone(),
        });
        if self.screencast.timer.is_none() {
            let token = self.loop_handle.insert_source(Timer::from_duration(TICK), |_, _, state| {
                if state.screencast.casts.is_empty() {
                    state.screencast.timer = None;
                    return TimeoutAction::Drop;
                }
                state.cast_tick();
                TimeoutAction::ToDuration(TICK)
            });
            self.screencast.timer = token.ok();
        }
        Ok(id)
    }

    fn target_label(&self, target: &Target) -> String {
        match target {
            Target::Output(name) => name.clone(),
            Target::Con(con) => {
                let c = self.tree.get(*con);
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
            Target::Output(_) => (Some((rect.x, rect.y)), portal::SOURCE_MONITOR),
            Target::Con(_) => (None, portal::SOURCE_WINDOW),
        };
        StreamInfo { node_id: 0, id: id.to_string(), size: (rect.width, rect.height), position, source_type }
    }

    /// What `target` shows now and where, or `None` if it is gone or shows nothing.
    fn cast_source(&self, target: &Target) -> Option<(Source, Geometry)> {
        match target {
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
                if !self.tree.exists(*con) {
                    return None;
                }
                let rect = self.tree.group_content_rect(*con)?;
                let scale = self.output_of_con(*con).map_or(1.0, |o| o.current_scale().fractional_scale());
                let windows = self
                    .tree
                    .group_shown_windows(*con)
                    .into_iter()
                    .filter_map(|c| {
                        let c = self.tree.get(c);
                        let window = self.windows.get(c.window.as_ref()?.id?)?.clone();
                        let loc = window.geometry().loc;
                        let at = (c.rect.x + c.window_rect.x - loc.x, c.rect.y + c.window_rect.y - loc.y);
                        Some((window, at))
                    })
                    .collect();
                Some((Source::Windows(windows), Geometry::new(rect, scale)))
            }
        }
    }

    fn dispatch_pipewire(&mut self) {
        if let Some((pipewire, _)) = &self.screencast.pipewire {
            pipewire.dispatch();
        }
        self.check_casts();
    }

    /// Answers `Start` for streams that got their node, and ends casts whose stream or target is gone.
    fn check_casts(&mut self) {
        let mut ended = Vec::new();
        for cast in &mut self.screencast.casts {
            let state = cast.stream.state();
            if let Some(node) = cast.stream.node_id()
                && cast.reply.is_some()
                && matches!(state, State::Paused | State::Streaming)
            {
                let (reply, mut info, persist_mode, restore) = cast.reply.take().expect("checked");
                info.node_id = node;
                tracing::info!(id = cast.id, node, target = %cast.label, app = %cast.app_id, "screen cast started");
                if reply.send(StartOutcome::Started { streams: vec![info], persist_mode, restore }).is_err() {
                    ended.push((cast.id, "the app stopped waiting".to_string()));
                }
            }
            if let State::Gone(why) = &state {
                ended.push((cast.id, why.clone()));
            } else if cast.reply.is_some() && cast.started.elapsed() > START_TIMEOUT {
                ended.push((cast.id, "PipeWire did not set up the stream".into()));
            }
        }
        for (id, why) in ended {
            self.end_cast(id, Some(&why));
        }
    }

    /// Stops a cast. With a reason (not asked by the app), the app is told its session ended.
    fn end_cast(&mut self, id: u64, reason: Option<&str>) {
        let Some(i) = self.screencast.casts.iter().position(|c| c.id == id) else { return };
        let cast = self.screencast.casts.remove(i);
        tracing::info!(id, target = %cast.label, reason = reason.unwrap_or("closed by the app"), "screen cast ended");
        if let Some((reply, ..)) = cast.reply {
            let _ = reply.send(StartOutcome::Failed(reason.unwrap_or("closed").to_string()));
        }
        if reason.is_some()
            && !self.screencast.casts.iter().any(|c| c.session == cast.session)
            && let Some(portal) = &self.screencast.portal
        {
            portal.session_closed(&cast.session);
        }
    }

    /// Sends a frame for every cast that is due and whose picture changed; keeps hidden windows that are being
    /// cast drawing at the cast's pace.
    fn cast_tick(&mut self) {
        self.check_casts();
        let now = Instant::now();
        let mut due = Vec::new();
        let mut gone = Vec::new();
        for (i, cast) in self.screencast.casts.iter().enumerate() {
            let Some(format) = cast.stream.shared.borrow().format else { continue };
            let interval = Duration::from_secs(1) / format.max_fps.max(1);
            if cast.last_frame.is_some_and(|t| now.duration_since(t) < interval) {
                continue;
            }
            match self.cast_source(&cast.target) {
                Some((source, geometry)) => due.push((i, source, geometry)),
                None if matches!(cast.target, Target::Con(c) if !self.tree.exists(c))
                    || matches!(&cast.target, Target::Output(n) if !self.space.outputs().any(|o| o.name() == *n)) =>
                {
                    gone.push(cast.id)
                }
                None => {}
            }
        }
        for id in gone {
            self.end_cast(id, Some("what it showed is gone"));
        }
        if due.is_empty() {
            return;
        }

        // Windows that are not on screen still draw for the cast.
        let elapsed = self.start_time.elapsed();
        if let Some(output) = self.space.outputs().next().cloned() {
            for (_, source, _) in &due {
                if let Source::Windows(windows) = source {
                    for (window, _) in windows {
                        if self.space.element_location(window).is_none() {
                            window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| None);
                        }
                    }
                }
            }
        }

        let pointer_location = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let pointer_rect_visible: Vec<bool> = due
            .iter()
            .map(|(i, _, geometry)| {
                let cast = &self.screencast.casts[*i];
                let on_screen = match cast.target {
                    Target::Output(_) => true,
                    Target::Con(con) => self.tree.is_window_visible(con),
                };
                let r = geometry.rect;
                let (x, y) = (pointer_location.x, pointer_location.y);
                cast.cursor
                    && on_screen
                    && x >= r.x as f64
                    && y >= r.y as f64
                    && x < (r.x + r.width) as f64
                    && y < (r.y + r.height) as f64
            })
            .collect();
        let pts = elapsed.as_nanos() as i64;

        let Ri3 { tree, windows, decorations, colors, text, config, backend, screencast, .. } = self;
        let ScreenCast { casts, cursor_image, cursor_theme, .. } = screencast;
        let theme = cursor_theme.get_or_insert_with(CursorTheme::load);
        let indices: Vec<usize> = due.iter().map(|(i, ..)| *i).collect();
        let mut renders = Vec::new();
        let mut due = due.into_iter().zip(pointer_rect_visible).collect::<Vec<_>>();
        for (i, cast) in casts.iter_mut().enumerate() {
            let Some(pos) = due.iter().position(|((j, ..), _)| *j == i) else { continue };
            let ((_, source, geometry), cursor) = due.swap_remove(pos);
            // Ask consumers for the new size when it changed.
            cast.stream.offer_size(geometry.size.0 as u32, geometry.size.1 as u32);
            renders.push(CastRender {
                stream: &cast.stream,
                offscreen: &mut cast.offscreen,
                swap_fallback: &mut cast.swap_fallback,
                source,
                geometry,
                cursor,
                seq: cast.seq,
            });
        }
        let job = CastJob {
            scene: Scene { tree, windows, decorations, colors, text, font: config.config.font.as_deref(), picker: None },
            pointer: Pointer { location: pointer_location, status: cursor_image, theme },
            casts: renders,
            pts,
        };
        let sent = match backend.with_renderer(job) {
            Ok(sent) => sent,
            Err(err) => {
                tracing::warn!(%err, "screen cast: no renderer");
                return;
            }
        };
        for (i, sent) in indices.into_iter().zip(sent) {
            if sent {
                let cast = &mut self.screencast.casts[i];
                cast.seq += 1;
                cast.last_frame = Some(now);
            }
        }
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
                let Some(picker) = &self.screencast.picker else {
                    return json!({ "success": false, "error": "no screen cast is waiting for a choice" });
                };
                let found = picker.candidates.iter().position(|c| {
                    request["hint"].as_str().is_some_and(|h| c.hint == h)
                        || request["con_id"].as_u64().is_some_and(|id| c.target == Target::Con(ri3_tree::ConId(id)))
                        || request["output"].as_str().is_some_and(|o| c.target == Target::Output(o.to_string()))
                });
                match found {
                    Some(i) => {
                        self.picker_choose(i);
                        json!({ "success": true })
                    }
                    None => json!({ "success": false, "error": "no such choice" }),
                }
            }
            "cancel" => {
                if self.screencast.picker.is_none() {
                    return json!({ "success": false, "error": "no picker is open" });
                }
                self.close_picker(StartOutcome::Cancelled);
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
        let picker = self.screencast.picker.as_ref().map(|p| {
            json!({
                "session": p.session,
                "selected": p.selected,
                "candidates": p.candidates.iter().map(|c| c.to_json()).collect::<Vec<_>>(),
            })
        });
        let casts: Vec<Value> = self
            .screencast
            .casts
            .iter()
            .map(|c| {
                let shared = c.stream.shared.borrow();
                let (kind, con, output) = match &c.target {
                    Target::Output(name) => ("output", None, Some(name.clone())),
                    Target::Con(con) => ("con", Some(con.0), None),
                };
                json!({
                    "id": c.id,
                    "session": c.session,
                    "app_id": c.app_id,
                    "target": { "kind": kind, "con_id": con, "output": output },
                    "label": c.label,
                    "node_id": shared.node_id,
                    "state": format!("{:?}", shared.state),
                    "size": shared.format.map(|f| [f.width, f.height]),
                    "frames": c.seq,
                    "cursor": c.cursor,
                })
            })
            .collect();
        json!({
            "success": true,
            "portal": self.screencast.portal.is_some(),
            "picker": picker,
            "casts": casts,
        })
    }
}
