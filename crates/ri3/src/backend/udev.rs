//! ri3 as the session on real hardware: a libseat session (logind or seatd) gives access to the GPUs and input
//! devices of the seat; udev finds GPUs and reports hotplug; each GPU's monitors are driven through DRM/KMS
//! (`DrmOutputManager`/`DrmCompositor`) and rendered with GLES on GBM buffers; continuous frames are paced by vblank; input
//! comes from libinput. Switching VTs pauses and resumes the session.
//!
//! Adapted from smithay's anvil compositor (`anvil/src/udev.rs`, MIT, Copyright (c) 2017 Victor Berger and
//! Victoria Brekenfeld).
//!
//! Frame scheduling, per connector: when something changed (`Ri3::needs_redraw`), an idle connector renders at the last
//! moment at which the frame can still reach its next vblank (see [`super::pace`]), so that what else changes until then
//! is in it too. The frames that answer an isolated action render at once and may flip asynchronously (see
//! [`super::tearing`]), like video and games that keep their own pace. A queued frame waits for its vblank, and the next one for that last
//! moment again; a frame without damage waits one refresh period on a timer instead, so clients that keep committing
//! invisible frames are throttled to the refresh rate; a new layout is drawn without waiting for that. Frame callbacks
//! go out whenever a connector renders.

use std::collections::{HashMap, HashSet};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::Modifier;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::SwapBuffersError;
use smithay::backend::drm::compositor::{CursorUpdateResult, FrameFlags, PrimaryPlaneElement, RenderFrameError};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
};
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::damage::Error as DamageError;
use smithay::backend::renderer::element::utils::select_dmabuf_feedback;
use smithay::backend::renderer::element::{Kind, RenderElementStates, render_elements};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
use smithay::output::{Mode as WlMode, Output, PhysicalProperties};
use smithay::reexports::calloop::channel;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, LoopHandle, RegistrationToken};
use smithay::reexports::drm::control::atomic::AtomicModeReq;
use smithay::reexports::drm::{Device as _, DriverCapability, VblankWaitFlags, VblankWaitTarget};
use smithay::reexports::drm::control::{
    AtomicCommitFlags, Device as _, Event, Mode, ModeFlags, ModeTypeFlags, connector, crtc,
};
use smithay::reexports::input::{self as libinput, DeviceCapability, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{DeviceFd, IsAlive, Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{get_children, with_states};
use smithay_drm_extras::display_info;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use ri3_config::config::{AvailableMode, OutputConfig, select_mode};

use super::cursor::CursorTheme;
use super::pace::{Pace, Timing};
use super::gpu::{BufferHints, GpuRenderer, Gpus};
use super::seat::Seat;
use super::{Backend, CLEAR_COLOR, takeover};
use crate::outputs::{identifier, monitor_identifier};
use crate::render::{OutputElements, Scene};
use crate::frames::frame_time;
use crate::state::Ri3;
use crate::timer::Alarm;

/// Formats for the monitors' framebuffers, in order of preference. 8 bits per channel is what every driver
/// scans out well.
const COLOR_FORMATS: [Fourcc; 2] = [Fourcc::Argb8888, Fourcc::Abgr8888];

/// How long a pause event may take after the first signs of it, see [`Ri3::check_session_soon`].
const SESSION_CHECK_INTERVAL: Duration = Duration::from_millis(500);

type GbmDrmOutputManager =
    DrmOutputManager<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;
type GbmDrmOutput = DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

render_elements! {
    pub UdevElements<R> where R: ImportAll + ImportMem;
    Pointer=MemoryRenderBufferRenderElement<R>,
    PointerSurface=WaylandSurfaceRenderElement<R>,
    Scene=OutputElements<R>,
}

pub struct Udev {
    dh: DisplayHandle,
    loop_handle: LoopHandle<'static, Ri3>,
    pub gpus: Gpus,
    devices: HashMap<DrmNode, Device>,
    /// GPUs present at startup, opened by [`Ri3::start_udev`].
    initial_devices: Vec<(u64, PathBuf)>,
    /// Connected monitors in the order they appeared (enabled or not).
    outputs: Vec<Output>,
    keyboards: Vec<libinput::Device>,
    /// Every input device, to apply `input` settings again on reload.
    input_devices: Vec<libinput::Device>,
    /// [`Ri3::check_session`] is scheduled.
    session_check: bool,
    /// Input devices (`event4`) that went away since the last check.
    removed_inputs: Vec<String>,
    /// What the user did while the windows are not back yet after a restart.
    pub held_input: Vec<InputEvent<LibinputInputBackend>>,
    /// The session is active as far as ri3 was told, but another VT has the GPU.
    interrupted: bool,
    /// Monitors that go on from the previous ri3 keep its last picture until [`Ri3::show_first_picture`].
    pub keep_pictures: bool,
    pub cursor_status: CursorImageStatus,
    cursor_theme: CursorTheme,
    planes: PlaneUse,
    /// Draw frames as late as possible. `RI3_LATE_FRAMES=0` turns that off, for finding out whether it makes pictures
    /// stutter.
    late_frames: bool,
    /// Connectors that rendered since decoration buffers were last cleaned up (see [`Scene::finish_frame`]).
    rendered_since_cleanup: HashSet<OutputId>,
    /// What the monitors were sent, for `ri3-msg -t frames`.
    pub counts: super::counts::Counts,
    /// Without it until the input devices are open (see [`Ri3::start_input`]).
    libinput: Option<Libinput>,
    /// The input devices are being opened.
    opening_input: bool,
    /// Another VT took the seat while they were.
    paused_while_opening: bool,
    /// Last, so the devices are closed before the seat is given up.
    session: Seat,
}

/// A GPU with display connectors.
struct Device {
    drm: GbmDrmOutputManager,
    scanner: DrmScanner,
    /// The node rendering for this device's monitors; `None` for display-only devices, which get their frames
    /// from the primary GPU.
    render_node: Option<DrmNode>,
    token: RegistrationToken,
    connectors: HashMap<crtc::Handle, Connector>,
    /// What the monitors did before ri3 has not been looked at yet, see [`Ri3::take_over`].
    untouched: bool,
    /// The kernel can flip this device's monitors without waiting for vblank (see [`super::tearing`]).
    async_flip: bool,
    /// The kernel's notices of finished flips wake ri3 (the notifier is in the event loop). Not while every queued
    /// frame is one nobody waits for (`Connector::unwatched`): ri3 reads those when it wakes up anyway.
    watching: bool,
    /// The kernel tells the time of a flip by its monotonic clock.
    monotonic: bool,
}

/// A connected monitor.
struct Connector {
    info: connector::Info,
    output: Output,
    /// The `wl_output` global, while the monitor is enabled.
    global: Option<GlobalId>,
    /// What drives the monitor, while it is enabled.
    surface: Option<GbmDrmOutput>,
    /// The monitor is enabled, but still shows what the previous ri3 drew. The mode to go on with.
    kept: Option<Mode>,
    hints: Option<BufferHints>,
    frame: frame_schedule::FrameSchedule,
    /// Deferred frame callbacks after a no-damage render, so invisible commits throttle to the refresh rate without
    /// blocking real redraws on this monitor.
    no_damage_callbacks: Option<Alarm>,
    pace: Pace,
    changes: super::tearing::Changes,
    asynchronous: bool,
    /// Something in the scene changed since the last frame (requires full scene composition).
    redraw: bool,
    /// Only the pointer moved on this monitor since the last frame (eligible for hardware cursor fast path).
    cursor_redraw: bool,
    /// The cursor image changed since the last frame.
    cursor_image_dirty: bool,
    /// The last full frame had the cursor on the hardware cursor plane.
    cursor_on_plane: bool,
    /// The last full frame rendered the cursor into the primary plane (software cursor);
    /// cannot take the cursor-plane fast path until a full frame removes it.
    cursor_on_primary: bool,
    /// The currently queued frame only updated the hardware cursor plane (no scene changes).
    cursor_only_frame: bool,
    /// A new layout is to be drawn: its frame does not wait for windows' answers.
    layout: bool,
    /// What a window told something by a change drew in answer is to be drawn (see [`super::tearing`]).
    answer: bool,
    /// Turned off through output power management: not drawn until it is turned on again.
    powered_off: bool,
    /// Clients waiting to hear when the queued frame reaches the screen (`presentation-time`).
    feedback: Option<smithay::desktop::utils::OutputPresentationFeedback>,
    /// The queued frame was drawn with the session locked: once it is on screen, this monitor is locked.
    locked_frame: bool,
    /// The CRTC's index, by which the kernel tells when it had its last vblank.
    pipe: Option<u32>,
    /// The queued frame went to a quiet monitor, and nobody waits to hear when it is there (a bar's clock): its flip
    /// does not wake ri3, which reads it the next time it wakes up for something else. When it was queued.
    unwatched: Option<Duration>,
}

impl Connector {
    fn needs_redraw(&self) -> bool {
        self.redraw || self.cursor_redraw || self.cursor_image_dirty
    }
}

mod frame_schedule {
    use std::time::Instant;

    use smithay::reexports::calloop::LoopHandle;

    use super::{OutputId, Wait};
    use crate::state::Ri3;
    use crate::timer::Alarm;

    #[derive(Debug)]
    enum State {
        Idle,
        /// A frame is queued; the next one can render after its vblank.
        Queued,
        /// The next frame is rendered when `timer` fires.
        Waiting(Wait),
    }

    /// Frame state coupled with its wake-up alarm so `Waiting` can only be entered when the alarm is armed.
    pub(super) struct FrameSchedule {
        state: State,
        timer: Option<Alarm>,
    }

    impl FrameSchedule {
        pub(super) fn new(handle: &LoopHandle<'static, Ri3>, id: OutputId) -> FrameSchedule {
            FrameSchedule { state: State::Idle, timer: Alarm::new(handle, move |state| state.on_wait_done(id)) }
        }

        pub(super) fn is_idle(&self) -> bool {
            matches!(self.state, State::Idle)
        }

        pub(super) fn is_queued(&self) -> bool {
            matches!(self.state, State::Queued)
        }

        /// What the next frame waits for, if it waits.
        pub(super) fn waiting(&self) -> Option<Wait> {
            match self.state {
                State::Waiting(wait) => Some(wait),
                _ => None,
            }
        }

        pub(super) fn set_idle(&mut self, handle: &LoopHandle<'static, Ri3>) {
            if let Some(timer) = &self.timer {
                timer.cancel(handle);
            }
            self.state = State::Idle;
        }

        pub(super) fn set_queued(&mut self, handle: &LoopHandle<'static, Ri3>) {
            if let Some(timer) = &self.timer {
                timer.cancel(handle);
            }
            self.state = State::Queued;
        }

        /// Arms the alarm for `due` and enters `Waiting(wait)`. Leaves the schedule `Idle` if the alarm could not
        /// be armed, so a monitor is never left waiting for a timer that will not fire.
        pub(super) fn wait(&mut self, handle: &LoopHandle<'static, Ri3>, due: Instant, wait: Wait) -> bool {
            if let Some(timer) = &self.timer
                && timer.set(handle, due)
            {
                self.state = State::Waiting(wait);
                return true;
            }
            self.state = State::Idle;
            false
        }

        pub(super) fn take_wait(&mut self) -> Option<Wait> {
            match self.state {
                State::Waiting(wait) => {
                    self.state = State::Idle;
                    Some(wait)
                }
                _ => None,
            }
        }

        pub(super) fn remove(self, handle: &LoopHandle<'static, Ri3>) {
            if let Some(timer) = self.timer {
                timer.remove(handle);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// The last frame failed to render or queue; about one refresh period passes before retrying.
    Retry,
    /// There is time until the next vblank, in which more may change.
    Pace,
    /// The frame answers an action and may be shown at once, but more windows still have to draw their answer to it,
    /// which it waits for (see `Layouts::answers_owed`).
    Answers,
}

/// What may be shown by the display controller itself instead of being drawn into the monitor's framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaneUse {
    /// Nothing, not even the pointer.
    None,
    /// The pointer, and a window covering the whole monitor.
    Default,
    /// Also other windows, on overlay planes. Saves power for videos, but drivers are known to drop frames when
    /// such planes come and go, so (like in most compositors) it has to be asked for.
    Overlays,
}

impl PlaneUse {
    /// `RI3_PLANES=none|default|overlays`, for telling ri3's problems from the driver's.
    fn from_env() -> PlaneUse {
        match std::env::var("RI3_PLANES").as_deref() {
            Err(_) | Ok("default" | "") => PlaneUse::Default,
            Ok("none") => PlaneUse::None,
            Ok("overlays") => PlaneUse::Overlays,
            Ok(other) => {
                tracing::warn!("RI3_PLANES={other} is not one of none, default and overlays");
                PlaneUse::Default
            }
        }
    }

    fn frame_flags(self) -> FrameFlags {
        // `ANY`: windows rarely choose exactly the format and layout in memory ri3 draws in. The kernel checks
        // every such change first.
        let default = FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
        match self {
            PlaneUse::None => FrameFlags::empty(),
            PlaneUse::Default => default,
            PlaneUse::Overlays => default | FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT,
        }
    }
}

/// What monitors show while their setup changes.
type Pictures<'a> = DrmOutputRenderElements<GpuRenderer<'a>, UdevElements<GpuRenderer<'a>>>;

/// A monitor's first picture.
struct Picture<'a, 'b> {
    scene: &'a mut Scene<'b>,
    geometry: Rectangle<i32, Logical>,
    pointer: Point<f64, Logical>,
}

/// Identifies the connector behind an `Output`, stored in its user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct OutputId {
    node: DrmNode,
    crtc: crtc::Handle,
}

enum RenderOutcome {
    Skipped,
    /// How each surface got on screen: drawn by ri3, or scanned out directly.
    Queued { states: RenderElementStates },
    /// Presented by updating only the hardware cursor plane (zero scene/GLES work).
    CursorOnlyQueued,
    NoDamage,
    /// Cursor-only fast path found no pixel change; no client frame callbacks needed.
    CursorNoDamage,
    Failed,
}

type BoxError = Box<dyn std::error::Error>;

impl Udev {
    /// Whether any output has already queued a frame answering `action`.
    pub fn is_answering_action(&self, action: Duration) -> bool {
        self.devices.values().any(|d| d.connectors.values().any(|c| c.changes.is_answering(action)))
    }

    /// Opens the seat session and starts listening to udev, libinput and session events. GPUs are opened by
    /// [`Ri3::start_udev`] once the compositor state exists.
    /// `keeper`: where `ri3-session` gives access to the seat.
    pub fn new(
        dh: &DisplayHandle,
        loop_handle: &LoopHandle<'static, Ri3>,
        keeper: Option<OwnedFd>,
    ) -> Result<Udev, BoxError> {
        let (session, session_events) = Seat::take(keeper)?;
        let seat = session.seat();
        let primary_gpu = find_primary_gpu(&seat)?;
        tracing::info!(%seat, gpu = %primary_gpu, "starting on real hardware");

        let gpus = Gpus::new(primary_gpu)?;
        let udev = UdevBackend::new(&seat).map_err(|err| format!("could not talk to udev: {err}"))?;
        let initial_devices = udev.device_list().map(|(id, path)| (id, path.to_path_buf())).collect();

        // Opening devices the previous ri3 just closed takes a while, so it is done first. Those ri3-session kept are
        // opened in `Ri3::start_input`.
        let libinput = match session.kept() {
            Some(_) => None,
            None => {
                let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<Seat>>(session.clone().into());
                libinput.udev_assign_seat(&seat).map_err(|()| format!("libinput could not use seat {seat}"))?;
                watch_input(loop_handle, &libinput)?;
                Some(libinput)
            }
        };
        session_events.listen(loop_handle)?;
        loop_handle
            .insert_source(udev, |event, _, state| {
                let _step = crate::stall::step("a device came or went");
                state.handle_udev_event(event)
            })
            .map_err(|e| e.error)?;

        Ok(Udev {
            dh: dh.clone(),
            loop_handle: loop_handle.clone(),
            session,
            libinput,
            opening_input: false,
            paused_while_opening: false,
            gpus,
            devices: HashMap::new(),
            initial_devices,
            outputs: Vec::new(),
            keyboards: Vec::new(),
            input_devices: Vec::new(),
            session_check: false,
            removed_inputs: Vec::new(),
            held_input: Vec::new(),
            interrupted: false,
            keep_pictures: false,
            cursor_status: CursorImageStatus::default_named(),
            cursor_theme: CursorTheme::load(),
            planes: PlaneUse::from_env(),
            late_frames: std::env::var("RI3_LATE_FRAMES").as_deref() != Ok("0"),
            rendered_since_cleanup: HashSet::new(),
            counts: Default::default(),
        })
    }

    /// The input devices are being opened (see [`Ri3::start_input`]).
    pub fn opening_input(&self) -> bool {
        self.opening_input
    }

    pub fn input_devices(&self) -> Vec<libinput::Device> {
        self.input_devices.clone()
    }

    /// Connected monitors, enabled or not, in the order they appeared.
    pub fn outputs(&self) -> Vec<Output> {
        self.outputs.clone()
    }

    pub fn seat(&self) -> &Seat {
        &self.session
    }

    pub fn is_active(&self) -> bool {
        self.session.is_active()
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Err(err) = self.session.change_vt(vt) {
            tracing::warn!(vt, ?err, "could not switch VT");
        }
    }

    pub fn update_leds(&mut self, leds: LedState) {
        for keyboard in &mut self.keyboards {
            keyboard.led_update(leds.into());
        }
    }

    /// Turns the monitor behind `output` on with the configured mode, or off. Returns whether it is on.
    pub fn apply_output_config(&mut self, output: &Output, config: &OutputConfig) -> bool {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return false };
        // A flip that was not watched is read as before such a change.
        self.watch_flips(id.node);
        let (primary_gpu, keep_pictures) = (self.gpus.primary, self.keep_pictures);
        let Some(device) = self.devices.get_mut(&id.node) else { return false };
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return false };
        let name = output.name();

        if config.enabled == Some(false) {
            if let Some(global) = conn.global.take() {
                super::remove_global_later(&self.dh, &self.loop_handle, global);
            }
            conn.frame.set_idle(&self.loop_handle);
            if let Some(alarm) = &conn.no_damage_callbacks {
                alarm.cancel(&self.loop_handle);
            }
            conn.kept = None;
            if conn.surface.take().is_some() {
                tracing::info!(output = %name, "disabled");
                self.restore_modifiers(id.node);
            }
            return false;
        }

        let Some(drm_mode) = configured_mode(&conn.info, config) else {
            tracing::warn!(output = %name, "the monitor reports no usable modes, leaving it off");
            return false;
        };
        let wl_mode = WlMode::from(drm_mode);
        if let Some(wanted) = &config.mode
            && (wl_mode.size.w, wl_mode.size.h) != (wanted.width, wanted.height)
        {
            let custom = if wanted.custom { " (custom modes are not supported yet)" } else { "" };
            tracing::warn!(output = %name, %wanted, "mode not available{custom}, using the preferred one");
        }
        if conn.kept.is_some() && keep_pictures {
            output.change_current_state(Some(wl_mode), None, None, None);
            conn.kept = Some(drm_mode);
            conn.global.get_or_insert_with(|| output.create_global::<Ri3>(&self.dh));
            return true;
        }
        match conn.surface.as_mut() {
            Some(surface) => {
                if output.current_mode() != Some(wl_mode) {
                    let mut renderer = match self.gpus.renderer(device.render_node.unwrap_or(primary_gpu)) {
                        Ok(renderer) => renderer,
                        Err(err) => {
                            tracing::error!(output = %name, %err, "no renderer for this monitor");
                            return false;
                        }
                    };
                    match surface.use_mode(drm_mode, &mut renderer, &Pictures::default()) {
                        Ok(()) => {
                            tracing::info!(output = %name, mode = ?drm_mode, "mode changed");
                            output.change_current_state(Some(wl_mode), None, None, None);
                            conn.redraw = true;
                            conn.cursor_on_plane = false;
                            conn.cursor_on_primary = false;
                            conn.pace = Pace::default();
                        }
                        Err(err) => tracing::error!(output = %name, mode = ?drm_mode, ?err, "could not change mode"),
                    }
                }
                true
            }
            // Plugged in while the monitors are off: it is set up when they are turned on.
            None if conn.powered_off => {
                output.change_current_state(Some(wl_mode), None, None, None);
                conn.global.get_or_insert_with(|| output.create_global::<Ri3>(&self.dh));
                true
            }
            None => {
                output.change_current_state(Some(wl_mode), None, None, None);
                self.light_up(id, drm_mode, None)
            }
        }
    }

    /// Sets up the display controller for a monitor. `picture` is what it shows first, black without one. Where the
    /// monitor runs in this mode already, only the picture changes.
    fn light_up(&mut self, id: OutputId, mode: Mode, picture: Option<Picture<'_, '_>>) -> bool {
        self.watch_flips(id.node);
        let Udev { devices, gpus, cursor_status, cursor_theme, planes: plane_use, dh, .. } = self;
        let Some(device) = devices.get_mut(&id.node) else { return false };
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return false };
        conn.kept = None;
        let output = conn.output.clone();
        let name = output.name();
        let render_node = device.render_node.unwrap_or(gpus.primary);
        let mut renderer = match gpus.renderer(render_node) {
            Ok(renderer) => renderer,
            Err(err) => {
                tracing::error!(output = %name, %err, "no renderer for this monitor");
                return false;
            }
        };
        let mut pictures = Pictures::default();
        if let Some(Picture { scene, geometry, pointer }) = picture {
            let mut elements = pointer_elements(&mut renderer, &output, geometry, pointer, cursor_status, cursor_theme);
            elements.extend(scene.output_elements(&mut renderer, &output).into_iter().map(UdevElements::Scene));
            pictures.add_output(&id.crtc, CLEAR_COLOR.into(), elements);
        }
        let drm = device.drm.device();
        let mut planes = match drm.planes(&id.crtc) {
            Ok(planes) => planes,
            Err(err) => {
                tracing::error!(output = %name, ?err, "could not query planes");
                return false;
            }
        };
        // Overlay planes are known to break on nvidia (anvil does the same).
        let nvidia = drm.get_driver().is_ok_and(|driver| {
            driver.name().to_string_lossy().to_lowercase().contains("nvidia")
                || driver.description().to_string_lossy().to_lowercase().contains("nvidia")
        });
        let overlays = *plane_use == PlaneUse::Overlays && !nvidia;
        if !overlays {
            planes.overlay.clear();
        }
        let connectors = [conn.info.handle()];
        let result =
            device.drm.lock().initialize_output(id.crtc, mode, &connectors, &output, Some(planes), &mut renderer, &pictures);
        match result {
            Ok(surface) => {
                tracing::info!(output = %name, ?mode, "enabled");
                drop((pictures, renderer));
                conn.hints = surface
                    .with_compositor(|c| gpus.buffer_hints(render_node, id.node, c.surface(), overlays))
                    .inspect_err(|err| tracing::warn!(output = %name, err, "no direct scanout"))
                    .ok();
                conn.surface = Some(surface);
                conn.global.get_or_insert_with(|| output.create_global::<Ri3>(dh));
                conn.frame.set_idle(&self.loop_handle);
                conn.redraw = true;
                conn.cursor_on_plane = false;
                conn.cursor_on_primary = false;
                conn.cursor_only_frame = false;
                conn.pace = Pace::default();
                true
            }
            Err(err) => {
                tracing::error!(output = %name, ?mode, ?err, "could not light up the monitor");
                false
            }
        }
    }

    /// Whether the primary GPU draws all windows. A GPU that renders for its own monitors draws their first picture
    /// after a restart itself ([`Ri3::show_first_picture`]), from the clients' buffers.
    pub fn primary_draws_all(&self) -> bool {
        self.devices.values().all(|d| d.render_node.is_none_or(|node| node == self.gpus.primary))
    }

    /// Whether a monitor still shows the previous ri3's last picture.
    pub fn keeps_a_picture(&self) -> bool {
        self.devices.values().flat_map(|d| d.connectors.values()).any(|c| c.kept.is_some())
    }

    /// Ends the use of the GPUs so that the monitors go on showing the last picture, for the next ri3.
    pub fn leave_pictures(&mut self) {
        for device in self.devices.values_mut() {
            device.drm.pause();
            takeover::leave_picture(device.drm.device());
        }
    }

    /// Whether `output` is on an active VT, has a DRM surface and is powered on, so damaging it will draw a frame.
    pub fn output_will_render(&self, output: &Output) -> bool {
        if !self.is_active() {
            return false;
        }
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return false };
        self.devices
            .get(&id.node)
            .and_then(|d| d.connectors.get(&id.crtc))
            .is_some_and(|c| c.surface.is_some() && !c.powered_off)
    }

    /// DPMS: an output that is off keeps its mode and place, but its CRTC is disabled until it draws again.
    /// Returns whether the output still has to be set up, by [`Ri3::configure_outputs`].
    pub fn set_output_power(&mut self, output: &Output, on: bool) -> bool {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return false };
        self.watch_flips(id.node);
        let active = self.session.is_active();
        let loop_handle = self.loop_handle.clone();
        let Some(conn) = self.connector(id) else { return false };
        conn.powered_off = !on;
        let Some(surface) = conn.surface.as_mut() else { return on };
        if !active {
            return false; // Resuming starts with every monitor off and draws on those that should be on.
        }
        if on {
            // The next frame is drawn in full and turns the CRTC back on.
            surface.reset_buffers();
            conn.redraw = true;
            conn.cursor_on_plane = false;
            conn.cursor_on_primary = false;
        } else if let Err(err) = surface.with_compositor(|c| c.clear()) {
            tracing::warn!(output = %output.name(), ?err, "could not turn the monitor off");
        }
        conn.frame.set_idle(&loop_handle);
        if let Some(alarm) = &conn.no_damage_callbacks {
            alarm.cancel(&loop_handle);
        }
        false
    }

    /// How many entries each of the monitor's gamma ramps has; 0 if it has none.
    pub fn gamma_size(&self, output: &Output) -> u32 {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return 0 };
        let Some(device) = self.devices.get(&id.node) else { return 0 };
        device.drm.device().get_crtc(id.crtc).map_or(0, |info| info.gamma_length())
    }

    /// Puts gamma ramps on the monitor (red, green, blue one after another), or linear ones. Linear ones only if it
    /// does not have those: every change is a commit to the display controller, which may wait for the next vblank.
    pub fn set_gamma(&mut self, output: &Output, ramps: Option<&[u16]>) -> bool {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return false };
        let Some(device) = self.devices.get(&id.node) else { return false };
        let drm = device.drm.device();
        let size = drm.get_crtc(id.crtc).map_or(0, |info| info.gamma_length()) as usize;
        if size == 0 {
            return false;
        }
        let linear: Vec<u16>;
        let ramps = match ramps {
            Some(ramps) if ramps.len() == size * 3 => ramps,
            Some(_) => return false,
            None => {
                let linear_ramp = (0..size).map(|i| (i * 0xffff / (size - 1).max(1)) as u16);
                linear = linear_ramp.clone().chain(linear_ramp.clone()).chain(linear_ramp).collect();
                let mut current = vec![0u16; size * 3];
                let (r, rest) = current.split_at_mut(size);
                let (g, b) = rest.split_at_mut(size);
                let read = drm.get_gamma(id.crtc, r, g, b).is_ok();
                // Also the kernel's own linear ramps, which are a little darker at the top (`i << 8`).
                if read && current.iter().zip(&linear).all(|(a, b)| a.abs_diff(*b) <= 256) {
                    return true;
                }
                &linear
            }
        };
        let (r, rest) = ramps.split_at(size);
        let (g, b) = rest.split_at(size);
        match drm.set_gamma(id.crtc, r, g, b) {
            Ok(()) => true,
            // Another VT has the monitors, or the previous ri3 still does: they get the ramps when they are ri3's.
            Err(_) if !self.session.is_active() || !is_master(drm) => true,
            Err(err) => {
                tracing::warn!(output = %output.name(), %err, "could not set the gamma ramps");
                false
            }
        }
    }

    /// Whether any monitor is lit, or turned off on purpose.
    pub fn any_works(&self) -> bool {
        let mut connectors = self.devices.values().flat_map(|d| d.connectors.values());
        connectors.any(|c| c.surface.is_some() || c.kept.is_some() || c.powered_off)
    }

    /// After a monitor is gone: the others may have had to do with simpler framebuffers to fit it into the memory
    /// bandwidth, and can have better ones again.
    fn restore_modifiers(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get_mut(&node) else { return };
        // It draws on all of them, which would turn on those that are off.
        if !device.drm.device().is_active() || device.connectors.values().any(|c| c.powered_off) {
            return;
        }
        let Ok(mut renderer) = self.gpus.renderer(device.render_node.unwrap_or(self.gpus.primary)) else { return };
        if let Err(err) = device.drm.lock().try_to_restore_modifiers(&mut renderer, &Pictures::default()) {
            tracing::warn!(%node, ?err, "could not restore the framebuffer formats");
        }
    }

    fn connector(&mut self, id: OutputId) -> Option<&mut Connector> {
        self.devices.get_mut(&id.node)?.connectors.get_mut(&id.crtc)
    }

    /// Every flip of `node`'s monitors wakes ri3 again once it is done, also those queued without being watched.
    fn watch_flips(&mut self, node: DrmNode) {
        let Some(device) = self.devices.get_mut(&node) else { return };
        for conn in device.connectors.values_mut() {
            conn.unwatched = None;
        }
        if !device.watching {
            device.watching = true;
            if let Err(err) = self.loop_handle.enable(&device.token) {
                tracing::warn!(%node, ?err, "could not watch the monitors' flips");
            }
        }
    }

    /// A frame was queued for `id`; `unawaited`: nobody waits to hear when it is on the monitor. Then, if the monitor
    /// was quiet, its flip need not wake ri3 (a change of the bar's clock costs one wakeup less): the next time ri3
    /// wakes up, [`Ri3::read_unwatched_flips`] reads it, before anything looks at whether the monitor can take a frame.
    /// Where frames follow each other, the next one would need it soon anyway. [`Udev::settle_flip_watching`] decides.
    fn flip_queued(&mut self, id: OutputId, unawaited: bool) {
        let Some(conn) = self.connector(id) else { return };
        let now = frame_time();
        let quiet = unawaited && !conn.asynchronous && conn.pace.quiet(now, timing(conn));
        conn.unwatched = quiet.then_some(now);
    }

    /// Watches a GPU's flips where a queued frame needs its flip to wake ri3, and stops where every queued frame is
    /// one that does not. Only after the event loop's sources were dispatched: calloop cannot register a source again
    /// from its own callback, which is where a flip can make the next frame be queued.
    fn settle_flip_watching(&mut self) {
        let mut watch = Vec::new();
        for (&node, device) in &mut self.devices {
            let mut queued = device.connectors.values().filter(|c| c.frame.is_queued()).peekable();
            if queued.peek().is_none() {
                continue;
            }
            if queued.any(|c| c.unwatched.is_none()) {
                watch.push(node);
            } else if device.watching {
                device.watching = false;
                if let Err(err) = self.loop_handle.disable(&device.token) {
                    tracing::warn!(%node, ?err, "could not stop watching the monitors' flips");
                    watch.push(node);
                }
            }
        }
        for node in watch {
            self.watch_flips(node);
        }
    }

    /// Fast path: updates only the DRM cursor plane without building the scene or touching GLES.
    /// Returns `None` when a full `render` is required.
    fn try_render_cursor_only(
        &mut self,
        id: OutputId,
        geometry: Rectangle<i32, Logical>,
        pointer: Point<f64, Logical>,
    ) -> Option<RenderOutcome> {
        if !self.session.is_active() || self.interrupted || self.planes == PlaneUse::None {
            return None;
        }
        let Udev { devices, gpus, cursor_status, cursor_theme, planes, loop_handle, counts, .. } = self;
        let device = devices.get_mut(&id.node)?;
        let render_node = device.render_node.unwrap_or(gpus.primary);
        let conn = device.connectors.get_mut(&id.crtc)?;
        let surface = conn.surface.as_mut()?;
        if conn.powered_off || !conn.frame.is_idle() {
            return Some(RenderOutcome::Skipped);
        }
        if conn.redraw || conn.cursor_on_primary {
            return None;
        }
        let output = conn.output.clone();

        // Case 1: only pointer position changed on an already-active cursor plane — zero renderer/GLES work.
        let update = if !conn.cursor_image_dirty && conn.cursor_on_plane {
            let loc = pointer_physical_location(&output, geometry, pointer, cursor_status, cursor_theme)?;
            surface.with_compositor(|c| c.try_reposition_cursor(loc))
        } else {
            // Case 2: cursor image changed (or cursor re-entering output) — update cursor plane only.
            let mut renderer = gpus.renderer_for(render_node, surface.format()).ok()?;
            let elems = pointer_elements(&mut renderer, &output, geometry, pointer, cursor_status, cursor_theme);
            if elems.is_empty() {
                if !conn.cursor_on_plane {
                    conn.cursor_redraw = false;
                    conn.cursor_image_dirty = false;
                    return Some(RenderOutcome::CursorNoDamage);
                }
                return None; // Cursor left output or hid; full frame disables the cursor plane.
            }
            if elems.len() != 1 {
                return None;
            }
            surface.with_compositor(|c| c.try_update_cursor(&mut renderer, &elems[0], planes.frame_flags()))
        };

        match update {
            Ok(CursorUpdateResult::Unchanged) => {
                conn.cursor_redraw = false;
                conn.cursor_image_dirty = false;
                Some(RenderOutcome::CursorNoDamage)
            }
            Ok(CursorUpdateResult::Fallback) => None,
            Ok(CursorUpdateResult::Updated) => {
                let mut reset = false;
                let outcome = match surface.with_compositor(|c| c.queue_frame(())) {
                    Ok(()) => {
                        conn.asynchronous = false;
                        conn.frame.set_queued(loop_handle);
                        conn.cursor_redraw = false;
                        conn.cursor_image_dirty = false;
                        conn.cursor_on_plane = true;
                        conn.cursor_only_frame = true;
                        counts.sent(&output.name(), super::counts::Planes::pointer_only(), false);
                        RenderOutcome::CursorOnlyQueued
                    }
                    Err(err) => {
                        let err = SwapBuffersError::from(err);
                        reset = test_failed(&err);
                        if not_permitted(&err) {
                            tracing::debug!(output = %output.name(), "another VT took over during cursor frame");
                        } else {
                            tracing::warn!(output = %output.name(), ?err, "could not queue cursor frame");
                        }
                        conn.redraw = true;
                        RenderOutcome::Failed
                    }
                };
                if reset {
                    tracing::warn!(%id.node, "resetting the display state");
                    if let Err(err) = device.drm.device_mut().reset_state() {
                        tracing::error!(?err, "could not reset the display state");
                    }
                    for conn in device.connectors.values_mut() {
                        conn.redraw = true;
                        conn.cursor_on_plane = false;
                        conn.cursor_on_primary = false;
                    }
                }
                Some(outcome)
            }
            Err(_) => None,
        }
    }

    /// Renders and queues one frame for a connector, if it is idle.
    fn render(
        &mut self,
        scene: &mut Scene,
        id: OutputId,
        geometry: Rectangle<i32, Logical>,
        pointer: Point<f64, Logical>,
        (action, answer): (Option<Duration>, bool),
        tears: Option<smithay::backend::renderer::element::Id>,
    ) -> RenderOutcome {
        if !self.session.is_active() || self.interrupted {
            return RenderOutcome::Skipped;
        }
        let Udev { devices, gpus, cursor_status, cursor_theme, planes, counts, .. } = self;
        let Some(device) = devices.get_mut(&id.node) else { return RenderOutcome::Skipped };
        let render_node = device.render_node.unwrap_or(gpus.primary);
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return RenderOutcome::Skipped };
        let Some(surface) = conn.surface.as_mut() else { return RenderOutcome::Skipped };
        if conn.powered_off {
            return RenderOutcome::Skipped;
        }
        if !conn.frame.is_idle() {
            conn.redraw = true;
            return RenderOutcome::Skipped;
        }
        conn.redraw = false;
        conn.cursor_redraw = false;
        conn.cursor_image_dirty = false;

        let mut renderer = match gpus.renderer_for(render_node, surface.format()) {
            Ok(renderer) => renderer,
            Err(err) => {
                tracing::error!(output = %conn.output.name(), %err, "no renderer");
                conn.redraw = true;
                return RenderOutcome::Failed;
            }
        };

        let output = conn.output.clone();
        let mut elements = pointer_elements(&mut renderer, &output, geometry, pointer, cursor_status, cursor_theme);
        let had_pointer = !elements.is_empty();
        elements.extend(scene.output_elements(&mut renderer, &output).into_iter().map(UdevElements::Scene));

        let mut reset = false;
        let started = Instant::now();
        let rendered = surface.render_frame(&mut renderer, &elements, CLEAR_COLOR, planes.frame_flags());
        let drawn = counts.rendered(&output.name(), rendered.as_ref().ok().filter(|r| !r.is_empty), started.elapsed());
        let outcome = match rendered {
            Ok(result) if !result.is_empty => {
                let cursor_on_plane = result.cursor_element.is_some();
                conn.cursor_on_plane = cursor_on_plane;
                conn.cursor_on_primary = had_pointer && !cursor_on_plane;
                // Where the kernel cannot wait for the GPU to finish the picture, ri3 has to.
                if result.needs_sync()
                    && let PrimaryPlaneElement::Swapchain(element) = &result.primary_element
                    && let Err(err) = element.sync.wait()
                {
                    tracing::debug!(?err, "could not wait for the GPU");
                }
                // A fullscreen window that asked to tear, and whose own buffer is the picture (`tearing-control`).
                let picture = match &result.primary_element {
                    PrimaryPlaneElement::Element(e) => Some(smithay::backend::renderer::element::Element::id(*e)),
                    PrimaryPlaneElement::Swapchain(_) => None,
                };
                let window_tears = picture.is_some_and(|id| Some(id) == tears.as_ref());
                let isolated = conn.changes.isolated(action, frame_time(), answer);
                let allow = isolated || window_tears;
                match surface.with_compositor(|c| c.queue_frame_with_tearing((), allow)) {
                    Ok(asynchronous) => {
                        counts.sent(&output.name(), drawn, asynchronous);
                        conn.asynchronous = asynchronous;
                        // Where the driver flipped in step with vblank after all, the answer goes on in step too.
                        conn.changes.queued(frame_time(), action.filter(|_| isolated && asynchronous));
                        if isolated {
                            tracing::debug!(target: "ri3::frames", output = output.name(), asynchronous, "isolated change");
                        }
                        if window_tears {
                            tracing::debug!(target: "ri3::frames", output = output.name(), asynchronous, "a window that asked to tear");
                        }
                        RenderOutcome::Queued { states: result.states }
                    }
                    Err(err) => {
                        let err = SwapBuffersError::from(err);
                        reset = test_failed(&err);
                        if not_permitted(&err) {
                            tracing::debug!(output = %output.name(), "another VT took over during this frame");
                        } else {
                            tracing::warn!(output = %output.name(), ?err, "could not queue the frame");
                        }
                        RenderOutcome::Failed
                    }
                }
            }
            Ok(result) => {
                let cursor_on_plane = result.cursor_element.is_some();
                conn.cursor_on_plane = cursor_on_plane;
                conn.cursor_on_primary = had_pointer && !cursor_on_plane;
                RenderOutcome::NoDamage
            }
            Err(err) => {
                let err = match err {
                    RenderFrameError::PrepareFrame(err) => Some(SwapBuffersError::from(err)),
                    RenderFrameError::RenderFrame(DamageError::Rendering(err)) => Some(SwapBuffersError::from(err)),
                    _ => None,
                };
                reset = err.as_ref().is_some_and(test_failed);
                if err.as_ref().is_some_and(not_permitted) {
                    tracing::debug!(output = %output.name(), "another VT took over while drawing this frame");
                } else {
                    tracing::warn!(output = %output.name(), ?err, "rendering failed");
                }
                RenderOutcome::Failed
            }
        };
        match &outcome {
            RenderOutcome::Queued { .. } => {
                conn.frame.set_queued(&self.loop_handle);
                conn.cursor_only_frame = false;
            }
            // Try again after the throttle period, damage or not.
            RenderOutcome::Failed => conn.redraw = true,
            _ => {}
        }
        if reset {
            // Typically after a VT switch, when another DRM master left the CRTCs in a state the compositor did
            // not expect: start over from a known state, which turns off every monitor of the device until they
            // draw again.
            tracing::warn!(%id.node, "resetting the display state");
            if let Err(err) = device.drm.device_mut().reset_state() {
                tracing::error!(?err, "could not reset the display state");
            }
            for conn in device.connectors.values_mut() {
                conn.redraw = true;
                conn.cursor_on_plane = false;
                conn.cursor_on_primary = false;
                conn.cursor_only_frame = false;
            }
        }
        outcome
    }
}

impl Drop for Udev {
    /// Lets go of the monitors without touching them: the kernel shows the console again once the GPUs are closed.
    /// smithay would try to restore what it found, which the kernel refuses (it includes read-only properties).
    fn drop(&mut self) {
        for device in self.devices.values_mut() {
            device.drm.pause();
        }
    }
}

/// Whether the kernel lets ri3 control the GPU's monitors. That ends the moment another VT becomes active, before
/// libseat tells.
fn is_master(drm: &DrmDevice) -> bool {
    let nothing = drm.atomic_commit(AtomicCommitFlags::TEST_ONLY, AtomicModeReq::new());
    nothing.map_err(|err| err.kind()) != Err(std::io::ErrorKind::PermissionDenied)
}

/// A monitor's size, make, model and serial number.
fn physical_properties(drm: &DrmDevice, info: &connector::Info) -> PhysicalProperties {
    let display = display_info::for_connector(drm, info.handle());
    let field = |value: Option<String>| value.filter(|v| !v.is_empty()).unwrap_or_else(|| "Unknown".into());
    let (width, height) = info.size().unwrap_or((0, 0));
    PhysicalProperties {
        size: (width as i32, height as i32).into(),
        subpixel: info.subpixel().into(),
        make: field(display.as_ref().and_then(|d| d.make())),
        model: field(display.as_ref().and_then(|d| d.model())),
        serial_number: field(display.as_ref().and_then(|d| d.serial())),
    }
}

/// How long a monitor shows a picture.
fn refresh_period(output: &Output) -> Duration {
    let refresh = output.current_mode().map_or(60_000, |m| m.refresh.max(1000));
    Duration::from_nanos(1_000_000_000_000 / refresh as u64)
}

/// The rhythm of the mode a monitor runs in.
fn timing(conn: &Connector) -> Timing {
    let mode = conn.surface.as_ref().map(|surface| surface.with_compositor(|c| c.surface().pending_mode()));
    let timing = mode.and_then(|mode| {
        let ((_, vdisplay), (_, _, htotal), (_, _, vtotal)) = (mode.size(), mode.hsync(), mode.vsync());
        Timing::of_mode(mode.clock(), htotal, vtotal, vdisplay)
    });
    timing.unwrap_or(Timing { refresh: refresh_period(&conn.output), blanking: Duration::ZERO })
}

/// When the monitor had its last vblank, by the kernel's monotonic clock, without waiting for one. The kernel keeps
/// counting while ri3 draws nothing; `None` where it cannot tell (no vblank, as in most virtual machines).
fn last_vblank(drm: &DrmDevice, conn: &Connector) -> Option<Duration> {
    let reply = drm.wait_vblank(VblankWaitTarget::Relative(0), VblankWaitFlags::empty(), conn.pipe?, 0).ok()?;
    // A time from another clock (the kernel's realtime one, with drm.timestamp_monotonic=0) would have ri3 wait for a
    // refresh that never comes. amdgpu gives the end of the blanking, which may be a little ahead.
    reply.time().filter(|&time| time <= frame_time() + timing(conn).refresh)
}

/// Whether a frame failed because the kernel rejected the display state.
fn test_failed(err: &SwapBuffersError) -> bool {
    matches!(err, SwapBuffersError::ContextLost(err) if matches!(err.downcast_ref::<DrmError>(), Some(DrmError::TestFailed(_))))
}

/// Whether a frame failed because the kernel gave the GPU to another VT (the pause event is on its way), or smithay
/// already knows the device is paused (`DeviceInactive`, when that happened while the frame was being drawn).
fn not_permitted(err: &SwapBuffersError) -> bool {
    matches!(err, SwapBuffersError::TemporaryFailure(err) if matches!(
        err.downcast_ref::<DrmError>(),
        Some(DrmError::DeviceInactive)
    ) || matches!(
        err.downcast_ref::<DrmError>(),
        Some(DrmError::Access(err)) if err.source.kind() == std::io::ErrorKind::PermissionDenied
    ))
}

/// The primary GPU's render node: `RI3_DRM_DEVICE` (e.g. `/dev/dri/card1`) if set, else the seat's boot GPU,
/// else any GPU.
pub fn find_primary_gpu(seat: &str) -> Result<DrmNode, String> {
    let render_node = |node: DrmNode| node.node_with_type(NodeType::Render).and_then(Result::ok).unwrap_or(node);
    if let Ok(path) = std::env::var("RI3_DRM_DEVICE") {
        let node = DrmNode::from_path(&path).map_err(|err| format!("RI3_DRM_DEVICE={path}: {err}"))?;
        return Ok(render_node(node));
    }
    primary_gpu(seat)
        .ok()
        .flatten()
        .or_else(|| all_gpus(seat).ok()?.into_iter().next())
        .and_then(|path| DrmNode::from_path(path).ok())
        .map(render_node)
        .ok_or_else(|| format!("no GPU found on {seat}"))
}

/// The mode `config` asks for, or the one closest to it.
fn configured_mode(info: &connector::Info, config: &OutputConfig) -> Option<Mode> {
    let (indices, modes) = available_modes(info);
    let index = select_mode(&modes, config.mode.as_ref())?;
    Some(info.modes()[indices[index]])
}

/// The connector's progressive modes, with their indices into `info.modes()`. Interlaced modes are left out:
/// they can share size and rate with the progressive mode a config asks for.
fn available_modes(info: &connector::Info) -> (Vec<usize>, Vec<AvailableMode>) {
    info.modes()
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.flags().contains(ModeFlags::INTERLACE))
        .map(|(i, m)| {
            let mode = AvailableMode {
                width: i32::from(m.size().0),
                height: i32::from(m.size().1),
                refresh: WlMode::from(*m).refresh,
                preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
            };
            (i, mode)
        })
        .unzip()
}

/// Output-local physical top-left of the cursor element when it can be repositioned directly on the
/// hardware cursor plane (without building a `RenderElement` or touching the GPU renderer).
fn pointer_physical_location(
    output: &Output,
    geometry: Rectangle<i32, Logical>,
    pointer: Point<f64, Logical>,
    status: &mut CursorImageStatus,
    theme: &mut CursorTheme,
) -> Option<Point<i32, smithay::utils::Physical>> {
    if !geometry.to_f64().contains(pointer) {
        return None;
    }
    let scale = output.current_scale().fractional_scale();
    let relative = pointer - geometry.loc.to_f64();
    match status {
        CursorImageStatus::Hidden => None,
        CursorImageStatus::Named(icon) => {
            let hotspot = theme.hotspot(icon.name(), scale);
            let hotspot = Point::<f64, smithay::utils::Physical>::from((hotspot.0 as f64, hotspot.1 as f64));
            Some((relative.to_physical(scale) - hotspot).to_i32_round())
        }
        CursorImageStatus::Surface(surface) => {
            if !surface.alive() || !get_children(surface).is_empty() {
                return None;
            }
            let hotspot = with_states(surface, |states| {
                states.data_map.get::<Mutex<CursorImageAttributes>>().map(|a| a.lock().unwrap().hotspot).unwrap_or_default()
            });
            Some((relative - hotspot.to_f64()).to_physical(scale).to_i32_round())
        }
    }
}

/// The pointer, if it is on this output: a client's cursor surface or a cursor from the theme.
fn pointer_elements<R>(
    renderer: &mut R,
    output: &Output,
    geometry: Rectangle<i32, Logical>,
    pointer: Point<f64, Logical>,
    status: &mut CursorImageStatus,
    theme: &mut CursorTheme,
) -> Vec<UdevElements<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    if !geometry.to_f64().contains(pointer) {
        return Vec::new();
    }
    if let CursorImageStatus::Surface(surface) = status
        && !surface.alive()
    {
        *status = CursorImageStatus::default_named();
    }
    let scale = output.current_scale().fractional_scale();
    let relative = pointer - geometry.loc.to_f64();
    match status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Named(icon) => {
            let image = theme.image(icon.name(), scale);
            let hotspot = Point::<f64, smithay::utils::Physical>::from((image.hotspot.0 as f64, image.hotspot.1 as f64));
            let location = relative.to_physical(scale) - hotspot;
            let size = Size::from(((image.size.0 as f64 / scale).round() as i32, (image.size.1 as f64 / scale).round() as i32));
            // The whole image (physical pixels) drawn over its logical size.
            let src = Rectangle::from_size((image.size.0 as f64, image.size.1 as f64).into());
            MemoryRenderBufferRenderElement::from_buffer(renderer, location, &image.buffer, None, Some(src), Some(size), Kind::Cursor)
                .map(UdevElements::Pointer)
                .into_iter()
                .collect()
        }
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(surface, |states| {
                states.data_map.get::<Mutex<CursorImageAttributes>>().map(|a| a.lock().unwrap().hotspot).unwrap_or_default()
            });
            let location = (relative - hotspot.to_f64()).to_physical(scale).to_i32_round();
            render_elements_from_surface_tree(renderer, surface, location, scale, 1.0, Kind::Cursor)
        }
    }
}

impl Ri3 {
    /// Waits until the session is active. It may not be when ri3 starts: a display manager can switch to the VT a
    /// moment later, or the user switched away. Without it ri3 may not use the GPU.
    pub fn wait_for_session(&mut self, event_loop: &mut EventLoop<'static, Ri3>) -> Result<(), BoxError> {
        if let Backend::Udev(udev) = &mut self.backend
            && !udev.session.is_active()
        {
            tracing::info!("waiting for this virtual terminal to become active");
            // Opened without permission, the input devices are useless; resuming opens them again.
            if let Some(libinput) = &mut udev.libinput {
                libinput.suspend();
            }
        }
        while !self.backend.is_active() {
            event_loop.dispatch(None, self)?;
        }
        Ok(())
    }

    /// Opens the GPUs found at startup, sets up dmabuf and lights up the monitors. Fails (so ri3 exits and the
    /// session gives the VT back) when no GPU or no monitor works.
    pub fn start_udev(&mut self) -> Result<(), BoxError> {
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let primary_gpu = udev.gpus.primary;
        let primary_node = primary_gpu.node_with_type(NodeType::Primary).and_then(Result::ok);
        let is_primary = |id: u64| id == primary_gpu.dev_id() || primary_node.is_some_and(|n| n.dev_id() == id);
        // The primary GPU first, so display-only devices can use it for rendering.
        let mut devices = std::mem::take(&mut udev.initial_devices);
        devices.sort_by_key(|(id, _)| !is_primary(*id));
        for (id, path) in devices {
            let result = DrmNode::from_dev_id(id).map_err(|err| err.to_string()).and_then(|node| self.device_added(node, &path));
            match result {
                Err(err) if is_primary(id) => return Err(format!("could not use the GPU {}: {err}", path.display()).into()),
                Err(err) => tracing::warn!(path = %path.display(), %err, "skipping GPU"),
                Ok(()) => {}
            }
        }

        let Backend::Udev(udev) = &self.backend else { return Ok(()) };
        let device = udev.devices.iter().find(|(node, _)| is_primary(node.dev_id()));
        let device = device.map(|(_, d)| d.drm.device().device_fd().clone());
        self.offer_gpu_buffers(device)?;

        self.configure_outputs();
        let Backend::Udev(udev) = &self.backend else { return Ok(()) };
        if udev.outputs.is_empty() {
            tracing::warn!("no monitor is connected; waiting for one");
        } else if !udev.any_works() {
            return Err("none of the connected monitors could be lit up (see the errors above)".into());
        }
        Ok(())
    }

    /// Opens the input devices `ri3-session` kept, in a thread of their own: libinput reads its quirks and has every
    /// device opened through ri3-session (some take it a while), which the apps need not wait for after a restart. What
    /// is typed meanwhile waits in the devices and is handled once they are open and the desktop is back (see
    /// `crate::handover`). Having handed them over, the thread closes what ri3 read them through before libinput did
    /// (see [`close_spare_devices`]). Should the thread fail, they are opened here.
    pub fn start_input(&mut self) -> Result<(), BoxError> {
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let Some(kept) = udev.session.kept().cloned() else { return Ok(()) };
        let seat = udev.session.seat();
        let (done, opened) = channel::channel();
        let token = self.loop_handle.insert_source(opened, |event, _, state| {
            let _step = crate::stall::step("taking the input devices ri3-input opened");
            let opened = match event {
                channel::Event::Msg(opened) => opened,
                channel::Event::Closed => None,
            };
            state.input_opened(opened);
        });
        let Ok(token) = token else { return self.open_input_here() };
        udev.opening_input = true;
        udev.paused_while_opening = false;
        let thread = std::thread::Builder::new().name("ri3-input".into()).spawn(move || {
            let (opened, spare) = open_input(kept.clone(), &seat).unzip();
            let _ = done.send(opened);
            close_spare_devices(&kept, spare.unwrap_or_default());
        });
        if thread.is_err() {
            self.loop_handle.remove(token);
            return self.open_input_here();
        }
        Ok(())
    }

    /// The thread that opens the input devices is done: `None` if it failed.
    fn input_opened(&mut self, opened: Option<OpenedInput>) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        if !std::mem::take(&mut udev.opening_input) {
            return; // its channel closing after it said so
        }
        let opened = match opened {
            Some(opened) => opened,
            None => {
                tracing::warn!("the thread that opens the input devices failed, opening them here");
                if let Err(err) = self.open_input_here() {
                    // Without input nobody can do anything: better ri3-session starts ri3 again.
                    tracing::error!(%err, "could not open the input devices");
                    std::process::exit(1);
                }
                return;
            }
        };
        if let Err(err) = self.use_input(opened) {
            tracing::error!(%err, "could not watch the input devices");
            std::process::exit(1);
        }
    }

    /// Opens the input devices `ri3-session` kept on this thread.
    fn open_input_here(&mut self) -> Result<(), BoxError> {
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let Some(kept) = udev.session.kept().cloned() else { return Ok(()) };
        let (opened, spare) = open_input(kept.clone(), &udev.session.seat()).ok_or("libinput could not use the seat")?;
        let used = self.use_input(opened);
        // Not here: closing them can take a second.
        let closing = std::thread::Builder::new().name("ri3-input".into());
        let _ = closing.spawn(move || close_spare_devices(&kept, spare));
        used
    }

    /// Takes over what [`open_input`] opened: tells about each device, watches them from now on.
    fn use_input(&mut self, opened: OpenedInput) -> Result<(), BoxError> {
        let OpenedInput { mut libinput, devices } = opened;
        for device in devices {
            self.handle_libinput_event(InputEvent::DeviceAdded { device });
        }
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        watch_input(&self.loop_handle, &libinput)?;
        // The devices it opened before another VT took the seat were taken away; resuming opens them again.
        if std::mem::take(&mut udev.paused_while_opening) || !udev.session.is_active() {
            libinput.suspend();
            if udev.session.is_active()
                && let Err(err) = libinput.resume()
            {
                tracing::error!(?err, "could not resume input");
            }
        }
        udev.libinput = Some(libinput);
        if self.handover.is_none() {
            self.settle();
        }
        Ok(())
    }

    fn device_added(&mut self, node: DrmNode, path: &Path) -> Result<(), String> {
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let fd = udev
            .session
            .open(path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)
            .map_err(|err| format!("could not open it: {err}"))?;
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        // The monitors stay as they are until `take_over`.
        let (mut drm, notifier) = DrmDevice::new(fd.clone(), false).map_err(|err| format!("DRM: {err}"))?;
        let gbm = GbmDevice::new(fd).map_err(|err| format!("GBM: {err}"))?;

        let renderer = (|| -> Result<DrmNode, String> {
            let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|err| format!("EGL: {err}"))?;
            let egl_device = EGLDevice::device_for_display(&display).map_err(|err| format!("EGL device: {err}"))?;
            // Unless it was asked for: the virtual monitor (vkms) that tests/perf/monitor.py watches.
            if egl_device.is_software() && !(node == udev.gpus.primary && std::env::var_os("RI3_DRM_DEVICE").is_some()) {
                return Err("it has no driver for 3D acceleration, only software rendering".into());
            }
            let render_node = egl_device.try_get_render_node().ok().flatten().unwrap_or(node);
            udev.gpus.add(render_node, gbm.clone())?;
            Ok(render_node)
        })();
        let primary = udev.devices.values().find(|d| d.render_node == Some(udev.gpus.primary));
        let (render_node, allocator) = match (renderer, primary) {
            (Ok(render_node), _) => {
                (Some(render_node), GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT))
            }
            (Err(err), Some(primary)) => {
                tracing::warn!(%node, %err, "this GPU cannot render; its monitors are drawn by the primary GPU");
                (None, primary.drm.allocator().clone())
            }
            (Err(err), None) => {
                drm.pause(); // Leaves the console to the kernel, see `Udev::drop`.
                return Err(format!("ri3 cannot draw with it: {err}"));
            }
        };
        let exporter = GbmFramebufferExporter::new(gbm.clone(), render_node.into());
        let render_formats = {
            let mut renderer =
                udev.gpus.renderer(render_node.unwrap_or(udev.gpus.primary))?;
            renderer
                .as_mut()
                .egl_context()
                .dmabuf_render_formats()
                .iter()
                .filter(|format| render_node.is_some() || format.modifier == Modifier::Linear)
                .copied()
                .collect::<FormatSet>()
        };
        let drm = DrmOutputManager::new(drm, allocator, exporter, Some(gbm), COLOR_FORMATS, render_formats);

        let token = self
            .loop_handle
            .insert_source(notifier, move |event, metadata, state| {
                let _step = crate::stall::step("a monitor showed a frame");
                match event {
                    DrmEvent::VBlank(crtc) => state.on_vblank(OutputId { node, crtc }, metadata.take()),
                    DrmEvent::Error(err) => tracing::error!(%node, ?err, "DRM error"),
                }
            })
            .map_err(|err| err.error.to_string())?;
        let async_flip = matches!(drm.device().get_driver_capability(DriverCapability::AtomicASyncPageFlip), Ok(1));
        let monotonic = matches!(drm.device().get_driver_capability(DriverCapability::MonotonicTimestamp), Ok(1));
        let device = Device {
            drm,
            scanner: DrmScanner::new(),
            render_node,
            token,
            connectors: HashMap::new(),
            untouched: true,
            async_flip,
            watching: true,
            monotonic,
        };
        udev.devices.insert(node, device);
        tracing::info!(%node, path = %path.display(), ?render_node, "GPU added");
        self.device_changed(node);
        Ok(())
    }

    /// Rescans a GPU's connectors and applies what changed.
    fn device_changed(&mut self, node: DrmNode) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        // Another VT is active. Nothing could be changed now, and the kernel only tells what the console makes of
        // the monitors (modes that fit its framebuffer). Resuming scans again.
        if !is_master(device.drm.device()) {
            return;
        }
        let events = match device.scanner.scan_connectors(device.drm.device()) {
            Ok(events) => events,
            Err(err) => {
                tracing::warn!(%node, ?err, "could not scan connectors");
                return;
            }
        };
        let mut changed = false;
        for event in events {
            match event {
                DrmScanEvent::Connected { connector, crtc: Some(crtc) } => {
                    self.connector_connected(node, connector, crtc);
                    changed = true;
                }
                DrmScanEvent::Disconnected { connector, crtc: Some(crtc) } => {
                    self.connector_disconnected(node, &connector, crtc);
                    changed = true;
                }
                DrmScanEvent::Changed { connector, crtc: Some(crtc) } => {
                    if let Backend::Udev(udev) = &mut self.backend
                        && let Some(device) = udev.devices.get_mut(&node)
                        && let Some(conn) = device.connectors.get_mut(&crtc)
                    {
                        // Another monitor on the same connector (swapped while ri3 was not looking), or the first
                        // probe came too early to tell which one it is.
                        let monitor = physical_properties(device.drm.device(), &connector);
                        if monitor_identifier(&monitor) != identifier(&conn.output) {
                            self.connector_disconnected(node, &connector, crtc);
                            self.connector_connected(node, connector, crtc);
                            changed = true;
                            continue;
                        }
                        for mode in connector.modes() {
                            conn.output.add_mode(WlMode::from(*mode));
                        }
                        if let Some(preferred) =
                            connector.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
                        {
                            conn.output.set_preferred(WlMode::from(*preferred));
                        }
                        conn.info = connector;
                        changed = true;
                    }
                }
                DrmScanEvent::Connected { connector, crtc: None } => {
                    let name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
                    tracing::warn!(output = %name, "monitor connected, but the GPU has no display controller left for it");
                }
                _ => {}
            }
        }
        self.take_over(node);
        if changed {
            self.configure_outputs();
        }
    }

    /// Before ri3 sets up anything on a GPU: if its monitors already do what ri3 would make them do, they go on
    /// without losing their signal. Otherwise everything is turned off first, so nothing is in the way.
    fn take_over(&mut self, node: DrmNode) {
        let Backend::Udev(udev) = &self.backend else { return };
        let Some(device) = udev.devices.get(&node).filter(|d| d.untouched) else { return };
        let monitors = device.connectors.iter().filter(|(_, conn)| !conn.powered_off);
        let wanted: HashMap<crtc::Handle, (connector::Handle, Mode)> = monitors
            .filter_map(|(crtc, conn)| {
                let config = self.output_config_for(&conn.output);
                let mode = configured_mode(&conn.info, &config).filter(|_| config.enabled != Some(false))?;
                Some((*crtc, (conn.info.handle(), mode)))
            })
            .collect();
        let misfit = takeover::misfit(device.drm.device(), &wanted, udev.planes == PlaneUse::Overlays);
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        device.untouched = false;
        if let Some(reason) = misfit {
            tracing::info!(%node, reason, "setting up the monitors from scratch");
            if let Err(err) = device.drm.device_mut().reset_state() {
                tracing::error!(%node, ?err, "could not turn the monitors off");
            }
            return;
        }
        let drm = device.drm.device();
        let lit: Vec<crtc::Handle> =
            wanted.keys().copied().filter(|crtc| drm.get_crtc(*crtc).is_ok_and(|info| info.mode().is_some())).collect();
        tracing::info!(%node, monitors = lit.len(), "the monitors go on as they are");
        for crtc in lit {
            if let Some(conn) = device.connectors.get_mut(&crtc) {
                conn.kept = Some(wanted[&crtc].1);
            }
        }
    }

    /// Replaces the previous ri3's last picture on the monitors that still show it.
    pub fn show_first_picture(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        udev.keep_pictures = false;
        let kept: Vec<(OutputId, Output, Mode)> = udev
            .devices
            .iter()
            .flat_map(|(&node, d)| d.connectors.iter().map(move |(&crtc, conn)| (OutputId { node, crtc }, conn)))
            .filter_map(|(id, conn)| Some((id, conn.output.clone(), conn.kept?)))
            .collect();
        let pointer = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();
        let mut failed = HashSet::new();
        for (id, output, mode) in kept {
            let Some(geometry) = self.space.output_geometry(&output) else { continue };
            let (mut scene, backend) = self.scene();
            let Backend::Udev(udev) = backend else { return };
            if !udev.light_up(id, mode, Some(Picture { scene: &mut scene, geometry, pointer })) {
                failed.insert(id.node);
            }
        }
        if failed.is_empty() {
            return;
        }
        tracing::warn!("setting up the monitors from scratch");
        let Backend::Udev(udev) = &mut self.backend else { return };
        for node in failed {
            let Some(device) = udev.devices.get_mut(&node) else { continue };
            if let Err(err) = device.drm.device_mut().reset_state() {
                tracing::error!(?err, "could not turn the monitors off");
            }
        }
        self.configure_outputs();
    }

    fn connector_connected(&mut self, node: DrmNode, info: connector::Info, crtc: crtc::Handle) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let drm = device.drm.device();
        let non_desktop = drm
            .get_properties(info.handle())
            .ok()
            .and_then(|props| {
                props.into_iter().find_map(|(handle, value)| {
                    let property = drm.get_property(handle).ok()?;
                    (property.name().to_str() == Ok("non-desktop"))
                        .then(|| property.value_type().convert_value(value).as_boolean())
                        .flatten()
                })
            })
            .unwrap_or(false);
        if non_desktop {
            tracing::info!(output = %name, "ignoring a non-desktop display (e.g. a VR headset)");
            return;
        }

        let output = Output::new(name.clone(), physical_properties(drm, &info));
        for mode in info.modes() {
            output.add_mode(WlMode::from(*mode));
        }
        if let Some(preferred) = info.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)) {
            output.set_preferred(WlMode::from(*preferred));
        }
        output.user_data().insert_if_missing(|| OutputId { node, crtc });
        let pipe = drm.resource_handles().ok().and_then(|r| r.crtcs().iter().position(|c| *c == crtc));
        tracing::info!(output = %name, identifier = %identifier(&output), "monitor connected");
        let asleep = self.output_power.was_asleep(&name);
        let id = OutputId { node, crtc };
        let conn = Connector {
            info,
            output: output.clone(),
            global: None,
            surface: None,
            kept: None,
            hints: None,
            frame: frame_schedule::FrameSchedule::new(&self.loop_handle, id),
            no_damage_callbacks: Alarm::new(&self.loop_handle, move |state| state.on_no_damage_callbacks(id)),
            pace: Pace::default(),
            changes: Default::default(),
            asynchronous: false,
            redraw: true,
            cursor_redraw: false,
            cursor_image_dirty: false,
            cursor_on_plane: false,
            cursor_on_primary: false,
            cursor_only_frame: false,
            layout: false,
            answer: false,
            powered_off: asleep,
            feedback: None,
            locked_frame: false,
            pipe: pipe.and_then(|pipe| u32::try_from(pipe).ok()),
            unwatched: None,
        };
        device.connectors.insert(crtc, conn);
        udev.outputs.push(output.clone());
        if asleep {
            tracing::info!(output = %name, "stays off like the other monitors");
            self.output_power.plugged_in_asleep(output);
        }
    }

    fn connector_disconnected(&mut self, node: DrmNode, info: &connector::Info, crtc: crtc::Handle) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        let Some(conn) = device.connectors.remove(&crtc) else { return };
        tracing::info!(output = %conn.output.name(), connector = ?info.handle(), "monitor disconnected");
        if let Some(global) = conn.global {
            super::remove_global_later(&udev.dh, &self.loop_handle, global);
        }
        conn.frame.remove(&self.loop_handle);
        if let Some(alarm) = conn.no_damage_callbacks {
            alarm.remove(&self.loop_handle);
        }
        udev.outputs.retain(|o| o != &conn.output);
        udev.rendered_since_cleanup.remove(&OutputId { node, crtc });
        if let Some(keeper) = &mut self.keeper {
            keeper.lost_output = true;
        }
        crate::layer_shell::close_layers(&conn.output);
        conn.output.leave_all();
        self.space.unmap_output(&conn.output);
        self.output_gen += 1;
        self.surface_gen += 1;
        drop(conn.surface);
        udev.restore_modifiers(node);
    }

    fn device_removed(&mut self, node: DrmNode) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        // It is gone: nothing can be turned off or restored anymore.
        device.drm.pause();
        let connectors: Vec<(connector::Info, crtc::Handle)> =
            device.scanner.crtcs().map(|(info, crtc)| (info.clone(), crtc)).collect();
        for (info, crtc) in connectors {
            self.connector_disconnected(node, &info, crtc);
        }
        let Backend::Udev(udev) = &mut self.backend else { return };
        if let Some(device) = udev.devices.remove(&node) {
            if let Some(render_node) = device.render_node {
                udev.gpus.remove(render_node);
            }
            self.loop_handle.remove(device.token);
            tracing::info!(%node, "GPU removed");
        }
        self.configure_outputs();
    }

    fn handle_udev_event(&mut self, event: UdevEvent) {
        match event {
            UdevEvent::Added { device_id, path } => {
                let result = DrmNode::from_dev_id(device_id).map_err(|e| e.to_string()).and_then(|n| self.device_added(n, &path));
                if let Err(err) = result {
                    tracing::warn!(path = %path.display(), %err, "skipping GPU");
                }
            }
            UdevEvent::Changed { device_id } => {
                if let Some(node) = self.device_node(device_id) {
                    self.device_changed(node);
                }
            }
            UdevEvent::Removed { device_id } => {
                if let Some(node) = self.device_node(device_id) {
                    self.device_removed(node);
                }
            }
        }
    }

    /// The open GPU with this device number. (`DrmNode::from_dev_id` cannot find one that was just removed.)
    fn device_node(&self, device_id: u64) -> Option<DrmNode> {
        let Backend::Udev(udev) = &self.backend else { return None };
        udev.devices.keys().copied().find(|node| node.dev_id() == device_id)
    }

    pub fn handle_libinput_event(&mut self, mut event: InputEvent<LibinputInputBackend>) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        if self.handover.is_some() && !matches!(event, InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }) {
            udev.held_input.push(event);
            return;
        }
        match &mut event {
            InputEvent::DeviceAdded { device } => {
                if device.has_capability(DeviceCapability::Keyboard) {
                    if let Some(keyboard) = self.seat.get_keyboard() {
                        device.led_update(keyboard.led_state().into());
                    }
                    udev.keyboards.push(device.clone());
                }
                if device.has_capability(DeviceCapability::TabletTool) {
                    use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
                    self.seat.tablet_seat().add_wp_tablet(&self.display_handle, &TabletDescriptor::from(&*device));
                }
                udev.input_devices.push(device.clone());
                let device = device.clone();
                self.configure_input_device(device);
            }
            InputEvent::DeviceRemoved { device } => {
                udev.keyboards.retain(|k| k != device);
                udev.input_devices.retain(|k| k != device);
                if device.has_capability(DeviceCapability::TabletTool) {
                    use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};
                    let tablet_seat = self.seat.tablet_seat();
                    tablet_seat.remove_tablet(&TabletDescriptor::from(&*device));
                    if tablet_seat.count_tablets() == 0 {
                        tablet_seat.clear_tools();
                    }
                }
                udev.removed_inputs.push(device.sysname().to_string());
                self.check_session_soon();
            }
            InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. } => udev.counts.pointer_motions += 1,
            InputEvent::Keyboard { event } => {
                use smithay::backend::input::Event;
                let device = event.device();
                self.keyboard_device_used(device.sysname());
            }
            _ => {}
        }
        self.process_input_event(event);
    }

    /// Looks a moment later whether the session is still what ri3 thinks it is. logind takes devices away before it
    /// announces a pause, and says nothing at all when the user is back within moments. ri3 would stay without
    /// input (not even VT switching) and behind the console's picture.
    fn check_session_soon(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        if udev.session_check || !udev.session.is_active() {
            return;
        }
        let timer = Timer::from_duration(SESSION_CHECK_INTERVAL);
        udev.session_check = self.loop_handle.insert_source(timer, |_, _, state| state.check_session()).is_ok();
    }

    fn check_session(&mut self) -> TimeoutAction {
        let Backend::Udev(udev) = &mut self.backend else { return TimeoutAction::Drop };
        let removed = std::mem::take(&mut udev.removed_inputs);
        if udev.session.is_active() {
            if udev.devices.values().any(|d| !is_master(d.drm.device())) {
                // Another VT has the GPU after all.
                udev.interrupted = true;
                udev.removed_inputs = removed;
                return TimeoutAction::ToDuration(SESSION_CHECK_INTERVAL);
            }
            // Unplugged devices are gone from /dev, and some are left.
            let revoked = removed.iter().any(|name| Path::new("/dev/input").join(name).exists());
            if udev.interrupted || (revoked && udev.input_devices.is_empty()) {
                tracing::info!("the session was away for a moment, taking the devices back");
                self.handle_session_event(SessionEvent::PauseSession);
                self.handle_session_event(SessionEvent::ActivateSession);
            }
        }
        let Backend::Udev(udev) = &mut self.backend else { return TimeoutAction::Drop };
        udev.session_check = false;
        TimeoutAction::Drop
    }

    pub fn handle_session_event(&mut self, event: SessionEvent) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        for node in udev.devices.keys().copied().collect::<Vec<_>>() {
            udev.watch_flips(node);
        }
        match event {
            SessionEvent::PauseSession => {
                tracing::info!("session paused (another VT is active)");
                udev.interrupted = false;
                match &mut udev.libinput {
                    Some(libinput) => libinput.suspend(),
                    None => udev.paused_while_opening |= udev.opening_input,
                }
                for device in udev.devices.values_mut() {
                    device.drm.pause();
                    for conn in device.connectors.values_mut() {
                        conn.frame.set_idle(&self.loop_handle);
                        if let Some(alarm) = &conn.no_damage_callbacks {
                            alarm.cancel(&self.loop_handle);
                        }
                    }
                }
                self.release_shortcuts();
                self.arm_hidden_frames();
                self.confirm_lock();
            }
            SessionEvent::ActivateSession => {
                tracing::info!("session resumed");
                if let Some(libinput) = &mut udev.libinput
                    && let Err(err) = libinput.resume()
                {
                    tracing::error!(?err, "could not resume input");
                }
                for (node, device) in &mut udev.devices {
                    // Start from a clean state: the other DRM master (X, another compositor, the console) may have
                    // left any CRTC set up, including ones ri3 does not drive. Costs one modeset.
                    let activated = device.drm.lock().activate(true);
                    if let Err(err) = activated {
                        if is_master(device.drm.device()) {
                            tracing::error!(%node, %err, "could not reactivate the GPU");
                        } else {
                            udev.interrupted = true; // Away again already.
                        }
                    }
                    for conn in device.connectors.values_mut() {
                        conn.frame.set_idle(&self.loop_handle);
                        conn.redraw = true;
                        conn.cursor_on_plane = false;
                        conn.cursor_on_primary = false;
                        conn.pace = Pace::default();
                        if let Some(surface) = &conn.surface {
                            surface.reset_buffers();
                        }
                    }
                }
                // Monitors may have been plugged or unplugged meanwhile, and outputs that could not be lit while
                // the session was away get another try.
                let nodes: Vec<DrmNode> = udev.devices.keys().copied().collect();
                for node in nodes {
                    self.device_changed(node);
                }
                self.configure_outputs();
                // The other one may have had its own gamma ramps on them.
                self.gamma_resumed();
                self.reset_unclaimed_gamma();
                // The user came back; do not show them black monitors.
                self.user_activity(true);
                self.needs_redraw = true;
                self.check_session_soon();
                self.restart_if_due();
            }
        }
    }

    /// Renders every idle connector that has something new. Runs after each event loop dispatch.
    pub fn udev_render_pending(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let _step = crate::stall::step("drawing");
        let mark_all = std::mem::take(&mut self.needs_redraw);
        let cursor_image = std::mem::take(&mut self.cursor_image_dirty);
        let at_once = std::mem::take(&mut self.layout_changed);
        if !udev.session.is_active() || udev.interrupted {
            self.damaged_outputs.clear();
            self.cursor_damaged_outputs.clear();
            return; // Resuming redraws everything.
        }
        self.read_unwatched_flips();
        let Backend::Udev(udev) = &mut self.backend else { return };
        let any_held = self.layouts.holds_frames();
        let (answers, layouts) = (&self.layouts.answer_outputs, &self.layouts.layout_outputs);
        let mut ready = Vec::new();
        for (&node, device) in &mut udev.devices {
            for (&crtc, conn) in &mut device.connectors {
                conn.redraw |= mark_all || (!self.damaged_outputs.is_empty() && self.damaged_outputs.contains(&conn.output));
                conn.cursor_redraw |=
                    !self.cursor_damaged_outputs.is_empty() && self.cursor_damaged_outputs.contains(&conn.output);
                conn.cursor_image_dirty |= cursor_image;
                // A new layout does not wait for a retry, nor for answers, and once they are all there neither does the
                // frame that waited for them. The monitor's name only where that may be so, not at every event.
                let waiting = conn.frame.waiting();
                if !answers.is_empty() || !layouts.is_empty() || waiting == Some(Wait::Answers) {
                    let name = conn.output.name();
                    conn.layout |= layouts.contains(&name);
                    conn.answer |= answers.contains(&name);
                    let answered = || !self.layouts.answers_owed(Some(&name), Instant::now());
                    if waiting == Some(Wait::Answers) && (conn.layout || answered()) {
                        conn.frame.set_idle(&self.loop_handle);
                    }
                }
                if at_once && waiting == Some(Wait::Retry) {
                    conn.frame.set_idle(&self.loop_handle);
                }
                // A monitor whose frame waits for the layout is drawn when the layout is shown.
                let held = any_held && self.layouts.holds_frames_on(&conn.output.name());
                if conn.needs_redraw() && conn.surface.is_some() && !conn.powered_off && conn.frame.is_idle() && !held {
                    ready.push(OutputId { node, crtc });
                }
                // The next frame waits for a flip that is not done yet: it has to wake ri3.
                if conn.needs_redraw() {
                    conn.unwatched = None;
                }
            }
        }
        self.damaged_outputs.clear();
        self.cursor_damaged_outputs.clear();
        self.layouts.answer_outputs.clear();
        self.layouts.layout_outputs.clear();
        for id in ready {
            self.render_when_due(id, None);
        }
        if let Backend::Udev(udev) = &mut self.backend {
            udev.settle_flip_watching();
        }
    }

    /// Renders an idle connector at the last moment at which its frame can still reach the next vblank, or at once: when
    /// nobody knows when that is, when the frame may flip without waiting for it, and for video and games, which keep
    /// their own pace. `vblank`: the one that just was, if known.
    fn render_when_due(&mut self, id: OutputId, vblank: Option<Duration>) {
        let Backend::Udev(udev) = &self.backend else { return };
        let Some((output, cursor_only)) = udev
            .devices
            .get(&id.node)
            .and_then(|d| d.connectors.get(&id.crtc))
            .map(|c| (c.output.clone(), !c.redraw && !c.cursor_on_primary && !self.drag.has_icon()))
        else {
            return;
        };
        // Nothing to draw on a monitor that is not part of the desktop (it has no renderer): no timer that comes back.
        if (self.layouts.holds_frames() && self.layouts.holds_frames_on(&output.name()))
            || self.space.output_geometry(&output).is_none()
        {
            return;
        }
        let own_pace = !cursor_only && (self.shows_moving_pictures(&output) || self.tearing_window_on(&output).is_some());
        let action = (!cursor_only && self.config.config.tearing_on_input)
            .then_some(self.frame_clock.last_action)
            .flatten();
        let Backend::Udev(udev) = &mut self.backend else { return };
        let late_frames = udev.late_frames;
        let Some(device) = udev.devices.get_mut(&id.node) else { return };
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return };
        let now = frame_time();
        // After its first frame, the answer to an action goes on only with what windows told something drew, and not on
        // a monitor that keeps its own pace (see `super::tearing`).
        let answer = (conn.layout || conn.answer) && !own_pace;
        let answers = !cursor_only && device.async_flip && conn.changes.isolated(action, now, answer);
        let at_once = !late_frames || own_pace || answers;
        let last = vblank.or_else(|| {
            (!conn.pace.has_fresh_vblank(now)).then(|| last_vblank(device.drm.device(), conn)).flatten()
        });
        // What one window drew in answer waits for the answers of the others on this monitor, but not past the moment
        // it would have been drawn for the next vblank anyway.
        let owed = answers && !conn.layout && self.layouts.answers_owed(Some(&conn.output.name()), Instant::now());
        let (start, wait) = if let Some(deadline) = owed.then(|| conn.pace.deadline(last, timing(conn), now, false)).flatten() {
            (Some(deadline), Wait::Answers)
        } else if at_once {
            (None, Wait::Pace)
        } else {
            let start = conn.pace.start(last, timing(conn), now);
            tracing::debug!(target: "ri3::frames", output = conn.output.name(), ?now, ?last, ?start, pace = ?conn.pace, "pace");
            (start, Wait::Pace)
        };
        let waiting = start.is_some_and(|start| {
            let due = Instant::now() + start.saturating_sub(now);
            conn.frame.wait(&self.loop_handle, due, wait)
        });
        if !waiting {
            self.render_connector(id, false);
        }
    }

    /// `paced`: the frame waited for the time [`Pace::start`] gave.
    fn render_connector(&mut self, id: OutputId, paced: bool) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some((output, answer)) = udev.connector(id).map(|c| (c.output.clone(), c.layout || c.answer)) else { return };
        let Some(geometry) = self.space.output_geometry(&output) else { return };
        let pointer = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();

        if !self.drag.has_icon() {
            let Backend::Udev(udev) = &mut self.backend else { return };
            if let Some(outcome) = udev.try_render_cursor_only(id, geometry, pointer) {
                match outcome {
                    RenderOutcome::CursorOnlyQueued => {
                        self.send_cursor_frame_callback(&output);
                        // The pointer moves on: the next frame follows soon.
                        if let Backend::Udev(udev) = &mut self.backend {
                            udev.flip_queued(id, false);
                        }
                    }
                    RenderOutcome::CursorNoDamage => {
                        // A client's cursor that committed nothing new hears of a frame a refresh later, as below.
                        if matches!(&self.backend, Backend::Udev(udev) if matches!(udev.cursor_status, CursorImageStatus::Surface(_))) {
                            self.defer_frame_callbacks(id, &output);
                        }
                    }
                    RenderOutcome::Failed => {
                        self.schedule_retry(id, &output);
                    }
                    _ => {}
                }
                return;
            }
        }

        let action = self.frame_clock.last_action.filter(|_| self.config.config.tearing_on_input);
        let tears = self.tearing_window_on(&output);
        let answer = answer && tears.is_none() && !self.shows_moving_pictures(&output);
        let (mut scene, backend) = self.scene();
        let Backend::Udev(udev) = backend else { return };
        let started = frame_time();
        let outcome = udev.render(&mut scene, id, geometry, pointer, (action, answer), tears);
        if matches!(outcome, RenderOutcome::Queued { .. })
            && let Some(conn) = udev.connector(id)
        {
            conn.pace.queued(started, frame_time(), paced);
        }
        if !matches!(outcome, RenderOutcome::Skipped)
            && let Some(conn) = udev.connector(id)
        {
            conn.layout = false;
            conn.answer = false;
        }
        if !matches!(outcome, RenderOutcome::Skipped) {
            // Decoration buffers not used for a while are dropped once every lit monitor drew a frame.
            udev.rendered_since_cleanup.insert(id);
            let lit: Vec<OutputId> = udev
                .devices
                .iter()
                .flat_map(|(&node, d)| d.connectors.iter().filter(|(_, c)| c.surface.is_some() && !c.powered_off).map(move |(&crtc, _)| OutputId { node, crtc }))
                .collect();
            if lit.iter().all(|id| udev.rendered_since_cleanup.contains(id)) {
                scene.finish_frame();
                udev.rendered_since_cleanup.clear();
            }
        }

        match outcome {
            RenderOutcome::Skipped | RenderOutcome::CursorOnlyQueued | RenderOutcome::CursorNoDamage => {}
            RenderOutcome::Queued { states } => {
                self.timings.rendered(true);
                let (feedback, asked) = self.take_presentation_feedback(&output, &states);
                self.send_buffer_hints(id, &output, &states);
                let locked = self.lock.locked;
                // Who waits to hear when this frame is on the monitor: clients (`presentation-time`), the lock, a
                // change that `ri3-msg -t timings` follows, the frames that answer a change.
                let awaited = asked || locked || self.timings.awaits_presentation() || answer;
                if let Backend::Udev(udev) = &mut self.backend
                    && let Some(conn) = udev.connector(id)
                {
                    if let Some(alarm) = &conn.no_damage_callbacks {
                        alarm.cancel(&self.loop_handle);
                    }
                    conn.feedback = Some(feedback);
                    conn.locked_frame = locked;
                    udev.flip_queued(id, !awaited);
                }
                self.screencopy_frame_done(&output);
                self.send_frame_callbacks(&output);
            }
            RenderOutcome::NoDamage => {
                self.timings.rendered(false);
                // The monitor already shows this picture. Defer frame callbacks by one refresh so clients committing
                // invisible frames are throttled without blocking real damage (typing, pointer motion) on this monitor.
                if self.lock.locked {
                    self.lock_frame_done(&output);
                }
                self.defer_frame_callbacks(id, &output);
            }
            RenderOutcome::Failed => {
                self.timings.rendered(false);
                if self.lock.locked {
                    self.lock_frame_done(&output);
                }
                self.send_frame_callbacks(&output);
                self.schedule_retry(id, &output);
            }
        }
    }

    /// Frame callbacks for `output` a refresh from now, unless they are on their way already.
    fn defer_frame_callbacks(&mut self, id: OutputId, output: &Output) {
        if let Backend::Udev(udev) = &mut self.backend
            && let Some(conn) = udev.connector(id)
            && let Some(alarm) = &conn.no_damage_callbacks
            && !alarm.is_armed()
        {
            alarm.set(&self.loop_handle, Instant::now() + refresh_period(output));
        }
    }

    /// Renders again about one refresh period from now, damage or not.
    fn schedule_retry(&mut self, id: OutputId, output: &Output) {
        let due = Instant::now() + refresh_period(output);
        let Backend::Udev(udev) = &mut self.backend else { return };
        if let Some(conn) = udev.connector(id) {
            conn.frame.wait(&self.loop_handle, due, Wait::Retry);
        }
    }

    fn send_cursor_frame_callback(&self, output: &Output) {
        if let Backend::Udev(udev) = &self.backend
            && let CursorImageStatus::Surface(surface) = &udev.cursor_status
            && surface.is_alive()
        {
            send_frames_surface_tree(surface, output, frame_time(), Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }

    fn on_no_damage_callbacks(&mut self, id: OutputId) {
        let output = {
            let Backend::Udev(udev) = &mut self.backend else { return };
            let Some(conn) = udev.connector(id) else { return };
            conn.output.clone()
        };
        self.send_frame_callbacks(&output);
    }

    /// Tells clients shown on `output` which buffers work best: scanout-capable ones for a window that could
    /// skip ri3's rendering, drawable ones for all others. Clients hear about changes only.
    fn send_buffer_hints(&self, id: OutputId, output: &Output, states: &RenderElementStates) {
        let Backend::Udev(udev) = &self.backend else { return };
        let conn = udev.devices.get(&id.node).and_then(|d| d.connectors.get(&id.crtc));
        let Some(hints) = conn.and_then(|c| c.hints.as_ref()) else { return };
        for window in self.space.elements_on_output(output) {
            window.send_dmabuf_feedback(output, |_, _| Some(output.clone()), |surface, _| {
                select_dmabuf_feedback(surface, states, &hints.render, &hints.scanout)
            });
        }
    }

    /// A frame reached the monitor at `time` (the kernel's timestamp of the vblank).
    fn on_vblank(&mut self, id: OutputId, metadata: Option<DrmEventMetadata>) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(conn) = udev.connector(id) else { return };
        let cursor_only = std::mem::take(&mut conn.cursor_only_frame);
        conn.unwatched = None;
        if let Some(surface) = conn.surface.as_mut()
            && let Err(err) = surface.frame_submitted()
        {
            tracing::warn!(output = %conn.output.name(), ?err, "frame was not presented");
            conn.redraw = true;
        }
        conn.frame.set_idle(&self.loop_handle);
        // An asynchronous completion is not a refresh boundary. Do not predict the next
        // refresh from it, subtract its timestamp from timings or advertise vsync.
        let vblank = metadata.filter(|_| !conn.asynchronous).and_then(|m| match m.time {
            DrmEventTime::Monotonic(time) => Some((time, m.sequence)),
            DrmEventTime::Realtime(_) => None,
        });
        if !cursor_only {
            self.timings.presented(vblank.map_or(Duration::ZERO, |(time, _)| frame_time().saturating_sub(time)));
        }
        let timing = timing(conn);
        if let Some((time, _)) = vblank {
            conn.pace.presented(time, timing);
        }
        let (feedback, output, redraw) = (conn.feedback.take(), conn.output.clone(), conn.needs_redraw());
        let locked = std::mem::take(&mut conn.locked_frame);
        if let Some(feedback) = feedback {
            self.presented(&output, feedback, vblank.map(|(time, sequence)| (time.into(), sequence)));
        }
        if locked {
            self.lock_frame_done(&output);
        }
        if redraw {
            // A flip that was not watched may have been long ago: the kernel tells when the next vblank comes.
            let recent = vblank.map(|(time, _)| time).filter(|&time| frame_time().saturating_sub(time) < timing.refresh);
            self.render_when_due(id, recent);
        }
    }

    /// Reads the flips of monitors that were done without waking ri3 (see [`Udev::flip_queued`]) and goes on as at
    /// any flip. One read per device that has such a frame queued; nothing otherwise.
    fn read_unwatched_flips(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let mut flips = Vec::new();
        for (&node, device) in &udev.devices {
            if device.watching || device.connectors.values().all(|c| c.unwatched.is_none()) {
                continue;
            }
            match device.drm.device().receive_events() {
                Ok(events) => flips.extend(events.filter_map(|event| match event {
                    Event::PageFlip(flip) => Some((node, device.monotonic, flip)),
                    _ => None,
                })),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => tracing::warn!(%node, ?err, "could not read the monitors' flips"),
            }
        }
        for (node, _, flip) in &flips {
            let output = udev.devices.get(node).and_then(|d| d.connectors.get(&flip.crtc)).map(|c| c.output.name());
            if let Some(output) = output {
                udev.counts.unwatched_flip(&output);
            }
        }
        for (node, monotonic, flip) in flips {
            let time = if monotonic {
                DrmEventTime::Monotonic(flip.duration)
            } else {
                DrmEventTime::Realtime(std::time::SystemTime::UNIX_EPOCH + flip.duration)
            };
            self.on_vblank(OutputId { node, crtc: flip.crtc }, Some(DrmEventMetadata { time, sequence: flip.frame }));
        }
    }

    fn on_wait_done(&mut self, id: OutputId) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(conn) = udev.connector(id) else { return };
        let paced = conn.frame.take_wait() == Some(Wait::Pace);
        if conn.needs_redraw() && !self.layouts.holds_frames_on(&conn.output.name()) {
            self.render_connector(id, paced);
        }
    }

    /// The last moment at which a frame can be started for every lit monitor to show it at its next refresh (where no
    /// frame can reach that any more, the one after: see [`Pace::answer_deadline`]), by the kernel's last vblank (see
    /// `Ri3::answer_wait`), whether a monitor shows frames as soon as they are drawn (one that may flip without waiting
    /// for vblank, or that does not have one), and the shortest refresh of them all. `None`: that moment has passed.
    /// Only for the monitor named `output`, if given.
    pub fn udev_frame_deadline(
        &self,
        action: Option<Duration>,
        now: Duration,
        output: Option<&str>,
    ) -> Option<(Option<Duration>, bool, Duration)> {
        let Backend::Udev(udev) = &self.backend else { return None };
        let (mut earliest, mut at_once, mut refresh) = (None::<Duration>, false, None::<Duration>);
        for device in udev.devices.values() {
            let wanted = |c: &&Connector| output.is_none_or(|name| c.output.name() == name);
            for conn in device.connectors.values().filter(|c| c.surface.is_some() && !c.powered_off).filter(wanted) {
                let timing = timing(conn);
                refresh = Some(refresh.map_or(timing.refresh, |r| r.min(timing.refresh)));
                let own_pace = self.shows_moving_pictures(&conn.output) || self.tearing_window_on(&conn.output).is_some();
                let last = last_vblank(device.drm.device(), conn);
                if !udev.late_frames
                    || own_pace
                    // The frame of a new layout is part of the answer.
                    || (device.async_flip && conn.changes.isolated(action, now, true))
                    || !conn.pace.knows_rhythm(last, now)
                {
                    at_once = true;
                    continue;
                }
                // A flip that was not watched is done once the monitor had a vblank after its frame was queued.
                let flipped = conn.unwatched.is_some_and(|at| last.is_some_and(|last| last > at));
                let queued = conn.frame.is_queued() && !flipped;
                let deadline = conn.pace.answer_deadline(last, timing, now, queued)?;
                earliest = Some(earliest.map_or(deadline, |e| e.min(deadline)));
            }
        }
        Some((earliest, at_once, refresh?))
    }

    /// Frame callbacks for what is on `output`, including the client's cursor.
    fn send_frame_callbacks(&mut self, output: &Output) {
        let time = frame_time();
        let throttle = Some(Duration::ZERO);
        self.send_output_frames(output);
        if let Backend::Udev(udev) = &self.backend
            && let CursorImageStatus::Surface(surface) = &udev.cursor_status
            && surface.is_alive()
        {
            send_frames_surface_tree(surface, output, time, throttle, |_, _| Some(output.clone()));
        }
    }
}

/// What [`open_input`] opened, made in one thread and used in another. libinput may be used by one thread at a time.
struct OpenedInput {
    libinput: Libinput,
    /// Every device it has, which it would otherwise tell about only once something happens on one.
    devices: Vec<libinput::Device>,
}

// Safety: libinput and its devices go to the other thread together, with all references to them (the context's
// interface is reference counted without atomics), and the thread that made them keeps none.
unsafe impl Send for OpenedInput {}

/// Opens the input devices `ri3-session` kept for `seat`. Also returns ri3's own descriptors of them, to be closed by
/// [`close_spare_devices`].
fn open_input(kept: std::sync::Arc<super::seat::KeptSeat>, seat: &str) -> Option<(OpenedInput, Vec<OwnedFd>)> {
    let started = Instant::now();
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<Seat>>(Seat::Kept(kept.clone()).into());
    if libinput.udev_assign_seat(seat).is_err() {
        tracing::error!(seat, "libinput could not use the seat");
        return None;
    }
    let spare = kept.missed().look_again();
    // Only devices so far: everything else comes once libinput reads the devices (`Libinput::dispatch`).
    let devices = (&mut libinput)
        .filter_map(|event| match event {
            libinput::event::Event::Device(libinput::event::DeviceEvent::Added(added)) => {
                Some(libinput::event::EventTrait::device(&added))
            }
            _ => None,
        })
        .collect();
    // All the time until the event loop can have them.
    if started.elapsed() > crate::stall::LONG {
        tracing::info!(after = ?started.elapsed(), "the input devices are open");
    }
    Some((OpenedInput { libinput, devices }, spare))
}

/// Closes ri3's own descriptors of the input devices, through which it read what they had to say before libinput had
/// them (`MissedInput`). For the devices libinput leaves alone (a sound card's jacks, the PC speaker: 15 of the 26 on the
/// developer's desktop, which libinput opens and closes again) they are the last ones open, and the last close of an
/// input device waits for the kernel to make sure that nobody reads it anymore: two RCU grace periods, 30 to 70 ms each
/// on that desktop, 4 to 7 in the VM. Closed before the devices went to the event loop, as they were, they held up the
/// input after every restart there for 0.8 to 1.5 s. Now it is done after that, and only once ri3-session has handled
/// ri3's closing of those devices (it answered a question asked after it): otherwise ri3-session's descriptor might be
/// the last, and ri3-session would wait in its place, passing nothing on to the apps.
fn close_spare_devices(kept: &super::seat::KeptSeat, spare: Vec<OwnedFd>) {
    if spare.is_empty() {
        return;
    }
    let started = Instant::now();
    kept.heard_so_far();
    let count = spare.len();
    drop(spare);
    if started.elapsed() > crate::stall::LONG {
        tracing::info!(count, after = ?started.elapsed(), "closed what ri3 read the input devices through");
    }
}

/// Has the event loop handle what the input devices say.
fn watch_input(loop_handle: &LoopHandle<'static, Ri3>, libinput: &Libinput) -> Result<(), BoxError> {
    let input = LibinputInputBackend::new(libinput.clone());
    loop_handle
        .insert_source(input, |event, _, state| {
            let _step = crate::stall::step("input");
            state.handle_libinput_event(event)
        })
        .map_err(|e| e.error)?;
    Ok(())
}
