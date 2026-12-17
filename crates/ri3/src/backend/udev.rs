//! ri3 as the session on real hardware: a libseat session (logind or seatd) gives access to the GPUs and input
//! devices of the seat; udev finds GPUs and reports hotplug; each GPU's monitors are driven through DRM/KMS
//! (`DrmOutputManager`/`DrmCompositor`) and rendered with GLES on GBM buffers; frames are paced by vblank; input
//! comes from libinput. Switching VTs pauses and resumes the session.
//!
//! Adapted from smithay's anvil compositor (`anvil/src/udev.rs`, MIT, Copyright (c) 2017 Victor Berger and
//! Victoria Brekenfeld).
//!
//! Frame scheduling, per connector: when something changed (`Ri3::needs_redraw`) every idle connector renders
//! at once. A frame with damage is queued and the connector waits for its vblank; a frame without damage
//! waits one refresh period on a timer instead, so clients that keep committing invisible frames are throttled
//! to the refresh rate. Frame callbacks go out whenever a connector renders.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::Modifier;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::SwapBuffersError;
use smithay::backend::drm::compositor::{FrameFlags, RenderFrameError};
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{
    DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, DrmSurface, NodeType,
};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLDevice, EGLDisplay};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree};
use smithay::backend::renderer::damage::Error as DamageError;
use smithay::backend::renderer::element::utils::select_dmabuf_feedback;
use smithay::backend::renderer::element::{Kind, RenderElementStates, render_elements};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::multigpu::gbm::GbmGlesBackend;
use smithay::backend::renderer::multigpu::{GpuManager, MultiRenderer};
use smithay::backend::renderer::{ImportAll, ImportDma, ImportMem, ImportMemWl, Renderer, Texture};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::desktop::Window;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
use smithay::output::{Mode as WlMode, Output, PhysicalProperties};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{LoopHandle, RegistrationToken};
use smithay::reexports::drm::Device as _;
use smithay::reexports::drm::control::{Device as _, ModeFlags, ModeTypeFlags, connector, crtc};
use smithay::reexports::input::{self as libinput, DeviceCapability, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{DeviceFd, IsAlive, Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::with_states;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder};
use smithay::wayland::drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd};
use smithay_drm_extras::display_info;
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use ri3_config::config::{AvailableMode, OutputConfig, select_mode};

use super::cursor::CursorTheme;
use super::{Backend, CLEAR_COLOR, Screenshot};
use crate::closing::ClosingWindow;
use crate::render::{OutputElements, Scene};
use crate::state::Ri3;

/// Formats for the monitors' framebuffers, in order of preference. 8 bits per channel is what every driver
/// scans out well.
const COLOR_FORMATS: [Fourcc; 2] = [Fourcc::Argb8888, Fourcc::Abgr8888];

type GbmDrmOutputManager =
    DrmOutputManager<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;
type GbmDrmOutput = DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;
type GpuBackend = GbmGlesBackend<GlesRenderer, DrmDeviceFd>;
type UdevRenderer<'a> = MultiRenderer<'a, 'a, GpuBackend, GpuBackend>;

render_elements! {
    pub UdevElements<R> where R: ImportAll + ImportMem;
    Pointer=MemoryRenderBufferRenderElement<R>,
    PointerSurface=WaylandSurfaceRenderElement<R>,
    Scene=OutputElements<R>,
}

pub struct Udev {
    dh: DisplayHandle,
    loop_handle: LoopHandle<'static, Ri3>,
    /// Render node of the GPU that renders everything; other GPUs' monitors get copies.
    primary_gpu: DrmNode,
    gpus: GpuManager<GpuBackend>,
    devices: HashMap<DrmNode, Device>,
    /// GPUs present at startup, opened by [`Ri3::start_udev`].
    initial_devices: Vec<(u64, PathBuf)>,
    /// Connected monitors in the order they appeared (enabled or not).
    outputs: Vec<Output>,
    keyboards: Vec<libinput::Device>,
    /// Every input device, to apply `input` settings again on reload.
    input_devices: Vec<libinput::Device>,
    pub cursor_status: CursorImageStatus,
    cursor_theme: CursorTheme,
    /// Connectors that rendered since decoration buffers were last cleaned up (see [`Scene::finish_frame`]).
    rendered_since_cleanup: HashSet<OutputId>,
    libinput: Libinput,
    /// Last, so the devices are closed before the seat is given up.
    session: LibSeatSession,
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
}

/// A connected monitor.
struct Connector {
    info: connector::Info,
    output: Output,
    /// The `wl_output` global, while the monitor is enabled.
    global: Option<GlobalId>,
    /// What drives the monitor, while it is enabled.
    surface: Option<GbmDrmOutput>,
    hints: Option<BufferHints>,
    frame: FrameState,
    /// Something changed since the last frame.
    redraw: bool,
    /// Turned off through output power management: not drawn until it is turned on again.
    powered_off: bool,
    /// Clients waiting to hear when the queued frame reaches the screen (`presentation-time`).
    feedback: Option<smithay::desktop::utils::OutputPresentationFeedback>,
    /// The queued frame was drawn with the session locked: once it is on screen, this monitor is locked.
    locked_frame: bool,
}

#[derive(Debug)]
enum FrameState {
    Idle,
    /// A frame is queued; the next one can render after its vblank.
    Queued,
    /// The last frame had no damage; wait about one refresh period before trying again.
    Throttled(RegistrationToken),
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
    Queued(RenderElementStates),
    NoDamage,
}

/// Which buffers clients should allocate for a monitor (sent through linux-dmabuf).
struct BufferHints {
    /// Anything the GPU can draw from.
    render: DmabufFeedback,
    /// Preferably what the monitor can scan out directly, so a fullscreen window needs no copy at all.
    scanout: DmabufFeedback,
}

type BoxError = Box<dyn std::error::Error>;

impl Udev {
    /// Opens the seat session and starts listening to udev, libinput and session events. GPUs are opened by
    /// [`Ri3::start_udev`] once the compositor state exists.
    pub fn new(dh: &DisplayHandle, loop_handle: &LoopHandle<'static, Ri3>) -> Result<Udev, BoxError> {
        let (session, notifier) = LibSeatSession::new().map_err(|err| {
            format!(
                "could not take over the seat through libseat ({err}). Run ri3 from a text console (VT) or a \
                 display manager, with systemd-logind or seatd running"
            )
        })?;
        let seat = session.seat();
        let primary_gpu = find_primary_gpu(&seat)?;
        tracing::info!(%seat, gpu = %primary_gpu, "starting on real hardware");

        let gpus = GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High))
            .map_err(|err| format!("could not set up GPU rendering: {err}"))?;
        let udev = UdevBackend::new(&seat).map_err(|err| format!("could not talk to udev: {err}"))?;
        let initial_devices = udev.device_list().map(|(id, path)| (id, path.to_path_buf())).collect();

        let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
        libinput.udev_assign_seat(&seat).map_err(|()| format!("libinput could not use seat {seat}"))?;
        let input = LibinputInputBackend::new(libinput.clone());

        loop_handle.insert_source(input, |event, _, state| state.handle_libinput_event(event)).map_err(|e| e.error)?;
        loop_handle.insert_source(notifier, |event, _, state| state.handle_session_event(event)).map_err(|e| e.error)?;
        loop_handle.insert_source(udev, |event, _, state| state.handle_udev_event(event)).map_err(|e| e.error)?;

        Ok(Udev {
            dh: dh.clone(),
            loop_handle: loop_handle.clone(),
            session,
            libinput,
            primary_gpu,
            gpus,
            devices: HashMap::new(),
            initial_devices,
            outputs: Vec::new(),
            keyboards: Vec::new(),
            input_devices: Vec::new(),
            cursor_status: CursorImageStatus::default_named(),
            cursor_theme: CursorTheme::load(),
            rendered_since_cleanup: HashSet::new(),
        })
    }

    pub fn input_devices(&self) -> Vec<libinput::Device> {
        self.input_devices.clone()
    }

    /// Connected monitors, enabled or not, in the order they appeared.
    pub fn outputs(&self) -> Vec<Output> {
        self.outputs.clone()
    }

    pub fn is_active(&self) -> bool {
        use smithay::backend::session::Session;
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

    /// Imports a client's dmabuf on the primary GPU to check it can be used.
    pub fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        let imported = self.gpus.single_renderer(&self.primary_gpu).is_ok_and(|mut r| r.import_dmabuf(dmabuf, None).is_ok());
        if imported && dmabuf.node().is_none() {
            dmabuf.set_node(self.primary_gpu);
        }
        imported
    }

    /// Lets the GPUs prepare a client buffer before it is drawn (needed when another GPU drives the monitor).
    pub fn early_import(&mut self, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
        if let Err(err) = self.gpus.early_import(self.primary_gpu, surface) {
            tracing::debug!(?err, "early buffer import failed");
        }
    }

    /// Runs `job` with the primary GPU's renderer (screen casts).
    pub fn with_renderer<J: super::RendererJob>(&mut self, job: J) -> Result<J::Output, String> {
        let mut renderer = self.gpus.single_renderer(&self.primary_gpu).map_err(|err| err.to_string())?;
        Ok(job.run::<_, GlesTexture>(renderer.as_mut()))
    }

    /// Renders `output` offscreen on the primary GPU.
    pub fn screenshot(&mut self, scene: &mut Scene, output: &Output) -> Result<Screenshot, String> {
        let mut renderer = self.gpus.single_renderer(&self.primary_gpu).map_err(|err| err.to_string())?;
        super::capture::<_, GlesTexture>(renderer.as_mut(), scene, output)
    }

    pub fn contents_of(&mut self, window: &Window) -> Option<ClosingWindow> {
        let renderer = self.gpus.single_renderer(&self.primary_gpu).ok()?;
        ClosingWindow::take(&renderer, window)
    }

    /// Turns the monitor behind `output` on with the configured mode, or off. Returns whether it is on.
    pub fn apply_output_config(&mut self, output: &Output, config: &OutputConfig) -> bool {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return false };
        let primary_gpu = self.primary_gpu;
        let Some(device) = self.devices.get_mut(&id.node) else { return false };
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return false };
        let name = output.name();

        if config.enabled == Some(false) {
            if conn.surface.take().is_some() {
                tracing::info!(output = %name, "disabled");
            }
            if let Some(global) = conn.global.take() {
                remove_global_later(&self.dh, &self.loop_handle, global);
            }
            if let FrameState::Throttled(token) = std::mem::replace(&mut conn.frame, FrameState::Idle) {
                self.loop_handle.remove(token);
            }
            return false;
        }

        let (indices, modes) = available_modes(&conn.info);
        let Some(index) = select_mode(&modes, config.mode.as_ref()) else {
            tracing::warn!(output = %name, "the monitor reports no usable modes, leaving it off");
            return false;
        };
        if let Some(wanted) = &config.mode
            && (modes[index].width, modes[index].height) != (wanted.width, wanted.height)
        {
            let custom = if wanted.custom { " (custom modes are not supported yet)" } else { "" };
            tracing::warn!(output = %name, %wanted, "mode not available{custom}, using the preferred one");
        }
        let drm_mode = conn.info.modes()[indices[index]];
        let wl_mode = WlMode::from(drm_mode);
        let render_node = device.render_node.unwrap_or(primary_gpu);
        let mut renderer = match self.gpus.single_renderer(&render_node) {
            Ok(renderer) => renderer,
            Err(err) => {
                tracing::error!(output = %name, %err, "no renderer for this monitor");
                return false;
            }
        };
        let elements = DrmOutputRenderElements::<UdevRenderer<'_>, UdevElements<UdevRenderer<'_>>>::default();

        match conn.surface.as_mut() {
            Some(surface) => {
                if output.current_mode() != Some(wl_mode) {
                    match surface.use_mode(drm_mode, &mut renderer, &elements) {
                        Ok(()) => {
                            tracing::info!(output = %name, mode = ?drm_mode, "mode changed");
                            output.change_current_state(Some(wl_mode), None, None, None);
                            conn.redraw = true;
                        }
                        Err(err) => tracing::error!(output = %name, mode = ?drm_mode, ?err, "could not change mode"),
                    }
                }
            }
            None => {
                output.change_current_state(Some(wl_mode), None, None, None);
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
                if nvidia {
                    planes.overlay.clear();
                }
                let result = device.drm.lock().initialize_output::<_, UdevElements<UdevRenderer<'_>>>(
                    id.crtc,
                    drm_mode,
                    &[conn.info.handle()],
                    output,
                    Some(planes),
                    &mut renderer,
                    &elements,
                );
                match result {
                    Ok(surface) => {
                        tracing::info!(output = %name, mode = ?drm_mode, "enabled");
                        drop(renderer);
                        conn.hints = surface
                            .with_compositor(|c| buffer_hints(&mut self.gpus, primary_gpu, render_node, id.node, c.surface()))
                            .inspect_err(|err| tracing::warn!(output = %name, err, "no direct scanout"))
                            .ok();
                        conn.surface = Some(surface);
                        conn.global = Some(output.create_global::<Ri3>(&self.dh));
                        conn.frame = FrameState::Idle;
                        conn.redraw = true;
                    }
                    Err(err) => {
                        tracing::error!(output = %name, mode = ?drm_mode, ?err, "could not light up the monitor");
                        return false;
                    }
                }
            }
        }
        true
    }

    /// DPMS: an output that is off keeps its mode and place, but its CRTC is disabled until it draws again.
    pub fn set_output_power(&mut self, output: &Output, on: bool) {
        let Some(id) = output.user_data().get::<OutputId>().copied() else { return };
        let Some(conn) = self.connector(id) else { return };
        conn.powered_off = !on;
        let Some(surface) = conn.surface.as_mut() else { return };
        if on {
            // The next frame is drawn in full and turns the CRTC back on.
            surface.reset_buffers();
            conn.redraw = true;
        } else if let Err(err) = surface.with_compositor(|c| c.clear()) {
            tracing::warn!(output = %output.name(), ?err, "could not turn the monitor off");
        }
        if let FrameState::Throttled(token) = std::mem::replace(&mut conn.frame, FrameState::Idle) {
            self.loop_handle.remove(token);
        }
    }

    /// Whether any monitor is lit.
    pub fn any_enabled(&self) -> bool {
        self.devices.values().flat_map(|d| d.connectors.values()).any(|c| c.surface.is_some())
    }

    fn connector(&mut self, id: OutputId) -> Option<&mut Connector> {
        self.devices.get_mut(&id.node)?.connectors.get_mut(&id.crtc)
    }

    /// Renders and queues one frame for a connector, if it is idle.
    fn render(
        &mut self,
        scene: &mut Scene,
        id: OutputId,
        geometry: Rectangle<i32, Logical>,
        pointer: Point<f64, Logical>,
    ) -> RenderOutcome {
        if !self.session.is_active() {
            return RenderOutcome::Skipped;
        }
        let Udev { devices, gpus, primary_gpu, cursor_status, cursor_theme, .. } = self;
        let Some(device) = devices.get_mut(&id.node) else { return RenderOutcome::Skipped };
        let render_node = device.render_node.unwrap_or(*primary_gpu);
        let Some(conn) = device.connectors.get_mut(&id.crtc) else { return RenderOutcome::Skipped };
        let Some(surface) = conn.surface.as_mut() else { return RenderOutcome::Skipped };
        if conn.powered_off {
            return RenderOutcome::Skipped;
        }
        if !matches!(conn.frame, FrameState::Idle) {
            conn.redraw = true;
            return RenderOutcome::Skipped;
        }
        conn.redraw = false;

        let renderer = if render_node == *primary_gpu {
            gpus.single_renderer(&render_node)
        } else {
            gpus.renderer(primary_gpu, &render_node, surface.format())
        };
        let mut renderer = match renderer {
            Ok(renderer) => renderer,
            Err(err) => {
                tracing::error!(output = %conn.output.name(), %err, "no renderer");
                conn.redraw = true;
                return RenderOutcome::NoDamage;
            }
        };

        let output = conn.output.clone();
        let mut elements = pointer_elements(&mut renderer, &output, geometry, pointer, cursor_status, cursor_theme);
        elements.extend(scene.output_elements(&mut renderer, &output).into_iter().map(UdevElements::Scene));

        let (mut reset, mut failed) = (false, false);
        let outcome = match surface.render_frame(&mut renderer, &elements, CLEAR_COLOR, FrameFlags::DEFAULT) {
            Ok(result) if !result.is_empty => match surface.queue_frame(()) {
                Ok(()) => RenderOutcome::Queued(result.states),
                Err(err) => {
                    let err = SwapBuffersError::from(err);
                    (reset, failed) = (test_failed(&err), true);
                    tracing::warn!(output = %output.name(), ?err, "could not queue the frame");
                    RenderOutcome::NoDamage
                }
            },
            Ok(_) => RenderOutcome::NoDamage,
            Err(err) => {
                let err = match err {
                    RenderFrameError::PrepareFrame(err) => Some(SwapBuffersError::from(err)),
                    RenderFrameError::RenderFrame(DamageError::Rendering(err)) => Some(SwapBuffersError::from(err)),
                    _ => None,
                };
                (reset, failed) = (err.as_ref().is_some_and(test_failed), true);
                tracing::warn!(output = %output.name(), ?err, "rendering failed");
                RenderOutcome::NoDamage
            }
        };
        match &outcome {
            RenderOutcome::Queued(_) => conn.frame = FrameState::Queued,
            // Try again after the throttle period, damage or not.
            _ if failed => conn.redraw = true,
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
            }
        }
        outcome
    }
}

/// The buffer hints for a monitor driven by `surface`.
fn buffer_hints(
    gpus: &mut GpuManager<GpuBackend>,
    primary_gpu: DrmNode,
    render_node: DrmNode,
    display_node: DrmNode,
    surface: &DrmSurface,
) -> Result<BufferHints, String> {
    let mut formats_of = |node| gpus.single_renderer(node).map(|r| r.dmabuf_formats()).map_err(|err| err.to_string());
    let primary_formats = formats_of(&primary_gpu)?;
    let render_formats = formats_of(&render_node)?;
    // Only what ri3 can also draw from: a window is not always alone on the monitor.
    let drawable: FormatSet = primary_formats.iter().chain(render_formats.iter()).copied().collect();
    let planes = surface.planes().clone();
    let scanout_formats: FormatSet = surface
        .plane_info()
        .formats
        .iter()
        .copied()
        .chain(planes.overlay.into_iter().flat_map(|plane| plane.formats))
        .filter(|format| drawable.contains(format))
        .collect();
    let display = surface.device_fd().dev_id().map_err(|err| err.to_string())?;

    let builder = DmabufFeedbackBuilder::new(primary_gpu.dev_id(), primary_formats);
    let render = builder.clone().add_preference_tranche(render_node.dev_id(), TrancheFlags::Sampling, render_formats.clone(), 3..=6);
    let scanout = builder
        .add_preference_tranche(display, TrancheFlags::Scanout, scanout_formats, 4..=6)
        .add_preference_tranche(display_node.dev_id(), TrancheFlags::Sampling, render_formats, 4..=6);
    Ok(BufferHints {
        render: render.build().map_err(|err| err.to_string())?,
        scanout: scanout.build().map_err(|err| err.to_string())?,
    })
}

/// Withdraws a `wl_output` global now and destroys it a bit later, so clients binding it at this moment are not
/// disconnected for binding a dead global.
fn remove_global_later(dh: &DisplayHandle, loop_handle: &LoopHandle<'static, Ri3>, global: GlobalId) {
    dh.disable_global::<Ri3>(global.clone());
    let dh = dh.clone();
    let removal = Timer::from_duration(Duration::from_secs(5));
    let inserted = loop_handle.insert_source(removal, move |_, _, _| {
        dh.remove_global::<Ri3>(global.clone());
        TimeoutAction::Drop
    });
    if let Err(err) = inserted {
        tracing::warn!(?err, "could not schedule removing an output global");
    }
}

/// Whether a frame failed because the kernel rejected the display state.
fn test_failed(err: &SwapBuffersError) -> bool {
    matches!(err, SwapBuffersError::ContextLost(err) if matches!(err.downcast_ref::<DrmError>(), Some(DrmError::TestFailed(_))))
}

/// The primary GPU's render node: `RI3_DRM_DEVICE` (e.g. `/dev/dri/card1`) if set, else the seat's boot GPU,
/// else any GPU.
fn find_primary_gpu(seat: &str) -> Result<DrmNode, String> {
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
    /// Opens the GPUs found at startup, sets up dmabuf and lights up the monitors. Fails (so ri3 exits and the
    /// session gives the VT back) when no GPU or no monitor works.
    pub fn start_udev(&mut self) -> Result<(), BoxError> {
        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let primary_gpu = udev.primary_gpu;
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

        let Backend::Udev(udev) = &mut self.backend else { return Ok(()) };
        let renderer = udev
            .gpus
            .single_renderer(&primary_gpu)
            .map_err(|err| format!("the primary GPU {primary_gpu} cannot render: {err}"))?;
        self.shm_state.update_formats(renderer.shm_formats());
        let feedback = DmabufFeedbackBuilder::new(primary_gpu.dev_id(), renderer.dmabuf_formats())
            .build()
            .map_err(|err| format!("could not set up linux-dmabuf: {err}"))?;
        drop(renderer);
        self.dmabuf_state.create_global_with_default_feedback::<Ri3>(&self.display_handle, &feedback);

        // Explicit sync, through the display device of the GPU that renders.
        let device = udev.devices.iter().find(|(node, _)| is_primary(node.dev_id()));
        if let Some(fd) = device.map(|(_, d)| d.drm.device().device_fd()).filter(|fd| supports_syncobj_eventfd(fd)) {
            self.fences.syncobj = Some(DrmSyncobjState::new::<Ri3>(&self.display_handle, fd.clone()));
        }

        self.configure_outputs();
        let Backend::Udev(udev) = &self.backend else { return Ok(()) };
        if udev.outputs.is_empty() {
            tracing::warn!("no monitor is connected; waiting for one");
        } else if !udev.any_enabled() {
            return Err("none of the connected monitors could be lit up (see the errors above)".into());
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
        let (drm, notifier) = DrmDevice::new(fd.clone(), true).map_err(|err| format!("DRM: {err}"))?;
        let gbm = GbmDevice::new(fd).map_err(|err| format!("GBM: {err}"))?;

        let render_node = (|| -> Result<DrmNode, String> {
            let display = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|err| format!("EGL: {err}"))?;
            let egl_device = EGLDevice::device_for_display(&display).map_err(|err| format!("EGL device: {err}"))?;
            if egl_device.is_software() {
                return Err("only software rendering is available".into());
            }
            let render_node = egl_device.try_get_render_node().ok().flatten().unwrap_or(node);
            udev.gpus.as_mut().add_node(render_node, gbm.clone()).map_err(|err| format!("GLES: {err}"))?;
            Ok(render_node)
        })()
        .inspect_err(|err| tracing::warn!(%node, %err, "this GPU cannot render; its monitors are drawn by the primary GPU"))
        .ok();

        let allocator = match render_node {
            Some(_) => GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT),
            None => udev
                .devices
                .values()
                .find(|d| d.render_node == Some(udev.primary_gpu))
                .map(|d| d.drm.allocator().clone())
                .ok_or("it cannot render and the primary GPU is missing")?,
        };
        let exporter = GbmFramebufferExporter::new(gbm.clone(), render_node.into());
        let render_formats = {
            let mut renderer =
                udev.gpus.single_renderer(&render_node.unwrap_or(udev.primary_gpu)).map_err(|err| err.to_string())?;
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
            .insert_source(notifier, move |event, metadata, state| match event {
                DrmEvent::VBlank(crtc) => state.on_vblank(OutputId { node, crtc }, metadata.take()),
                DrmEvent::Error(err) => tracing::error!(%node, ?err, "DRM error"),
            })
            .map_err(|err| err.error.to_string())?;
        let device = Device { drm, scanner: DrmScanner::new(), render_node, token, connectors: HashMap::new() };
        udev.devices.insert(node, device);
        tracing::info!(%node, path = %path.display(), ?render_node, "GPU added");
        self.device_changed(node);
        Ok(())
    }

    /// Rescans a GPU's connectors and applies what changed.
    fn device_changed(&mut self, node: DrmNode) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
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
                    // E.g. the EDID arrived after the first probe: take the new mode list.
                    if let Backend::Udev(udev) = &mut self.backend
                        && let Some(conn) = udev.devices.get_mut(&node).and_then(|d| d.connectors.get_mut(&crtc))
                    {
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
        if changed {
            self.configure_outputs();
        }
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

        let display = display_info::for_connector(drm, info.handle());
        let field = |value: Option<String>| value.filter(|v| !v.is_empty()).unwrap_or_else(|| "Unknown".into());
        let make = field(display.as_ref().and_then(|d| d.make()));
        let model = field(display.as_ref().and_then(|d| d.model()));
        let serial_number = field(display.as_ref().and_then(|d| d.serial()));
        let (width_mm, height_mm) = info.size().unwrap_or((0, 0));
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (width_mm as i32, height_mm as i32).into(),
                subpixel: info.subpixel().into(),
                make,
                model,
                serial_number,
            },
        );
        for mode in info.modes() {
            output.add_mode(WlMode::from(*mode));
        }
        if let Some(preferred) = info.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)) {
            output.set_preferred(WlMode::from(*preferred));
        }
        output.user_data().insert_if_missing(|| OutputId { node, crtc });
        tracing::info!(output = %name, identifier = %crate::outputs::identifier(&output), "monitor connected");
        let conn = Connector {
            info,
            output: output.clone(),
            global: None,
            surface: None,
            hints: None,
            frame: FrameState::Idle,
            redraw: true,
            powered_off: false,
            feedback: None,
            locked_frame: false,
        };
        device.connectors.insert(crtc, conn);
        udev.outputs.push(output);
    }

    fn connector_disconnected(&mut self, node: DrmNode, info: &connector::Info, crtc: crtc::Handle) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get_mut(&node) else { return };
        let Some(conn) = device.connectors.remove(&crtc) else { return };
        tracing::info!(output = %conn.output.name(), connector = ?info.handle(), "monitor disconnected");
        if let Some(global) = conn.global {
            remove_global_later(&udev.dh, &self.loop_handle, global);
        }
        if let FrameState::Throttled(token) = conn.frame {
            self.loop_handle.remove(token);
        }
        udev.outputs.retain(|o| o != &conn.output);
        udev.rendered_since_cleanup.remove(&OutputId { node, crtc });
        conn.output.leave_all();
        self.space.unmap_output(&conn.output);
    }

    fn device_removed(&mut self, node: DrmNode) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(device) = udev.devices.get(&node) else { return };
        let connectors: Vec<(connector::Info, crtc::Handle)> =
            device.scanner.crtcs().map(|(info, crtc)| (info.clone(), crtc)).collect();
        for (info, crtc) in connectors {
            self.connector_disconnected(node, &info, crtc);
        }
        let Backend::Udev(udev) = &mut self.backend else { return };
        if let Some(device) = udev.devices.remove(&node) {
            if let Some(render_node) = device.render_node {
                udev.gpus.as_mut().remove_node(&render_node);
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
                if let Ok(node) = DrmNode::from_dev_id(device_id) {
                    self.device_changed(node);
                }
            }
            UdevEvent::Removed { device_id } => {
                if let Ok(node) = DrmNode::from_dev_id(device_id) {
                    self.device_removed(node);
                }
            }
        }
    }

    fn handle_libinput_event(&mut self, mut event: InputEvent<LibinputInputBackend>) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        match &mut event {
            InputEvent::DeviceAdded { device } => {
                if device.has_capability(DeviceCapability::Keyboard) {
                    if let Some(keyboard) = self.seat.get_keyboard() {
                        device.led_update(keyboard.led_state().into());
                    }
                    udev.keyboards.push(device.clone());
                }
                udev.input_devices.push(device.clone());
                let device = device.clone();
                self.configure_input_device(device);
            }
            InputEvent::DeviceRemoved { device } => {
                udev.keyboards.retain(|k| k != device);
                udev.input_devices.retain(|k| k != device);
            }
            InputEvent::Keyboard { event } => {
                use smithay::backend::input::Event;
                let device = event.device();
                self.keyboard_device_used(device.sysname());
            }
            _ => {}
        }
        self.process_input_event(event);
    }

    fn handle_session_event(&mut self, event: SessionEvent) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        match event {
            SessionEvent::PauseSession => {
                tracing::info!("session paused (another VT is active)");
                udev.libinput.suspend();
                for device in udev.devices.values_mut() {
                    device.drm.pause();
                    for conn in device.connectors.values_mut() {
                        if let FrameState::Throttled(token) = std::mem::replace(&mut conn.frame, FrameState::Idle) {
                            self.loop_handle.remove(token);
                        }
                    }
                }
                self.arm_hidden_frames();
                self.confirm_lock();
            }
            SessionEvent::ActivateSession => {
                tracing::info!("session resumed");
                if let Err(err) = udev.libinput.resume() {
                    tracing::error!(?err, "could not resume input");
                }
                for (node, device) in &mut udev.devices {
                    // Start from a clean state: the other DRM master (X, another compositor, the console) may have
                    // left any CRTC set up, including ones ri3 does not drive. Costs one modeset.
                    if let Err(err) = device.drm.lock().activate(true) {
                        tracing::error!(%node, %err, "could not reactivate the GPU");
                    }
                    for conn in device.connectors.values_mut() {
                        conn.frame = FrameState::Idle;
                        conn.redraw = true;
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
                self.needs_redraw = true;
            }
        }
    }

    /// Renders every idle connector that has something new. Runs after each event loop dispatch.
    pub fn udev_render_pending(&mut self) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let mark_all = std::mem::take(&mut self.needs_redraw);
        let mut ready = Vec::new();
        for (&node, device) in &mut udev.devices {
            for (&crtc, conn) in &mut device.connectors {
                conn.redraw |= mark_all;
                if conn.redraw && conn.surface.is_some() && matches!(conn.frame, FrameState::Idle) {
                    ready.push(OutputId { node, crtc });
                }
            }
        }
        for id in ready {
            self.render_connector(id);
        }
    }

    fn render_connector(&mut self, id: OutputId) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(output) = udev.connector(id).map(|c| c.output.clone()) else { return };
        let Some(geometry) = self.space.output_geometry(&output) else { return };
        let pointer = self.seat.get_pointer().map(|p| p.current_location()).unwrap_or_default();

        let (mut scene, backend) = self.scene();
        let Backend::Udev(udev) = backend else { return };
        let outcome = udev.render(&mut scene, id, geometry, pointer);
        if !matches!(outcome, RenderOutcome::Skipped) {
            // Decoration and text buffers not used for a while are dropped once every lit monitor drew a frame.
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
            RenderOutcome::Skipped => {}
            RenderOutcome::Queued(states) => {
                let feedback = self.take_presentation_feedback(&output, &states);
                self.send_buffer_hints(id, &output, &states);
                let locked = self.lock.locked;
                if let Backend::Udev(udev) = &mut self.backend
                    && let Some(conn) = udev.connector(id)
                {
                    conn.feedback = Some(feedback);
                    conn.locked_frame = locked;
                }
                self.screencopy_frame_done(&output);
                self.send_frame_callbacks(&output);
            }
            RenderOutcome::NoDamage => {
                // The monitor already shows this picture.
                if self.lock.locked {
                    self.lock_frame_done(&output);
                }
                self.send_frame_callbacks(&output);
                let refresh = output.current_mode().map_or(60_000, |m| m.refresh.max(1000));
                let period = Duration::from_micros(1_000_000_000 / refresh as u64);
                let token = self
                    .loop_handle
                    .insert_source(Timer::from_duration(period), move |_, _, state| {
                        state.on_throttle_done(id);
                        TimeoutAction::Drop
                    })
                    .ok();
                let Backend::Udev(udev) = &mut self.backend else { return };
                if let (Some(conn), Some(token)) = (udev.connector(id), token) {
                    conn.frame = FrameState::Throttled(token);
                }
            }
        }
    }

    /// Tells clients shown on `output` which buffers work best: scanout-capable ones for a window that could
    /// skip ri3's rendering, drawable ones for all others. Clients hear about changes only.
    fn send_buffer_hints(&self, id: OutputId, output: &Output, states: &RenderElementStates) {
        let Backend::Udev(udev) = &self.backend else { return };
        let conn = udev.devices.get(&id.node).and_then(|d| d.connectors.get(&id.crtc));
        let Some(hints) = conn.and_then(|c| c.hints.as_ref()) else { return };
        for window in self.space.elements() {
            if self.space.outputs_for_element(window).contains(output) {
                window.send_dmabuf_feedback(output, |_, _| Some(output.clone()), |surface, _| {
                    select_dmabuf_feedback(surface, states, &hints.render, &hints.scanout)
                });
            }
        }
    }

    /// A frame reached the monitor at `time` (the kernel's timestamp of the vblank).
    fn on_vblank(&mut self, id: OutputId, metadata: Option<DrmEventMetadata>) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(conn) = udev.connector(id) else { return };
        if let Some(surface) = conn.surface.as_mut()
            && let Err(err) = surface.frame_submitted()
        {
            tracing::warn!(output = %conn.output.name(), ?err, "frame was not presented");
            conn.redraw = true;
        }
        conn.frame = FrameState::Idle;
        let (feedback, output, redraw) = (conn.feedback.take(), conn.output.clone(), conn.redraw);
        let locked = std::mem::take(&mut conn.locked_frame);
        if let Some(feedback) = feedback {
            let vblank = metadata.and_then(|m| match m.time {
                DrmEventTime::Monotonic(time) => Some((time.into(), m.sequence)),
                DrmEventTime::Realtime(_) => None,
            });
            self.presented(&output, feedback, vblank);
        }
        if locked {
            self.lock_frame_done(&output);
        }
        if redraw {
            self.render_connector(id);
        }
    }

    fn on_throttle_done(&mut self, id: OutputId) {
        let Backend::Udev(udev) = &mut self.backend else { return };
        let Some(conn) = udev.connector(id) else { return };
        if matches!(conn.frame, FrameState::Throttled(_)) {
            conn.frame = FrameState::Idle;
        }
        if conn.redraw {
            self.render_connector(id);
        }
    }

    /// Frame callbacks for what is on `output`, plus hidden windows (on the first output's pace) and the
    /// client's cursor.
    fn send_frame_callbacks(&mut self, output: &Output) {
        let time = self.start_time.elapsed();
        let throttle = Some(Duration::ZERO);
        self.send_output_frames(output);
        if self.space.outputs().next() == Some(output) {
            self.send_hidden_frames();
        }
        if let Backend::Udev(udev) = &self.backend
            && let CursorImageStatus::Surface(surface) = &udev.cursor_status
            && surface.is_alive()
        {
            send_frames_surface_tree(surface, output, time, throttle, |_, _| Some(output.clone()));
        }
    }
}
