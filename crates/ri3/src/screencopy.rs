//! Screen capture for clients: `wlr-screencopy-unstable-v1` (grim, slurp+grim, wf-recorder, older tools) and
//! `ext-image-copy-capture-v1` with output sources (grim 1.5+ and newer tools) and window sources (`grim -T`, OBS;
//! `ext-foreign-toplevel-image-capture-source`, for windows of the ext-foreign-toplevel-list).
//!
//! A window's picture is its contents and menus without ri3's border and title, at the scale of its monitor, also
//! while it is on another workspace or in a background tab. Damage-driven frames of a window come when it drew
//! something new. While the screen is locked, windows' frames wait.
//!
//! A capture draws the output offscreen through the same scene as the screen (so a locked session shows the
//! lock screen, never the desktop) and copies the pixels into the client's shared-memory buffer. One-shot
//! copies happen right away. Damage-driven ones (`copy_with_damage`, image-copy-capture frames) happen right
//! away if the output drew something since the client's last one, else with the output's next frame: a recorder
//! follows the screen's pace and costs nothing while the picture stands still. The pointer is not included.
//!
//! Agent sessions are separate ri3 processes: a client of the user's ri3 can capture the user's outputs, a
//! client inside a session only the session's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smithay::output::{Output, WeakOutput};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};
use smithay::reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm};
use smithay::reexports::wayland_server::{Client, DataInit, DisplayHandle, New, Resource};
use smithay::utils::{Physical, Rectangle, Transform};
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::image_capture_source::{
    ImageCaptureSource, ImageCaptureSourceHandler, ImageCaptureSourceState, OutputCaptureSourceHandler,
    OutputCaptureSourceState, ToplevelCaptureSourceHandler, ToplevelCaptureSourceState,
};
use smithay::wayland::image_copy_capture::{
    BufferConstraints, CaptureFailureReason, Frame, FrameRef, ImageCopyCaptureHandler, ImageCopyCaptureState,
    Session, SessionRef,
};
use smithay::wayland::shm::with_buffer_contents_mut;
use smithay::wayland::{Dispatch2, GlobalDispatch2};

use crate::backend::{AnyRenderer, RendererJob, Screenshot};
use crate::render::{Origin, OutputElements, push_window};
use crate::state::Ri3;
use ri3_tree::{Rect, WindowId};

const WLR_VERSION: u32 = 3;
/// Formats offered for shared-memory buffers; both are B, G, R, A/X in memory.
const SHM_FORMATS: [wl_shm::Format; 2] = [wl_shm::Format::Xrgb8888, wl_shm::Format::Argb8888];

pub struct Screencopy {
    _image_capture_source: ImageCaptureSourceState,
    output_capture_source: OutputCaptureSourceState,
    toplevel_capture_source: ToplevelCaptureSourceState,
    image_copy_capture: ImageCopyCaptureState,
    /// Open image-copy-capture sessions (dropping one stops it), with the output frame each saw last.
    sessions: Vec<(Session, Option<u64>)>,
    /// Frames waiting for their output's next frame.
    pending: Vec<Pending>,
    /// How many frames each output drew.
    frames: HashMap<Output, u64>,
    /// How many times each captured window drew something.
    windows: HashMap<WindowId, u64>,
}

enum Pending {
    Wlr(ZwlrScreencopyFrameV1, WlBuffer),
    Ext(SessionRef, Frame),
    Window(SessionRef, Frame, WindowId),
}

impl Screencopy {
    pub fn new(dh: &DisplayHandle) -> Screencopy {
        dh.create_global::<Ri3, ZwlrScreencopyManagerV1, _>(WLR_VERSION, WlrGlobal);
        Screencopy {
            _image_capture_source: ImageCaptureSourceState::new(),
            output_capture_source: OutputCaptureSourceState::new_with_filter::<Ri3, _>(dh, may_capture),
            toplevel_capture_source: ToplevelCaptureSourceState::new_with_filter::<Ri3, _>(dh, may_capture),
            image_copy_capture: ImageCopyCaptureState::new_with_filter::<Ri3, _>(dh, may_capture),
            sessions: Vec::new(),
            pending: Vec::new(),
            frames: HashMap::new(),
            windows: HashMap::new(),
        }
    }
}

fn may_capture(client: &Client) -> bool {
    crate::security::may(client, crate::security::Capability::ScreenCapture)
}

/// The output's size in buffer pixels, as the user sees it (rotation applied).
fn output_buffer_size(output: &Output) -> Option<(i32, i32)> {
    let mode = output.current_mode()?;
    let size = output.current_transform().transform_size(mode.size);
    Some((size.w, size.h))
}

fn constraints(size: (i32, i32)) -> BufferConstraints {
    BufferConstraints { size: size.into(), shm: SHM_FORMATS.to_vec(), dma: None }
}

/// Copies `region` of `shot` into a client's shm buffer of the same size (B, G, R, A in memory).
fn copy_to_shm(shot: &Screenshot, region: Rectangle<i32, Physical>, buffer: &WlBuffer) -> Result<(), String> {
    with_buffer_contents_mut(buffer, |ptr, len, data| {
        if data.width != region.size.w || data.height != region.size.h || !SHM_FORMATS.contains(&data.format) {
            return Err(format!("buffer is {}x{} {:?}, expected {:?}", data.width, data.height, data.format, region.size));
        }
        let (stride, offset) = (data.stride as usize, data.offset as usize);
        if offset + stride * data.height as usize > len || stride < data.width as usize * 4 {
            return Err("buffer does not fit its pool".into());
        }
        // Safety: the range was checked against the pool's size above.
        let bytes = unsafe { std::slice::from_raw_parts_mut(ptr.add(offset), stride * data.height as usize) };
        for row in 0..region.size.h {
            let sy = (region.loc.y + row) as usize;
            let dst = &mut bytes[row as usize * stride..][..region.size.w as usize * 4];
            let src = &shot.rgba[(sy * shot.width as usize + region.loc.x as usize) * 4..][..region.size.w as usize * 4];
            for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d.copy_from_slice(&[s[2], s[1], s[0], 0xff]);
            }
        }
        Ok(())
    })
    .map_err(|e| format!("{e:?}"))?
}

impl Ri3 {
    /// A picture of the output. In an agent session, windows that may show a secret are covered.
    fn capture_output(&mut self, output: &Output) -> Result<Screenshot, String> {
        let geometry = self.space.output_geometry(output).unwrap_or_default();
        let covered = self.covered_windows(&serde_json::Value::Null, geometry.loc);
        let (mut scene, backend) = self.scene();
        let mut shot = backend.screenshot(&mut scene, output)?;
        if !covered.is_empty() {
            let scale = f64::from(shot.width) / f64::from(geometry.size.w.max(1));
            crate::agent::cover(&mut shot, covered.into_iter().map(|(_, area)| area), scale);
        }
        Ok(shot)
    }

    fn now(&self) -> Duration {
        self.protocols.clock.now().into()
    }

    /// The number of the frame `output` shows.
    fn output_frame(&self, output: &Output) -> u64 {
        self.screencopy.frames.get(output).copied().unwrap_or_default()
    }

    /// `output` drew a frame: serves the captures waiting for it, and those of windows that drew meanwhile (while the
    /// screen was locked, for example).
    pub fn screencopy_frame_done(&mut self, output: &Output) {
        *self.screencopy.frames.entry(output.clone()).or_default() += 1;
        if self.screencopy.pending.is_empty() {
            return;
        }
        // Captures of outputs that are gone are served too: they fail.
        let (ready, waiting): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.screencopy.pending)
            .into_iter()
            .partition(|p| match p {
                Pending::Window(session, _, id) => self.window_capture_due(session, *id),
                _ => self.pending_output(p).is_none_or(|o| o == *output),
            });
        self.screencopy.pending = waiting;
        self.serve(ready);
    }

    fn serve(&mut self, ready: Vec<Pending>) {
        for pending in ready {
            match pending {
                Pending::Wlr(frame, buffer) => self.wlr_copy(&frame, &buffer, true),
                Pending::Ext(session, frame) => self.ext_copy(&session, frame),
                Pending::Window(session, frame, id) => self.window_copy(&session, frame, id),
            }
        }
    }

    /// A captured window drew something: frames waiting for that come right after this round of events.
    pub fn window_capture_drew(&mut self, window: &smithay::desktop::Window) {
        if self.screencopy.windows.is_empty() {
            return;
        }
        let Some(id) = crate::windows::Windows::id_of(window) else { return };
        let Some(version) = self.screencopy.windows.get_mut(&id) else { return };
        *version += 1;
        if self.screencopy.pending.iter().any(|p| matches!(p, Pending::Window(_, _, w) if *w == id)) {
            self.loop_handle.insert_idle(move |state| {
                let (ready, waiting) = std::mem::take(&mut state.screencopy.pending)
                    .into_iter()
                    .partition(|p| matches!(p, Pending::Window(s, _, w) if *w == id && state.window_capture_due(s, id)));
                state.screencopy.pending = waiting;
                state.serve(ready);
            });
        }
    }

    /// Whether a session of a window would see something new, or learn that the window is gone. Not while the screen
    /// is locked.
    fn window_capture_due(&self, session: &SessionRef, id: WindowId) -> bool {
        if self.windows.get(id).is_none() {
            return true;
        }
        let seen = self.screencopy.sessions.iter().find(|(s, _)| s == session).and_then(|(_, seen)| *seen);
        !self.lock.locked && seen != self.screencopy.windows.get(&id).copied()
    }

    /// The scale of the monitor a window is on (the largest if several), for its picture.
    fn window_scale(&self, window: &smithay::desktop::Window) -> f64 {
        let outputs = self.space.outputs_for_element(window);
        outputs.iter().map(|o| o.current_scale().fractional_scale()).fold(None, |a: Option<f64>, s| Some(a.map_or(s, |a| a.max(s)))).unwrap_or(1.0)
    }

    /// A window's picture size in pixels.
    fn window_buffer_size(&self, id: WindowId) -> Option<(i32, i32)> {
        let window = self.windows.get(id)?;
        let size = window.geometry().size;
        let scale = self.window_scale(window);
        let px = |v: i32| ((v as f64 * scale).round() as i32).max(1);
        (size.w > 0 && size.h > 0).then(|| (px(size.w), px(size.h)))
    }

    fn capture_window(&mut self, id: WindowId) -> Result<Screenshot, String> {
        if self.tree.find_window(id).is_some_and(|con| self.window_withheld(con)) {
            return Err("the window may show a secret".into());
        }
        let window = self.windows.get(id).cloned().ok_or("the window is gone")?;
        let size = window.geometry().size;
        let scale = self.window_scale(&window);
        let (w, h) = self.window_buffer_size(id).ok_or("the window has no size")?;

        struct Job(smithay::desktop::Window, Rect, f64, (i32, i32));
        impl RendererJob for Job {
            type Output = Result<Screenshot, String>;
            fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) -> Self::Output {
                let Job(window, place, scale, (w, h)) = self;
                let mut elements: Vec<OutputElements<R>> = Vec::new();
                push_window(renderer, &window, place, Origin { x: 0, y: 0, scale }, false, false, &mut elements);
                crate::backend::render_to_image(renderer, &elements, (w, h).into(), scale)
            }
        }
        let place = Rect::new(0, 0, size.w, size.h);
        self.backend.with_renderer(Job(window, place, scale, (w, h)))?
    }

    fn window_copy(&mut self, session: &SessionRef, frame: Frame, id: WindowId) {
        let Some((w, h)) = self.window_buffer_size(id) else {
            self.stop_session(session);
            return frame.fail(CaptureFailureReason::Stopped);
        };
        if session.current_constraints().is_some_and(|c| (c.size.w, c.size.h) != (w, h)) {
            // The window has another size now: the client allocates a new buffer and asks again.
            session.update_constraints(constraints((w, h)));
            return frame.fail(CaptureFailureReason::BufferConstraints);
        }
        let version = self.screencopy.windows.get(&id).copied();
        if let Some((_, seen)) = self.screencopy.sessions.iter_mut().find(|(s, _)| s == session) {
            *seen = version;
        }
        let buffer = frame.buffer();
        let region = Rectangle::from_size((w, h).into());
        match self.capture_window(id).and_then(|shot| copy_to_shm(&shot, region, &buffer)) {
            Ok(()) => frame.success(Transform::Normal, vec![Rectangle::from_size((w, h).into())], self.now()),
            Err(err) => {
                tracing::debug!(%err, "window capture failed");
                frame.fail(CaptureFailureReason::BufferConstraints);
            }
        }
    }

    /// The window of a session is gone: so is the session.
    fn stop_session(&mut self, session: &SessionRef) {
        if let Some(i) = self.screencopy.sessions.iter().position(|(s, _)| s == session) {
            let (session, _) = self.screencopy.sessions.remove(i);
            session.stop();
        }
    }

    /// Forgets outputs that went away; captures waiting for them fail.
    pub fn screencopy_outputs_changed(&mut self) {
        let outputs = self.backend.outputs();
        self.screencopy.frames.retain(|o, _| outputs.contains(o));
        let (waiting, gone): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.screencopy.pending)
            .into_iter()
            .partition(|p| matches!(p, Pending::Window(..)) || self.pending_output(p).is_some_and(|o| outputs.contains(&o)));
        self.screencopy.pending = waiting;
        for pending in gone {
            match pending {
                Pending::Wlr(frame, _) => frame.failed(),
                Pending::Ext(_, frame) | Pending::Window(_, frame, _) => frame.fail(CaptureFailureReason::Stopped),
            }
        }
    }

    fn pending_output(&self, pending: &Pending) -> Option<Output> {
        match pending {
            Pending::Wlr(frame, _) => frame.data::<WlrFrameData>().and_then(|d| d.output.upgrade()),
            Pending::Ext(session, _) => session.source().user_data().get::<WeakOutput>().and_then(WeakOutput::upgrade),
            Pending::Window(..) => None,
        }
    }

    fn wlr_copy(&mut self, frame: &ZwlrScreencopyFrameV1, buffer: &WlBuffer, with_damage: bool) {
        let Some(data) = frame.data::<WlrFrameData>() else { return };
        let Some(output) = data.output.upgrade() else { return frame.failed() };
        let region = data.region;
        let number = self.output_frame(&output);
        data.seen.lock().unwrap().insert(output.name(), number);
        let result = self.capture_output(&output).and_then(|shot| copy_to_shm(&shot, region, buffer));
        match result {
            Ok(()) => {
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if with_damage && frame.version() >= 2 {
                    frame.damage(0, 0, region.size.w as u32, region.size.h as u32);
                }
                let t = self.now();
                frame.ready((t.as_secs() >> 32) as u32, t.as_secs() as u32, t.subsec_nanos());
            }
            Err(err) => {
                tracing::debug!(%err, "screencopy failed");
                frame.failed();
            }
        }
    }

    fn ext_copy(&mut self, session: &SessionRef, frame: Frame) {
        let output = session.source().user_data().get::<WeakOutput>().and_then(WeakOutput::upgrade);
        let Some(output) = output else { return frame.fail(CaptureFailureReason::Stopped) };
        let Some((w, h)) = output_buffer_size(&output) else { return frame.fail(CaptureFailureReason::Unknown) };
        if session.current_constraints().is_some_and(|c| (c.size.w, c.size.h) != (w, h)) {
            // The output changed size (or rotation): the client allocates a new buffer and asks again.
            session.update_constraints(constraints((w, h)));
            return frame.fail(CaptureFailureReason::BufferConstraints);
        }
        let number = self.output_frame(&output);
        if let Some((_, seen)) = self.screencopy.sessions.iter_mut().find(|(s, _)| s == session) {
            *seen = Some(number);
        }
        let region = Rectangle::from_size((w, h).into());
        let buffer = frame.buffer();
        match self.capture_output(&output).and_then(|shot| copy_to_shm(&shot, region, &buffer)) {
            Ok(()) => {
                let t = self.now();
                // What changed is not tracked per client.
                frame.success(Transform::Normal, vec![Rectangle::from_size((w, h).into())], t);
            }
            Err(err) => {
                tracing::debug!(%err, "image copy capture failed");
                frame.fail(CaptureFailureReason::BufferConstraints);
            }
        }
    }
}

// ----- ext-image-copy-capture -----

impl ImageCaptureSourceHandler for Ri3 {}

impl ToplevelCaptureSourceHandler for Ri3 {
    fn toplevel_capture_source_state(&mut self) -> &mut ToplevelCaptureSourceState {
        &mut self.screencopy.toplevel_capture_source
    }

    fn toplevel_source_created(&mut self, source: ImageCaptureSource, toplevel: ForeignToplevelHandle) {
        if let Some(id) = self.window_of_list_handle(&toplevel) {
            source.user_data().insert_if_missing(|| id);
            self.screencopy.windows.entry(id).or_default();
        }
    }
}

impl OutputCaptureSourceHandler for Ri3 {
    fn output_capture_source_state(&mut self) -> &mut OutputCaptureSourceState {
        &mut self.screencopy.output_capture_source
    }

    fn output_source_created(&mut self, source: ImageCaptureSource, output: &Output) {
        source.user_data().insert_if_missing(|| output.downgrade());
    }
}

impl ImageCopyCaptureHandler for Ri3 {
    fn image_copy_capture_state(&mut self) -> &mut ImageCopyCaptureState {
        &mut self.screencopy.image_copy_capture
    }

    fn capture_constraints(&mut self, source: &ImageCaptureSource) -> Option<BufferConstraints> {
        if let Some(&id) = source.user_data().get::<WindowId>() {
            return Some(constraints(self.window_buffer_size(id)?));
        }
        let output = source.user_data().get::<WeakOutput>()?.upgrade()?;
        Some(constraints(output_buffer_size(&output)?))
    }

    fn new_session(&mut self, session: Session) {
        self.screencopy.sessions.push((session, None));
    }

    fn frame(&mut self, session: &SessionRef, frame: Frame) {
        if let Some(&id) = session.source().user_data().get::<WindowId>() {
            return match self.window_capture_due(session, id) {
                true => self.window_copy(session, frame, id),
                false => self.screencopy.pending.push(Pending::Window(session.clone(), frame, id)),
            };
        }
        let seen = self.screencopy.sessions.iter().find(|(s, _)| s == session).and_then(|(_, seen)| *seen);
        let output = session.source().user_data().get::<WeakOutput>().and_then(WeakOutput::upgrade);
        if output.is_some_and(|o| seen == Some(self.output_frame(&o))) {
            self.screencopy.pending.push(Pending::Ext(session.clone(), frame));
        } else {
            self.ext_copy(session, frame);
        }
    }

    fn frame_aborted(&mut self, frame: FrameRef) {
        self.screencopy.pending.retain(|p| !matches!(p, Pending::Ext(_, f) | Pending::Window(_, f, _) if *f == frame));
    }

    fn session_destroyed(&mut self, session: SessionRef) {
        self.screencopy.sessions.retain(|(s, _)| *s != session);
        self.screencopy.pending.retain(|p| !matches!(p, Pending::Ext(s, _) | Pending::Window(s, _, _) if *s == session));
        // Windows nobody captures are not followed.
        let captured: Vec<WindowId> =
            self.screencopy.sessions.iter().filter_map(|(s, _)| s.source().user_data().get::<WindowId>().copied()).collect();
        self.screencopy.windows.retain(|id, _| captured.contains(id));
    }
}

// ----- wlr-screencopy -----

pub struct WlrGlobal;

/// The output frame (by output name) the client captured last through one manager.
type Seen = Arc<Mutex<HashMap<String, u64>>>;

#[derive(Default)]
pub struct WlrManagerData {
    seen: Seen,
}

pub struct WlrFrameData {
    output: WeakOutput,
    /// The captured area in the output's buffer pixels.
    region: Rectangle<i32, Physical>,
    /// `copy` or `copy_with_damage` was sent; a frame captures once.
    used: Mutex<bool>,
    seen: Seen,
}

impl GlobalDispatch2<ZwlrScreencopyManagerV1, Ri3> for WlrGlobal {
    fn bind(
        &self,
        _state: &mut Ri3,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        data_init.init(resource, WlrManagerData::default());
    }

    fn can_view(&self, client: &Client) -> bool {
        crate::security::may(client, crate::security::Capability::ScreenCapture)
    }
}

impl Dispatch2<ZwlrScreencopyManagerV1, Ri3> for WlrManagerData {
    fn request(
        &self,
        _state: &mut Ri3,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Ri3>,
    ) {
        let (frame, output, logical) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, output, .. } => (frame, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion { frame, output, x, y, width, height, .. } => {
                (frame, output, Some((x, y, width, height)))
            }
            _ => return,
        };
        let output = Output::from_resource(&output);
        let size = output.as_ref().and_then(output_buffer_size);
        let region = match (size, logical, &output) {
            (Some((w, h)), None, _) => Some(Rectangle::from_size((w, h).into())),
            // The region is in the output's logical coordinates.
            (Some((w, h)), Some((x, y, rw, rh)), Some(output)) => {
                let s = output.current_scale().fractional_scale();
                let x0 = ((x as f64 * s).round() as i32).clamp(0, w);
                let y0 = ((y as f64 * s).round() as i32).clamp(0, h);
                let x1 = (((f64::from(x) + f64::from(rw)) * s).round() as i32).clamp(0, w);
                let y1 = (((f64::from(y) + f64::from(rh)) * s).round() as i32).clamp(0, h);
                (x1 > x0 && y1 > y0).then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
            }
            _ => None,
        };
        let data = WlrFrameData {
            output: output.as_ref().map(Output::downgrade).unwrap_or_default(),
            region: region.unwrap_or_default(),
            used: Mutex::new(false),
            seen: self.seen.clone(),
        };
        let frame = data_init.init(frame, data);
        let Some(region) = region else {
            frame.failed();
            return;
        };
        let (w, h) = (region.size.w as u32, region.size.h as u32);
        // One buffer event: version 1 and 2 clients copy as soon as they get it.
        frame.buffer(SHM_FORMATS[0], w, h, w * 4);
        if frame.version() >= 3 {
            frame.buffer_done();
        }
    }
}

impl Dispatch2<ZwlrScreencopyFrameV1, Ri3> for WlrFrameData {
    fn request(
        &self,
        state: &mut Ri3,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Ri3>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        if std::mem::replace(&mut *self.used.lock().unwrap(), true) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::AlreadyUsed, "frame already used");
            return;
        }
        let valid = smithay::wayland::shm::with_buffer_contents(&buffer, |_, _, data| {
            data.width == self.region.size.w && data.height == self.region.size.h && SHM_FORMATS.contains(&data.format)
        });
        if !matches!(valid, Ok(true)) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::InvalidBuffer, "invalid buffer");
            return;
        }
        let shown = self.output.upgrade().map(|o| (o.name(), state.output_frame(&o)));
        let up_to_date = shown.is_some_and(|(name, number)| self.seen.lock().unwrap().get(&name) == Some(&number));
        if with_damage && up_to_date {
            state.screencopy.pending.push(Pending::Wlr(frame.clone(), buffer));
        } else {
            state.wlr_copy(frame, &buffer, with_damage);
        }
    }

    fn destroyed(&self, state: &mut Ri3, _client: smithay::reexports::wayland_server::backend::ClientId, frame: &ZwlrScreencopyFrameV1) {
        state.screencopy.pending.retain(|p| !matches!(p, Pending::Wlr(f, _) if f == frame));
    }
}
