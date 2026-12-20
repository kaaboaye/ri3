//! Outputs without a screen, drawn by the CPU (pixman) or by a GPU through its render node. For tests,
//! benchmarks and machines without a monitor. Tests can plug in and unplug outputs at runtime and give them other
//! modes ([`Headless::plug`], `tests/fuzz/outputs.py`), as monitors on real hardware come and go.

use std::fs::File;
use std::path::{Path, PathBuf};

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::GbmDevice;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesTexture;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::backend::renderer::{Bind, ImportAll, ImportMem, Offscreen, Renderer, Texture};
use smithay::desktop::{Space, Window};
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::reexports::pixman;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::backend::GlobalId;
use smithay::utils::{DeviceFd, Physical, Rectangle, Transform};

use super::gpu::Gpus;
use super::record::{self, Recording};
use super::{CLEAR_COLOR, RendererJob};
use ri3_config::config::OutputConfig;
use crate::frames::frame_time;
use crate::render::Scene;
use crate::state::Ri3;

/// Names a directory where the CPU draws its outputs into files, `HEADLESS-1` and so on: rows of BGRX pixels without
/// anything around them. Other programs can watch the screen there without asking ri3 (`tests/perf/latency.py`).
const FRAMEBUFFERS_ENV: &str = "RI3_HEADLESS_FRAMEBUFFERS";

/// Names a file where the backend keeps the monitors that are plugged in, a `NAME WIDTHxHEIGHT SERIAL` line each, and
/// starts with them if it is there: after a restart under ri3-session the same monitors are there, as on real hardware
/// (`tests/fuzz/outputs.py`).
const MONITORS_ENV: &str = "RI3_HEADLESS_MONITORS";

pub struct Headless {
    /// The connected outputs, also the disabled ones.
    outputs: Vec<Output>,
    /// The `wl_output` global of each output, while it is enabled.
    globals: Vec<Option<GlobalId>>,
    painter: Painter,
    dh: DisplayHandle,
    loop_handle: LoopHandle<'static, Ri3>,
}

enum Painter {
    Cpu {
        renderer: PixmanRenderer,
        format: Fourcc,
        screens: Vec<Screen<pixman::Image<'static, 'static>>>,
        /// One per screen, when recording (the outputs there from the start).
        recordings: Vec<Option<Recording>>,
    },
    Gpu { gpus: Box<Gpus>, device: DrmDeviceFd, screens: Vec<Screen<GlesTexture>> },
}

/// What an output shows.
struct Screen<B> {
    buffer: B,
    damage_tracker: OutputDamageTracker,
    /// The buffer holds a complete previous frame.
    rendered_once: bool,
}

impl<B> Screen<B> {
    fn create<R: Offscreen<B>>(renderer: &mut R, outputs: &[Output], format: Fourcc) -> Result<Vec<Screen<B>>, String> {
        outputs.iter().map(|output| Screen::create_one(renderer, output, format)).collect()
    }

    fn create_one<R: Offscreen<B>>(renderer: &mut R, output: &Output, format: Fourcc) -> Result<Screen<B>, String> {
        let buffer = renderer.create_buffer(format, size(output).into()).map_err(|err| format!("{err:?}"))?;
        Ok(Screen::new(output, buffer))
    }

    fn new(output: &Output, buffer: B) -> Screen<B> {
        Screen { buffer, damage_tracker: OutputDamageTracker::from_output(output), rendered_once: false }
    }

    /// Draws the output. Returns the damaged physical rectangles, or `None` if nothing changed.
    fn render<R>(&mut self, renderer: &mut R, scene: &mut Scene, output: &Output) -> Option<Vec<Rectangle<i32, Physical>>>
    where
        R: Renderer + ImportAll + ImportMem + Bind<B>,
        R::TextureId: Send + Clone + Texture + 'static,
    {
        let elements = scene.output_elements(renderer, output);
        let Ok(mut framebuffer) = renderer.bind(&mut self.buffer) else { return None };
        // The buffer keeps the previous frame, so only damaged regions need repainting.
        let age = if self.rendered_once { 1 } else { 0 };
        match self.damage_tracker.render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR) {
            Ok(result) => {
                self.rendered_once = true;
                result.damage.cloned()
            }
            Err(err) => {
                tracing::warn!(?err, output = output.name(), "render failed");
                None
            }
        }
    }
}

impl Headless {
    pub fn new(
        dh: &DisplayHandle,
        loop_handle: &LoopHandle<'static, Ri3>,
        space: &mut Space<Window>,
        sizes: &[(i32, i32)],
        gpu: bool,
    ) -> Result<Headless, Box<dyn std::error::Error>> {
        let monitors = saved_monitors().unwrap_or_else(|| {
            sizes.iter().enumerate().map(|(i, &size)| (format!("HEADLESS-{}", i + 1), size, String::new())).collect()
        });
        let mut outputs = Vec::new();
        let mut globals = Vec::new();
        let mut x = 0;
        for (name, (w, h), serial) in monitors {
            let output = new_output(&name, (w, h), &serial);
            output.change_current_state(None, None, None, Some((x, 0).into()));
            globals.push(Some(output.create_global::<Ri3>(dh)));
            space.map_output(&output, (x, 0));
            outputs.push(output);
            x += w;
        }
        let painter = if gpu {
            let path = render_node_path().ok_or("no GPU render node in /dev/dri")?;
            let (mut gpus, device) = open_gpu(&path).map_err(|err| format!("{}: {err}", path.display()))?;
            let screens = Screen::create(&mut gpus.renderer(gpus.primary)?, &outputs, Fourcc::Abgr8888)?;
            Painter::Gpu { gpus: Box::new(gpus), device, screens }
        } else {
            let mut renderer = PixmanRenderer::new()?;
            let record_dir = std::env::var_os(record::ENV);
            // A recording is BGRX, as the shared framebuffers are.
            let format = if record_dir.is_some() { Fourcc::Xrgb8888 } else { Fourcc::Abgr8888 };
            let recordings = outputs
                .iter()
                .map(|output| record_dir.as_ref().map(|dir| Recording::open(Path::new(dir), &output.name())).transpose())
                .collect::<Result<_, String>>()?;
            let screens = match std::env::var_os(FRAMEBUFFERS_ENV) {
                Some(dir) => outputs
                    .iter()
                    .map(|output| Ok(Screen::new(output, shared_framebuffer(&Path::new(&dir).join(output.name()), size(output))?)))
                    .collect::<Result<_, String>>()?,
                None => Screen::create(&mut renderer, &outputs, format)?,
            };
            Painter::Cpu { renderer, format, screens, recordings }
        };
        let headless = Headless { outputs, globals, painter, dh: dh.clone(), loop_handle: loop_handle.clone() };
        headless.save_monitors();
        Ok(headless)
    }

    /// See [`MONITORS_ENV`].
    fn save_monitors(&self) {
        let Some(path) = std::env::var_os(MONITORS_ENV) else { return };
        let lines: String = self
            .outputs
            .iter()
            .map(|o| {
                let (w, h) = o.preferred_mode().map_or((0, 0), |m| (m.size.w, m.size.h));
                format!("{} {w}x{h} {}\n", o.name(), o.physical_properties().serial_number)
            })
            .collect();
        if let Err(err) = std::fs::write(&path, lines) {
            tracing::warn!(%err, path = %Path::new(&path).display(), "could not note the headless monitors");
        }
    }

    /// Connects a monitor of `size` called `name` (a new one, or one unplugged before) and makes its `wl_output`. The
    /// layout learns of it from [`Ri3::configure_outputs`].
    pub fn plug(&mut self, name: &str, size: (i32, i32), serial: &str) -> Result<Output, String> {
        if self.outputs.iter().any(|o| o.name() == name) {
            return Err(format!("{name} is connected already"));
        }
        if size.0 <= 0 || size.1 <= 0 {
            return Err(format!("no monitor is {}x{}", size.0, size.1));
        }
        let output = new_output(name, size, serial);
        match &mut self.painter {
            Painter::Cpu { renderer, format, screens, recordings } => {
                let screen = match std::env::var_os(FRAMEBUFFERS_ENV) {
                    Some(dir) => Screen::new(&output, shared_framebuffer(&Path::new(&dir).join(name), size)?),
                    None => Screen::create_one(renderer, &output, *format)?,
                };
                screens.push(screen);
                recordings.push(None);
            }
            Painter::Gpu { gpus, screens, .. } => {
                let mut renderer = gpus.renderer(gpus.primary).map_err(|err| err.to_string())?;
                screens.push(Screen::create_one(&mut renderer, &output, Fourcc::Abgr8888)?);
            }
        }
        self.globals.push(Some(output.create_global::<Ri3>(&self.dh)));
        self.outputs.push(output.clone());
        self.save_monitors();
        Ok(output)
    }

    /// Disconnects the output called `name` and takes its `wl_output` away.
    pub fn unplug(&mut self, name: &str) -> Option<Output> {
        let index = self.outputs.iter().position(|o| o.name() == name)?;
        match &mut self.painter {
            Painter::Cpu { screens, recordings, .. } => {
                screens.remove(index);
                recordings.remove(index);
            }
            Painter::Gpu { screens, .. } => {
                screens.remove(index);
            }
        }
        if let Some(global) = self.globals.remove(index) {
            super::remove_global_later(&self.dh, &self.loop_handle, global);
        }
        let output = self.outputs.remove(index);
        self.save_monitors();
        Some(output)
    }

    /// Applies the mode the config asks for (any size: a headless output has every mode) and enables or disables the
    /// output, which has a `wl_output` only while enabled, as a monitor on real hardware. Returns whether it is enabled.
    pub fn apply_output_config(&mut self, output: &Output, config: &OutputConfig) -> bool {
        let Some(index) = self.outputs.iter().position(|o| o == output) else { return false };
        if config.enabled == Some(false) {
            if let Some(global) = self.globals[index].take() {
                super::remove_global_later(&self.dh, &self.loop_handle, global);
            }
            return false;
        }
        let wanted = match config.mode {
            Some(mode) if mode.width > 0 && mode.height > 0 => Some((mode.width, mode.height)),
            _ => output.preferred_mode().map(|m| (m.size.w, m.size.h)),
        };
        if let Some(wanted) = wanted.filter(|&w| w != size(output)) {
            let refresh = config.mode.and_then(|m| m.refresh).unwrap_or(60_000);
            let mode = Mode { size: wanted.into(), refresh };
            output.add_mode(mode);
            output.change_current_state(Some(mode), None, None, None);
            let screen = match &mut self.painter {
                Painter::Cpu { renderer, format, screens, .. } => match std::env::var_os(FRAMEBUFFERS_ENV) {
                    Some(dir) => shared_framebuffer(&Path::new(&dir).join(output.name()), wanted)
                        .map(|buffer| screens[index] = Screen::new(output, buffer)),
                    None => Screen::create_one(renderer, output, *format).map(|screen| screens[index] = screen),
                },
                Painter::Gpu { gpus, screens, .. } => gpus
                    .renderer(gpus.primary)
                    .map_err(|err| err.to_string())
                    .and_then(|mut renderer| Screen::create_one(&mut renderer, output, Fourcc::Abgr8888))
                    .map(|screen| screens[index] = screen),
            };
            match screen {
                Ok(()) => tracing::info!(output = %output.name(), mode = ?wanted, "mode changed"),
                Err(err) => tracing::error!(output = %output.name(), %err, "could not change mode"),
            }
        }
        self.globals[index].get_or_insert_with(|| output.create_global::<Ri3>(&self.dh));
        true
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.outputs.clone()
    }

    pub fn is_cpu(&self) -> bool {
        matches!(self.painter, Painter::Cpu { .. })
    }

    /// Already-rendered CPU framebuffer for `output`, once at least one frame has been drawn.
    pub fn framebuffer(&self, output: &Output) -> Option<&pixman::Image<'static, 'static>> {
        let Painter::Cpu { screens, .. } = &self.painter else { return None };
        let index = self.outputs.iter().position(|o| o == output)?;
        let screen = screens.get(index)?;
        screen.rendered_once.then_some(&screen.buffer)
    }

    /// Draws all outputs. Returns whether any picture changed and the primary output's physical damage rects.
    pub fn render(&mut self, scene: &mut Scene) -> (bool, Vec<Rectangle<i32, Physical>>) {
        let mut changed = false;
        let mut primary_damage = Vec::new();
        match &mut self.painter {
            Painter::Cpu { renderer, screens, recordings, .. } => {
                for (index, ((screen, output), recording)) in
                    screens.iter_mut().zip(&self.outputs).zip(recordings).enumerate()
                {
                    if let Some(damage) = screen.render(renderer, scene, output) {
                        changed = true;
                        if index == 0 {
                            primary_damage = damage;
                        }
                        record(recording, &screen.buffer);
                    }
                }
            }
            Painter::Gpu { gpus, screens, .. } => {
                let Ok(mut renderer) = gpus.renderer(gpus.primary) else { return (false, Vec::new()) };
                for (index, (screen, output)) in screens.iter_mut().zip(&self.outputs).enumerate() {
                    if let Some(damage) = screen.render(&mut renderer, scene, output) {
                        changed = true;
                        if index == 0 {
                            primary_damage = damage;
                        }
                    }
                }
            }
        }
        (changed, primary_damage)
    }

    pub fn with_renderer<J: RendererJob>(&mut self, job: J) -> Result<J::Output, String> {
        match &mut self.painter {
            Painter::Cpu { renderer, .. } => Ok(job.run::<_, pixman::Image<'static, 'static>>(renderer)),
            Painter::Gpu { gpus, .. } => gpus.with_renderer(job),
        }
    }

    pub fn gpus(&mut self) -> Option<&mut Gpus> {
        match &mut self.painter {
            Painter::Cpu { .. } => None,
            Painter::Gpu { gpus, .. } => Some(gpus),
        }
    }

    /// The GPU's device, if a GPU draws.
    pub fn gpu_device(&self) -> Option<DrmDeviceFd> {
        match &self.painter {
            Painter::Cpu { .. } => None,
            Painter::Gpu { device, .. } => Some(device.clone()),
        }
    }
}

/// Adds the picture just drawn to the output's recording, if there is one. A failure ends the recording.
fn record(recording: &mut Option<Recording>, image: &pixman::Image<'static, 'static>) {
    let Some(recorder) = recording else { return };
    let (width, height, stride) = (image.width(), image.height(), image.stride());
    // Safety: the image's own pixels, `stride * height` bytes of them, which nobody draws into while we read them.
    let pixels = unsafe { std::slice::from_raw_parts(image.data().cast::<u8>(), stride * height) };
    if let Err(err) = recorder.add(frame_time(), (width as u32, height as u32), stride as u32, pixels) {
        tracing::warn!(%err, "recording failed, stopped");
        *recording = None;
    }
}

/// A monitor: its name, its size and its serial number.
type Monitor = (String, (i32, i32), String);

/// The monitors in the file [`MONITORS_ENV`] names, if it does and the file is there: none if all were unplugged.
fn saved_monitors() -> Option<Vec<Monitor>> {
    let text = std::fs::read_to_string(std::env::var_os(MONITORS_ENV)?).ok()?;
    let monitors = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let name = parts.next()?.to_string();
            let (w, h) = parts.next()?.split_once('x')?;
            Some((name, (w.parse().ok()?, h.parse().ok()?), parts.next().unwrap_or("").to_string()))
        })
        .collect();
    Some(monitors)
}

/// A headless monitor that can show `size`, and shows it.
fn new_output(name: &str, (w, h): (i32, i32), serial: &str) -> Output {
    let properties = PhysicalProperties {
        size: (0, 0).into(),
        subpixel: Subpixel::Unknown,
        make: "ri3".into(),
        model: "headless".into(),
        serial_number: serial.into(),
    };
    let output = Output::new(name.to_string(), properties);
    let mode = Mode { size: (w, h).into(), refresh: 60_000 };
    output.add_mode(mode);
    output.change_current_state(Some(mode), Some(Transform::Normal), None, None);
    output.set_preferred(mode);
    output
}

/// An output's size in pixels.
fn size(output: &Output) -> (i32, i32) {
    output.current_mode().map(|mode| (mode.size.w, mode.size.h)).unwrap_or_default()
}

/// An image whose pixels are the contents of a new file.
fn shared_framebuffer(path: &Path, (width, height): (i32, i32)) -> Result<pixman::Image<'static, 'static>, String> {
    use rustix::mm::{MapFlags, ProtFlags, mmap};
    let failed = |err: &dyn std::fmt::Display| format!("{}: {err}", path.display());
    let stride = width as usize * 4;
    let len = stride * height as usize;
    let file = File::options().read(true).write(true).create(true).truncate(true).open(path).map_err(|err| failed(&err))?;
    file.set_len(len as u64).map_err(|err| failed(&err))?;
    // Safety: a fresh mapping as large as the image says, and never unmapped.
    unsafe {
        let pixels = mmap(std::ptr::null_mut(), len, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &file, 0)
            .map_err(|err| failed(&err))?;
        pixman::Image::from_raw_mut(pixman::FormatCode::X8R8G8B8, width as usize, height as usize, pixels.cast(), stride, false)
            .map_err(|_| failed(&"pixman does not take it"))
    }
}

/// The first GPU's render node, or the one `RI3_DRM_DEVICE` names.
fn render_node_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RI3_DRM_DEVICE") {
        return Some(path.into());
    }
    let is_render_node = |path: &PathBuf| path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"));
    std::fs::read_dir("/dev/dri").ok()?.filter_map(|entry| Some(entry.ok()?.path())).filter(is_render_node).min()
}

fn open_gpu(path: &Path) -> Result<(Gpus, DrmDeviceFd), String> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|err| err.to_string())?;
    let device = DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(file)));
    let node = DrmNode::from_path(path).map_err(|err| err.to_string())?;
    let gbm = GbmDevice::new(device.clone()).map_err(|err| format!("GBM: {err}"))?;
    let mut gpus = Gpus::new(node)?;
    gpus.add(node, gbm)?;
    Ok((gpus, device))
}
