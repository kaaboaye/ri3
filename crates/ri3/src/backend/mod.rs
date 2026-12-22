//! Display backends: where outputs come from and how they are drawn.

pub mod counts;
pub mod cursor;
pub mod gpu;
pub mod headless;
pub mod nested;
mod missed_input;
mod nested_frames;
mod pace;
mod record;
pub(crate) mod tearing;
pub mod seat;
mod takeover;
pub mod udev;
pub mod winit;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::{
    Bind, ExportMem, ImportAll, ImportMem, Offscreen, Renderer, RendererSuper, Texture,
};
use ri3_config::config::OutputConfig;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::desktop::Window;
use smithay::input::keyboard::LedState;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::backend::renderer::element::RenderElement;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement};
use smithay::utils::{Buffer, Physical, Point, Rectangle, Size, Transform};
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, import_surface, release_pending_shm_buffer};
use smithay::backend::renderer::{BufferType, buffer_type};
use smithay::wayland::compositor::{
    BufferAssignment, SurfaceAttributes, TraversalAction, get_role, is_sync_subsurface, with_states,
    with_surface_tree_upward,
};
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};
use smithay::wayland::seat::CURSOR_IMAGE_ROLE;
use smithay::wayland::selection::data_device::DND_ICON_ROLE;

use crate::closing::ClosingWindow;
use crate::render::Scene;
use crate::state::Ri3;

/// Background behind all windows.
pub const CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

#[allow(clippy::large_enum_variant, reason = "there is one backend per process")]
pub enum Backend {
    Headless(headless::Headless),
    Nested(Box<nested::Nested>),
    Winit(Box<winit::WinitBackend>),
    Udev(Box<udev::Udev>),
}

impl Backend {
    /// Draws all outputs. Returns whether the picture changed and the primary output's physical damage rects
    /// (empty when unknown, e.g. Winit, or when nothing changed).
    pub fn render(&mut self, scene: &mut Scene) -> (bool, Vec<Rectangle<i32, Physical>>) {
        let (changed, damage) = match self {
            Backend::Headless(b) => b.render(scene),
            Backend::Nested(b) => {
                let damage = b.render(scene);
                (!damage.is_empty(), damage)
            }
            Backend::Winit(b) => {
                b.render(scene);
                (true, Vec::new())
            }
            // Monitors render on their own schedule, see `Ri3::udev_render_pending`.
            Backend::Udev(_) => return (false, Vec::new()),
        };
        scene.finish_frame();
        (changed, damage)
    }

    /// Renders `output` offscreen and returns its pixels: the picture as the user sees it, whatever the output's
    /// rotation.
    pub fn screenshot(&mut self, scene: &mut Scene, output: &Output) -> Result<Screenshot, String> {
        let mode = output.current_mode().ok_or("output has no mode")?;
        self.screenshot_of(scene, output, Rectangle::from_size(output.current_transform().transform_size(mode.size)))
    }

    /// Like [`Backend::screenshot`], but only some of its pixels.
    pub fn screenshot_of(
        &mut self,
        scene: &mut Scene,
        output: &Output,
        region: Rectangle<i32, Physical>,
    ) -> Result<Screenshot, String> {
        struct Job<'a, 'b>(&'a mut Scene<'b>, &'a Output, Rectangle<i32, Physical>);
        impl RendererJob for Job<'_, '_> {
            type Output = Result<Screenshot, String>;
            fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) -> Self::Output {
                capture(renderer, self.0, self.1, self.2)
            }
        }
        self.with_renderer(Job(scene, output, region))?
    }

    pub fn outputs(&self) -> Vec<Output> {
        match self {
            Backend::Headless(b) => b.outputs(),
            Backend::Nested(b) => vec![b.output().clone()],
            Backend::Winit(b) => vec![b.output().clone()],
            Backend::Udev(b) => b.outputs(),
        }
    }

    /// Whether `output` renders into a persistent CPU framebuffer readable via [`Self::cpu_framebuffer`].
    pub fn has_cpu_framebuffer(&self, output: &Output) -> bool {
        output.current_transform() == Transform::Normal
            && match self {
                Backend::Nested(b) => b.output() == output,
                Backend::Headless(b) => b.is_cpu(),
                _ => false,
            }
    }

    /// Direct access to the already-rendered CPU framebuffer of `output`, avoiding an offscreen re-render.
    pub fn cpu_framebuffer(&self, output: &Output) -> Option<&smithay::reexports::pixman::Image<'static, 'static>> {
        if output.current_transform() != Transform::Normal {
            return None;
        }
        match self {
            Backend::Nested(b) if b.output() == output => b.framebuffer(),
            Backend::Headless(b) => b.framebuffer(output),
            _ => None,
        }
    }

    /// Puts an output into the configured state where the backend controls it (mode, on/off). Returns whether
    /// the output is on.
    pub fn apply_output_config(&mut self, output: &Output, config: &OutputConfig) -> bool {
        match self {
            Backend::Udev(b) => b.apply_output_config(output, config),
            Backend::Headless(b) => b.apply_output_config(output, config),
            _ => config.enabled != Some(false),
        }
    }

    /// Turns a monitor's display off or on (DPMS) without changing the layout. Only real monitors have one.
    /// Returns whether the output still has to be set up, by [`Ri3::configure_outputs`].
    pub fn set_output_power(&mut self, output: &Output, on: bool) -> bool {
        match self {
            Backend::Udev(b) => b.set_output_power(output, on),
            _ => false,
        }
    }

    /// How many entries each gamma ramp of the output has. Only real monitors have them.
    pub fn gamma_size(&self, output: &Output) -> Option<u32> {
        match self {
            Backend::Udev(b) => Some(b.gamma_size(output)),
            _ => None,
        }
    }

    /// Gives the output these gamma ramps (red, green, blue), or linear ones. Returns whether it has them now.
    pub fn set_gamma(&mut self, output: &Output, ramps: Option<&[u16]>) -> bool {
        match self {
            Backend::Udev(b) => b.set_gamma(output, ramps),
            _ => ramps.is_none(),
        }
    }

    /// Switches to another virtual terminal (only when ri3 owns the seat).
    pub fn change_vt(&mut self, vt: i32) {
        if let Backend::Udev(b) = self {
            b.change_vt(vt);
        }
    }

    /// Whether the outputs are ri3's to draw on; not while another virtual terminal is active.
    pub fn is_active(&self) -> bool {
        match self {
            Backend::Udev(b) => b.is_active(),
            _ => true,
        }
    }

    /// Whether damaging `output` will render a frame (active VT, powered-on monitor).
    pub fn output_will_render(&self, output: &Output) -> bool {
        match self {
            Backend::Udev(b) => b.output_will_render(output),
            _ => true,
        }
    }

    /// Whether ri3 draws the pointer itself, so moving it changes the picture.
    pub fn draws_pointer(&self) -> bool {
        matches!(self, Backend::Udev(_))
    }

    /// The pointer image clients asked for; only backends that draw the pointer care.
    pub fn set_cursor(&mut self, image: CursorImageStatus) {
        if let Backend::Udev(b) = self {
            b.cursor_status = image;
        }
    }

    pub fn update_leds(&mut self, leds: LedState) {
        if let Backend::Udev(b) = self {
            b.update_leds(leds);
        }
    }

    /// Called on surface commits before the buffer is used.
    pub fn early_import(&mut self, surface: &WlSurface) {
        if let Some(gpus) = self.gpus() {
            gpus.early_import(surface);
        }
    }

    /// Whether clients may get their shared memory buffers back as soon as ri3 has a copy of them (see
    /// [`release_shm`]). Not after a restart while a GPU that renders for its own monitors is still to draw their first
    /// picture ([`Ri3::show_first_picture`]): it reads the clients' buffers itself, the primary GPU's copy is of no use
    /// to it.
    pub fn releases_shm_early(&self) -> bool {
        match self {
            Backend::Udev(b) => !b.keep_pictures || b.primary_draws_all(),
            _ => true,
        }
    }

    /// Whether a window's new size that its layout holds back is copied while the layout waits for other windows
    /// ([`Self::release_held_shm_buffer`]). Where the GPU draws: a buffer of another size takes a new texture whenever
    /// it is copied. Not where the processor draws (pixman): there the copy of another size takes the memory of the
    /// copy the window showed, once the layout is shown and nothing shows that anymore. Made while that is still shown,
    /// it took new memory: ri3 had up to 950 more page faults and 1 ms more of the processor's time for a layout that
    /// opens or closes a window (`latency.py`), and the picture was finished no sooner.
    pub fn copies_new_sizes_early(&self) -> bool {
        match self {
            Backend::Headless(b) => !b.is_cpu(),
            Backend::Nested(_) => false,
            Backend::Winit(_) | Backend::Udev(_) => true,
        }
    }

    /// Copies what a surface and its synchronized subsurfaces just committed in shared memory into the renderer's
    /// textures (only the damage), and gives the client those buffers back at once instead of when it commits the
    /// next ones (see [`release_shm`]). Hidden windows too: weston and wlroots copy only what they draw, but a window
    /// that draws while hidden (a terminal with output on another workspace) then takes a new buffer for each picture.
    /// Two such terminals printing five lines a second cost the whole desktop twice as much that way (in 10 s 275 M
    /// instructions against 140 M, 19800 page faults against 70), ri3 itself too (38 M against 18 M: it maps and
    /// unmaps their new pools); the copies take ri3 0.2 ms a second more.
    ///
    /// Not surfaces without a role yet (a client attaches and commits a pointer image before `wl_pointer.set_cursor`
    /// names it), nor pointer images and drag icons: a monitor may show those from the client's buffer (cursor plane).
    pub fn release_shm_buffers(&mut self, surface: &WlSurface) {
        if is_sync_subsurface(surface) || !self.releases_shm_early() {
            return;
        }
        if get_role(surface).is_none_or(|role| role == CURSOR_IMAGE_ROLE || role == DND_ICON_ROLE) {
            return;
        }
        struct Job<'a>(&'a WlSurface);
        impl RendererJob for Job<'_> {
            type Output = ();
            fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) {
                release_shm(renderer, self.0);
            }
        }
        let _ = self.with_renderer(Job(surface));
    }

    /// Copies the shared memory buffer of a commit that its layout holds back, and gives it back to the client at once
    /// instead of when the layout is shown. A new window's first picture: the window gets its turn to draw the next
    /// picture before that (`layout::draw_ahead`), and draws it into the same buffer instead of taking new memory for it
    /// (GTK 3 a new pool, foot a second buffer it keeps). A window's new size while the layout waits for other windows
    /// ([`Self::copies_new_sizes_early`]): the copy is made while ri3 waits for them, not after the last one drew. Only
    /// where clients get their buffers back at their commit ([`Self::releases_shm_early`]); the copy is the one the
    /// commit would make when the layout is shown.
    pub fn release_held_shm_buffer(&mut self, surface: &WlSurface) {
        if !self.releases_shm_early() {
            return;
        }
        // Not the renderer for a GPU buffer (Chromium, Xwayland on a GPU), which it leaves alone.
        let shm = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            matches!(
                &attributes.pending().buffer,
                Some(BufferAssignment::NewBuffer(buffer)) if matches!(buffer_type(buffer), Some(BufferType::Shm))
            )
        });
        if !shm {
            return;
        }
        struct Job<'a>(&'a WlSurface);
        impl RendererJob for Job<'_> {
            type Output = ();
            fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) {
                if let Err(err) = with_states(self.0, |states| release_pending_shm_buffer(renderer, states)) {
                    tracing::debug!(?err, "could not import a shared memory buffer");
                }
            }
        }
        let _ = self.with_renderer(Job(surface));
    }

    /// The last contents of a window that is closing.
    pub fn contents_of(&mut self, window: &Window) -> Option<ClosingWindow> {
        if let Some(gpus) = self.gpus() {
            return gpus.contents_of(window);
        }
        struct Job<'a>(&'a Window);
        impl RendererJob for Job<'_> {
            type Output = Option<ClosingWindow>;
            fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) -> Self::Output {
                ClosingWindow::take(renderer, self.0)
            }
        }
        self.with_renderer(Job(window)).ok()?
    }

    /// The GPUs, where ri3 drives them itself.
    pub fn gpus(&mut self) -> Option<&mut gpu::Gpus> {
        match self {
            Backend::Headless(b) => b.gpus(),
            Backend::Udev(b) => Some(&mut b.gpus),
            Backend::Nested(_) | Backend::Winit(_) => None,
        }
    }

    fn import_dmabuf(&mut self, dmabuf: &Dmabuf) -> bool {
        match self {
            Backend::Winit(b) => b.import_dmabuf(dmabuf),
            _ => self.gpus().is_some_and(|gpus| gpus.import_dmabuf(dmabuf)),
        }
    }
}

/// Imports what `surface` and its subsurfaces show in shared memory into `renderer`, where it has not yet, and gives
/// the client those buffers back (`wl_buffer.release`): from then on ri3 reads only the renderer's copy (GLES uploads
/// it, pixman copies it). The client then draws its next frame into the same buffer, as an X11 client draws into its
/// window, instead of taking another one: GTK 3 takes a new buffer and pool for every frame it cannot draw into the
/// last, foot a second one. Each new buffer costs the client a page fault for each 4 KiB it draws (a window of
/// 1920x1080 about 2000), ri3 the mapping of the new pool, and both the freeing of the old one.
///
/// Only with the renderer that draws everything ([`Backend::with_renderer`]) and where
/// [`Backend::releases_shm_early`]: a renderer that has no copy yet cannot import a buffer that went back.
pub fn release_shm<R>(renderer: &mut R, surface: &WlSurface)
where
    R: Renderer + ImportAll,
    R::TextureId: 'static,
{
    let context = renderer.context_id();
    with_surface_tree_upward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, states, _| {
            let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else { return };
            let held = data.lock().unwrap().buffer().is_some_and(|b| !b.is_released() && matches!(buffer_type(b), Some(BufferType::Shm)));
            if !held {
                return;
            }
            if let Err(err) = import_surface(renderer, states) {
                tracing::debug!(?err, "could not import a shared memory buffer");
                return;
            }
            let mut data = data.lock().unwrap();
            // Only what the renderer has a copy of.
            if data.texture(context.clone()).is_some() {
                data.release_shm_buffer();
            }
        },
        |_, _, _| true,
    );
}

impl Ri3 {
    /// Sets up what needs the compositor state: opens the GPUs and monitors, offers GPU buffers to clients.
    pub fn start_backend(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        match &self.backend {
            Backend::Udev(_) => self.start_udev(),
            Backend::Headless(b) => Ok(self.offer_gpu_buffers(b.gpu_device())?),
            // Both did it when they were created.
            Backend::Nested(_) | Backend::Winit(_) => Ok(()),
        }
    }
}

impl DmabufHandler for Ri3 {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if self.backend.import_dmabuf(&dmabuf) {
            let _ = notifier.successful::<Ri3>();
        } else {
            notifier.failed();
        }
    }
}

/// What all of ri3's renderers can do: draw clients' buffers and memory, into offscreen buffers (`T`) and
/// dmabufs, and read pixels back.
pub trait AnyRenderer<T>:
    RendererSuper<TextureId: Send + Clone + Texture + 'static>
    + Renderer
    + ImportAll
    + ImportMem
    + Offscreen<T>
    + Bind<T>
    + Bind<Dmabuf>
    + ExportMem
{
}

impl<T, R> AnyRenderer<T> for R where
    R: RendererSuper<TextureId: Send + Clone + Texture + 'static>
        + Renderer
        + ImportAll
        + ImportMem
        + Offscreen<T>
        + Bind<T>
        + Bind<Dmabuf>
        + ExportMem
{
}

/// Work that needs the backend's renderer, whatever its type: a generic closure.
pub trait RendererJob {
    type Output;
    fn run<R: AnyRenderer<T>, T: 'static>(self, renderer: &mut R) -> Self::Output;
}

impl Backend {
    /// Runs `job` with the renderer that also draws the outputs, so they share the textures of windows.
    pub fn with_renderer<J: RendererJob>(&mut self, job: J) -> Result<J::Output, String> {
        use smithay::backend::renderer::gles::GlesTexture;
        use smithay::reexports::pixman::Image;
        match self {
            Backend::Headless(b) => b.with_renderer(job),
            Backend::Nested(b) => Ok(job.run::<_, Image<'static, 'static>>(&mut b.renderer)),
            Backend::Winit(b) => Ok(job.run::<_, GlesTexture>(b.renderer())),
            Backend::Udev(b) => b.gpus.with_renderer(job),
        }
    }
}

/// An opaque RGB image (3 bytes/pixel), rows top to bottom, tightly packed.
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl RgbImage {
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.width as usize * self.height as usize) / 4);
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(&self.rgb).expect("PNG data");
        writer.finish().expect("PNG finish");
        out
    }
}

/// An RGBA image, rows top to bottom, tightly packed.
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Screenshot {
    pub fn to_png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer.write_image_data(&self.rgba).expect("PNG data");
        writer.finish().expect("PNG finish");
        out
    }
}

/// Draws a region of `output` into a fresh offscreen buffer and reads it back.
fn capture<R: AnyRenderer<T>, T>(
    renderer: &mut R,
    scene: &mut Scene,
    output: &Output,
    region: Rectangle<i32, Physical>,
) -> Result<Screenshot, String> {
    let moved = Point::from((-region.loc.x, -region.loc.y));
    let elements = scene.output_elements(renderer, output).into_iter();
    let elements: Vec<_> =
        elements.map(|e| RelocateRenderElement::from_element(e, moved, Relocate::Relative)).collect();
    render_to_image(renderer, &elements, region.size, output.current_scale().fractional_scale())
}

/// Renders `elements` into a fresh offscreen buffer of `size` and reads it back as RGBA.
pub fn render_to_image<R, T, E>(
    renderer: &mut R,
    elements: &[E],
    size: Size<i32, Physical>,
    scale: f64,
) -> Result<Screenshot, String>
where
    R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Texture + 'static,
    E: RenderElement<R>,
{
    let buffer_size: Size<i32, Buffer> = (size.w, size.h).into();
    let mut buffer = renderer.create_buffer(Fourcc::Abgr8888, buffer_size).map_err(|e| format!("{e:?}"))?;
    let mut framebuffer = renderer.bind(&mut buffer).map_err(|e| format!("{e:?}"))?;
    let mut damage_tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    damage_tracker
        .render_output(renderer, &mut framebuffer, 0, elements, CLEAR_COLOR)
        .map_err(|e| format!("{e:?}"))?;
    let mapping = renderer
        .copy_framebuffer(&framebuffer, Rectangle::from_size(buffer_size), Fourcc::Abgr8888)
        .map_err(|e| format!("{e:?}"))?;
    let bytes = renderer.map_texture(&mapping).map_err(|e| format!("{e:?}"))?;

    let (width, height) = (size.w as usize, size.h as usize);
    let stride = bytes.len() / height;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        rgba.extend_from_slice(&bytes[row * stride..row * stride + width * 4]);
    }
    Ok(Screenshot { width: width as u32, height: height as u32, rgba })
}

/// Withdraws a `wl_output` global now and destroys it a bit later, so clients binding it at this moment are not
/// disconnected for binding a dead global.
pub(crate) fn remove_global_later(
    dh: &smithay::reexports::wayland_server::DisplayHandle,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, crate::state::Ri3>,
    global: smithay::reexports::wayland_server::backend::GlobalId,
) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    dh.disable_global::<crate::state::Ri3>(global.clone());
    let dh = dh.clone();
    let removal = Timer::from_duration(std::time::Duration::from_secs(5));
    let inserted = loop_handle.insert_source(removal, move |_, _, _| {
        dh.remove_global::<crate::state::Ri3>(global.clone());
        TimeoutAction::Drop
    });
    if let Err(err) = inserted {
        tracing::warn!(?err, "could not schedule removing an output global");
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::egl::{EGLContext, EGLDisplay};
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    use smithay::backend::renderer::element::{Id, Kind};
    use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
    use smithay::backend::renderer::pixman::PixmanRenderer;
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::utils::DeviceFd;

    use super::*;

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

    /// A red square in the top-left corner of a 40x20 picture.
    fn red_corner() -> [SolidColorRenderElement; 1] {
        let geometry = Rectangle::new((0, 0).into(), (10, 5).into());
        [SolidColorRenderElement::new(Id::new(), geometry, CommitCounter::default(), RED, Kind::Unspecified)]
    }

    fn pixel(shot: &Screenshot, x: usize, y: usize) -> [u8; 4] {
        let i = (y * shot.width as usize + x) * 4;
        shot.rgba[i..i + 4].try_into().unwrap()
    }

    fn assert_red_top_left(shot: &Screenshot) {
        assert_eq!((shot.width, shot.height), (40, 20));
        assert_eq!(pixel(shot, 0, 0), [255, 0, 0, 255], "top-left is red");
        assert_eq!(pixel(shot, 9, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(shot, 10, 4), [0, 0, 0, 255], "right of the square is the background");
        assert_eq!(pixel(shot, 0, 19), [0, 0, 0, 255], "bottom-left is the background");
    }

    #[test]
    fn cpu_capture_is_upright() {
        let mut renderer = PixmanRenderer::new().unwrap();
        let shot = render_to_image::<_, smithay::reexports::pixman::Image<'static, 'static>, _>(
            &mut renderer,
            &red_corner(),
            (40, 20).into(),
            1.0,
        )
        .unwrap();
        assert_red_top_left(&shot);
    }

    /// The udev backend's screenshot path: GLES on a GBM device, as on real hardware. Needs a render node
    /// (`./dev` passes `/dev/dri/renderD128` through when the host has one); skipped otherwise.
    #[test]
    fn gpu_capture_is_upright() {
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/renderD128") else {
            eprintln!("no render node, skipping");
            return;
        };
        let gbm = GbmDevice::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
        let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL display on the render node");
        let context = EGLContext::new(&display).expect("EGL context");
        let mut renderer = unsafe { GlesRenderer::new(context) }.expect("GLES renderer");
        let shot =
            render_to_image::<_, GlesTexture, _>(&mut renderer, &red_corner(), (40, 20).into(), 1.0).unwrap();
        assert_red_top_left(&shot);
    }
}
