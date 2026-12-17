//! Drawing what a cast shows, independent of what the screen shows: straight into the stream's buffers when they
//! are on the GPU, else into an offscreen picture whose changed part is copied into them. Generic over the
//! renderer, so it works with the GPU (udev, winit) and the CPU (headless, nested) alike.

use std::any::Any;
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::sync::Mutex;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::surface::render_elements_from_surface_tree;
use smithay::backend::renderer::element::{AsRenderElements, surface::WaylandSurfaceRenderElement};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer, Texture};
use smithay::desktop::Window;
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
use smithay::output::Output;
use smithay::utils::{Buffer, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor::with_states;

use ri3_tree::Rect;

use super::stream::{CastStream, Frame, Negotiated};
use crate::backend::{AnyRenderer, CLEAR_COLOR};
use crate::backend::cursor::CursorTheme;
use crate::render::{Origin, OutputElements, Scene};

/// Where a cast's picture comes from this frame.
pub enum Source {
    /// The output as the user sees it.
    Output(Output),
    /// Windows, front to back, each with the absolute logical position of its surface's origin.
    Windows(Vec<(Window, (i32, i32))>),
}

/// The area a cast covers this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// Absolute logical rectangle.
    pub rect: Rect,
    pub scale: f64,
    /// Size of the picture in pixels.
    pub size: (i32, i32),
}

impl Geometry {
    pub fn new(rect: Rect, scale: f64) -> Geometry {
        let size = ((rect.width as f64 * scale).round().max(1.0) as i32, (rect.height as f64 * scale).round().max(1.0) as i32);
        Geometry { rect, scale, size }
    }
}

/// The pointer, for casts with an embedded cursor.
pub struct Pointer<'a> {
    pub location: Point<f64, Logical>,
    pub status: &'a CursorImageStatus,
    pub theme: &'a mut CursorTheme,
}

/// How many pictures back changed regions are remembered; at least the number of buffers in a stream.
const HISTORY: usize = 16;

/// What is kept between the frames of a cast.
pub enum Picture {
    Direct(Box<DirectPicture>),
    Offscreen(Box<OffscreenPicture>),
}

/// For drawing into the stream's own buffers, which take turns.
pub struct DirectPicture {
    format: Negotiated,
    scale: f64,
    /// Finds out whether anything changed since the last look.
    changes: OutputDamageTracker,
    /// Finds out what to repaint in a buffer drawn some pictures ago.
    damage: OutputDamageTracker,
    /// Number of the newest picture. Numbers never repeat within a cast.
    drawn: u64,
}

impl DirectPicture {
    fn new(format: Negotiated, scale: f64, drawn: u64) -> DirectPicture {
        let tracker = || OutputDamageTracker::new((format.width as i32, format.height as i32), scale, Transform::Normal);
        DirectPicture { format, scale, changes: tracker(), damage: tracker(), drawn }
    }

    /// Draws the next picture into a free buffer of the stream, if there is something new.
    fn render<R, T>(&mut self, renderer: &mut R, elements: &[OutputElements<R>], stream: &CastStream) -> Result<Outcome, String>
    where
        R: AnyRenderer<T>,
    {
        let changed = self.changes.damage_output(1, elements).map_err(|e| format!("damage: {e:?}"))?.0.is_some();
        if !changed && !stream.shared.borrow().needs_frame {
            return Ok(Outcome::Unchanged);
        }
        // From here on this picture has to reach the consumer, now or at the next try.
        stream.shared.borrow_mut().needs_frame = true;
        let Some(mut frame) = stream.dequeue() else { return Ok(Outcome::Retry) };
        let Some(mut dmabuf) = frame.dmabuf.take() else {
            stream.give_back(frame);
            return Ok(Outcome::Retry);
        };
        // A buffer that holds the newest picture has age 1; a new one has none and is drawn in full.
        let age = frame.holds.map_or(0, |holds| (self.drawn + 1).saturating_sub(holds) as usize);
        let drawn = (|| {
            let mut framebuffer = renderer.bind(&mut dmabuf).map_err(|e| format!("bind: {e:?}"))?;
            let result = self.damage.render_output(renderer, &mut framebuffer, age, elements, CLEAR_COLOR);
            let result = result.map_err(|e| format!("render: {e:?}"))?;
            Ok::<_, String>((result.damage.is_some(), result.sync))
        })();
        frame.dmabuf = Some(dmabuf);
        let (repainted, sync) = match drawn {
            Ok(v) => v,
            Err(err) => {
                stream.give_back(frame);
                return Err(err);
            }
        };
        self.drawn += u64::from(repainted);
        stream.shared.borrow_mut().needs_frame = false;
        let fence = if sync.is_reached() { None } else { sync.export() };
        Ok(Outcome::Drawn { frame, picture: self.drawn, fence })
    }
}

/// A cast's offscreen picture. It is kept between frames, so only what changed is drawn again, and what
/// changed is remembered, so only that is copied into each stream buffer.
pub struct OffscreenPicture {
    /// The renderer's buffer type (`pixman::Image`, `GlesTexture`).
    buffer: Box<dyn Any>,
    size: (i32, i32),
    scale: f64,
    fourcc: Fourcc,
    damage: OutputDamageTracker,
    /// The buffer holds a complete picture.
    filled: bool,
    changes: Changes,
}

impl Picture {
    /// Number of the newest picture.
    fn number(&self) -> u64 {
        match self {
            Picture::Direct(p) => p.drawn,
            Picture::Offscreen(p) => p.changes.picture,
        }
    }
}

/// The regions that changed in the latest pictures, newest last.
struct Changes {
    /// Number of the newest picture. Numbers never repeat within a cast.
    picture: u64,
    regions: VecDeque<Rectangle<i32, Buffer>>,
}

impl Changes {
    /// A new picture differs from the previous one in `region`.
    fn push(&mut self, region: Rectangle<i32, Buffer>) {
        self.picture += 1;
        self.regions.push_back(region);
        if self.regions.len() > HISTORY {
            self.regions.pop_front();
        }
    }

    /// What to copy into a buffer holding picture `holds` to bring it up to date: nothing if it is the newest,
    /// everything (`size`) if it is too old or new.
    fn since(&self, holds: Option<u64>, size: Size<i32, Buffer>) -> Option<Rectangle<i32, Buffer>> {
        let behind = holds.and_then(|h| self.picture.checked_sub(h)).map(|n| n as usize);
        match behind {
            Some(n) if n <= self.regions.len() => self.regions.iter().rev().take(n).copied().reduce(Rectangle::merge),
            _ => Some(Rectangle::from_size(size)),
        }
    }
}

/// Per-cast state the renderer needs.
pub struct CastRender<'a> {
    pub stream: &'a CastStream,
    pub picture: &'a mut Option<Picture>,
    /// The renderer cannot produce the blue-first layout: render red-first and swap while copying.
    pub swap_fallback: &'a mut bool,
    pub source: Source,
    pub geometry: Geometry,
    /// Draw the pointer (it is over what the cast shows).
    pub cursor: bool,
}

/// What came of looking at a cast.
pub enum Outcome {
    /// Nothing changed, nothing to send.
    Unchanged,
    /// A frame with picture number `picture`, to be sent once the GPU finished it (`fence` gets readable).
    Drawn { frame: Frame, picture: u64, fence: Option<OwnedFd> },
    /// There is something to send but no free buffer (or the setup changed): try again.
    Retry,
}

/// Draws the next frame of a cast if it changed or the stream wants one.
pub fn render_frame<R, T>(
    renderer: &mut R,
    scene: &mut Scene,
    pointer: Option<&mut Pointer>,
    cast: CastRender,
) -> Result<Outcome, String>
where
    R: AnyRenderer<T>,
    T: 'static,
{
    let (format, needs_frame) = {
        let shared = cast.stream.shared.borrow();
        let Some(format) = shared.format else { return Ok(Outcome::Unchanged) };
        (format, shared.needs_frame)
    };
    let geometry = cast.geometry;
    let origin = Origin { x: geometry.rect.x, y: geometry.rect.y, scale: geometry.scale };

    let mut elements: Vec<OutputElements<R>> = Vec::new();
    if let Some(pointer) = pointer.filter(|_| cast.cursor) {
        elements.extend(pointer_elements(renderer, pointer, origin));
    }
    match &cast.source {
        Source::Output(output) => elements.extend(scene.output_elements(renderer, output)),
        Source::Windows(windows) => {
            for (window, (x, y)) in windows {
                let surfaces: Vec<WaylandSurfaceRenderElement<R>> =
                    window.render_elements(renderer, origin.point(*x, *y), Scale::from(geometry.scale), 1.0);
                elements.extend(surfaces.into_iter().map(OutputElements::Surface));
            }
        }
    }

    if format.modifier.is_some() {
        let current = match cast.picture {
            Some(Picture::Direct(picture)) if picture.format == format && picture.scale == geometry.scale => picture,
            other => {
                let drawn = other.as_ref().map_or(0, Picture::number);
                let Picture::Direct(picture) = other.insert(Picture::Direct(Box::new(DirectPicture::new(format, geometry.scale, drawn))))
                else {
                    unreachable!("just made")
                };
                picture
            }
        };
        return current.render(renderer, &elements, cast.stream);
    }

    // The picture has the negotiated size; while a new size is being negotiated it is cropped or padded.
    let size = (format.width as i32, format.height as i32);
    let swap = format.format.blue_first() && *cast.swap_fallback;
    let fourcc = if format.format.blue_first() && !swap { Fourcc::Argb8888 } else { Fourcc::Abgr8888 };
    let fits = |o: &OffscreenPicture| o.size == size && o.fourcc == fourcc && o.scale == geometry.scale;
    if !matches!(cast.picture, Some(Picture::Offscreen(o)) if fits(o)) {
        let buffer = match renderer.create_buffer(fourcc, size.into()) {
            Ok(buffer) => buffer,
            Err(err) if fourcc == Fourcc::Argb8888 => {
                tracing::info!(?err, "screen cast: no BGRA buffers, swapping channels instead");
                *cast.swap_fallback = true;
                return Ok(Outcome::Retry);
            }
            Err(err) => return Err(format!("offscreen buffer: {err:?}")),
        };
        // Buffers holding older pictures must be copied whole: skip a number so they look too old.
        let picture = cast.picture.as_ref().map_or(0, |p| p.number() + 1);
        *cast.picture = Some(Picture::Offscreen(Box::new(OffscreenPicture {
            buffer: Box::new(buffer),
            size,
            scale: geometry.scale,
            fourcc,
            damage: OutputDamageTracker::new(size, geometry.scale, Transform::Normal),
            filled: false,
            changes: Changes { picture, regions: VecDeque::new() },
        })));
    }
    let Some(Picture::Offscreen(picture)) = cast.picture else { unreachable!("just made") };
    let buffer = picture.buffer.downcast_mut::<T>().ok_or("offscreen buffer of another renderer")?;
    let mut framebuffer = renderer.bind(buffer).map_err(|e| format!("bind: {e:?}"))?;
    let age = if picture.filled { 1 } else { 0 };
    picture.filled = false;
    let changed = picture
        .damage
        .render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR)
        .map_err(|e| format!("render: {e:?}"))?
        .damage
        .and_then(|rects| rects.iter().copied().reduce(Rectangle::merge));
    picture.filled = true;
    let whole: Size<i32, Buffer> = size.into();
    if let Some(r) = changed {
        let region = Rectangle::<i32, Buffer>::new((r.loc.x, r.loc.y).into(), (r.size.w, r.size.h).into());
        picture.changes.push(region.intersection(Rectangle::from_size(whole)).unwrap_or_default());
    } else if !needs_frame {
        return Ok(Outcome::Unchanged);
    }

    // From here on this picture has to reach the consumer, now or at the next try.
    cast.stream.shared.borrow_mut().needs_frame = true;
    let Some(mut frame) = cast.stream.dequeue() else { return Ok(Outcome::Retry) };
    if let Some(region) = picture.changes.since(frame.holds, whole).filter(|r| !r.is_empty()) {
        let copied = match renderer.copy_framebuffer(&framebuffer, region, fourcc) {
            Ok(mapping) => match renderer.map_texture(&mapping) {
                Ok(bytes) => {
                    copy_region(bytes, region, frame.pixels(), format.stride(), swap);
                    Ok(())
                }
                Err(err) => Err(format!("{err:?}")),
            },
            Err(err) => Err(format!("{err:?}")),
        };
        if let Err(err) = copied {
            cast.stream.give_back(frame);
            if fourcc != Fourcc::Argb8888 {
                return Err(format!("read back: {err}"));
            }
            tracing::info!(err, "screen cast: cannot read BGRA, swapping channels instead");
            *cast.swap_fallback = true;
            return Ok(Outcome::Retry);
        }
    }
    cast.stream.shared.borrow_mut().needs_frame = false;
    Ok(Outcome::Drawn { frame, picture: picture.changes.picture, fence: None })
}

/// Copies a read-back `region` of the picture (rows of equal length, tightly or loosely packed) to its place in
/// a stream buffer with `dst_stride` bytes per row, swapping red and blue if asked to.
fn copy_region(src: &[u8], region: Rectangle<i32, Buffer>, dst: &mut [u8], dst_stride: usize, swap: bool) {
    let (x, y) = (region.loc.x as usize, region.loc.y as usize);
    let (width, height) = (region.size.w as usize, region.size.h as usize);
    if width == 0 || height == 0 {
        return;
    }
    let src_stride = src.len() / height;
    let row_bytes = width * 4;
    for row in 0..height {
        let (from, to) = (row * src_stride, (y + row) * dst_stride + x * 4);
        let (Some(from), Some(to)) = (src.get(from..from + row_bytes), dst.get_mut(to..to + row_bytes)) else { break };
        to.copy_from_slice(from);
        if swap {
            for pixel in to.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
    }
}

/// The pointer image at its position in the cast's picture.
fn pointer_elements<R>(renderer: &mut R, pointer: &mut Pointer, origin: Origin) -> Vec<OutputElements<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + Texture + 'static,
{
    let scale = origin.scale;
    let relative = pointer.location - Point::<f64, Logical>::from((origin.x as f64, origin.y as f64));
    match pointer.status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Surface(surface) if surface.alive() => {
            let hotspot = with_states(surface, |states| {
                states.data_map.get::<Mutex<CursorImageAttributes>>().map(|a| a.lock().unwrap().hotspot).unwrap_or_default()
            });
            let location = (relative - hotspot.to_f64()).to_physical(scale).to_i32_round();
            render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<R>>(
                renderer,
                surface,
                location,
                scale,
                1.0,
                Kind::Cursor,
            )
            .into_iter()
            .map(OutputElements::Surface)
            .collect()
        }
        status => {
            let name = match status {
                CursorImageStatus::Named(icon) => icon.name(),
                _ => "default",
            };
            let image = pointer.theme.image(name, scale);
            let hotspot = Point::<f64, Physical>::from((image.hotspot.0 as f64, image.hotspot.1 as f64));
            let location = relative.to_physical(scale) - hotspot;
            let size = Size::from(((image.size.0 as f64 / scale).round() as i32, (image.size.1 as f64 / scale).round() as i32));
            let src = Rectangle::from_size((image.size.0 as f64, image.size.1 as f64).into());
            MemoryRenderBufferRenderElement::from_buffer(renderer, location, &image.buffer, None, Some(src), Some(size), Kind::Cursor)
                .map(OutputElements::Text)
                .into_iter()
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
    use smithay::backend::allocator::gbm::GbmDevice;
    use smithay::backend::egl::{EGLContext, EGLDisplay};
    use smithay::backend::renderer::element::Id;
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
    use smithay::backend::renderer::pixman::PixmanRenderer;
    use smithay::backend::renderer::utils::CommitCounter;
    use smithay::reexports::pixman::Image;
    use smithay::utils::DeviceFd;

    use super::*;

    fn region(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Buffer> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn copies_a_region_to_its_place() {
        // A 2×2 region of RGBA, padded to 12 bytes per row, into the bottom right of a 3×3 picture.
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0];
        let mut dst = [0u8; 36];
        copy_region(&src, region(1, 1, 2, 2), &mut dst, 12, false);
        assert_eq!(dst[..12], [0; 12], "first row untouched");
        assert_eq!(dst[12..24], [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(dst[24..36], [0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16]);
        copy_region(&src, region(1, 1, 2, 2), &mut dst, 12, true);
        assert_eq!(dst[16..20], [3, 2, 1, 4], "red and blue swapped");
    }

    #[test]
    fn buffers_get_what_changed_since_their_picture() {
        let size = Size::from((100, 100));
        let mut changes = Changes { picture: 0, regions: VecDeque::new() };
        changes.push(region(0, 0, 100, 100));
        changes.push(region(10, 10, 5, 5));
        changes.push(region(30, 10, 5, 5));
        assert_eq!(changes.since(Some(3), size), None, "up to date");
        assert_eq!(changes.since(Some(2), size), Some(region(30, 10, 5, 5)));
        assert_eq!(changes.since(Some(1), size), Some(region(10, 10, 25, 5)), "both changes");
        assert_eq!(changes.since(None, size), Some(region(0, 0, 100, 100)), "a new buffer gets everything");
        for _ in 0..HISTORY {
            changes.push(region(0, 0, 1, 1));
        }
        assert_eq!(changes.since(Some(2), size), Some(region(0, 0, 100, 100)), "too old");
    }

    #[test]
    fn geometry_rounds_to_pixels() {
        let g = Geometry::new(Rect::new(10, 20, 101, 51), 1.5);
        assert_eq!(g.size, (152, 77));
    }

    /// Reads part of a picture back: red at the top left of 40×20, the rest background.
    fn partial_read_back<R, T>(renderer: &mut R, fourcc: Fourcc, red: [u8; 4])
    where
        R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
        R::TextureId: Texture + 'static,
    {
        let element = SolidColorRenderElement::new(
            Id::new(),
            Rectangle::new((0, 0).into(), (10, 5).into()),
            CommitCounter::default(),
            [1.0, 0.0, 0.0, 1.0],
            Kind::Unspecified,
        );
        let mut buffer = renderer.create_buffer(fourcc, (40, 20).into()).unwrap();
        let mut framebuffer = renderer.bind(&mut buffer).unwrap();
        let mut damage = OutputDamageTracker::new((40, 20), 1.0, Transform::Normal);
        damage.render_output(renderer, &mut framebuffer, 0, &[element], CLEAR_COLOR).unwrap();
        let region = region(8, 3, 4, 4);
        let mapping = renderer.copy_framebuffer(&framebuffer, region, fourcc).unwrap();
        let bytes = renderer.map_texture(&mapping).unwrap();
        let mut dst = vec![0u8; 40 * 20 * 4];
        copy_region(bytes, region, &mut dst, 160, false);
        let pixel = |x: usize, y: usize| -> [u8; 4] { dst[y * 160 + x * 4..][..4].try_into().unwrap() };
        assert_eq!(pixel(8, 3), red);
        assert_eq!(pixel(9, 4), red);
        assert_eq!(pixel(10, 4), [0, 0, 0, 255], "right of the square");
        assert_eq!(pixel(8, 5), [0, 0, 0, 255], "below the square");
        assert_eq!(pixel(7, 3), [0, 0, 0, 0], "outside the region nothing is written");
    }

    #[test]
    fn cpu_reads_regions_back() {
        let mut renderer = PixmanRenderer::new().unwrap();
        partial_read_back::<_, Image<'static, 'static>>(&mut renderer, Fourcc::Argb8888, [0, 0, 255, 255]);
        partial_read_back::<_, Image<'static, 'static>>(&mut renderer, Fourcc::Abgr8888, [255, 0, 0, 255]);
    }

    /// Like on real hardware; needs a render node, skipped otherwise.
    #[test]
    fn gpu_reads_regions_back() {
        let Ok(file) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/dri/renderD128") else {
            eprintln!("no render node, skipping");
            return;
        };
        let gbm = GbmDevice::new(DeviceFd::from(std::os::fd::OwnedFd::from(file))).unwrap();
        let display = unsafe { EGLDisplay::new(gbm) }.expect("EGL display on the render node");
        let context = EGLContext::new(&display).expect("EGL context");
        let mut renderer = unsafe { GlesRenderer::new(context) }.expect("GLES renderer");
        partial_read_back::<_, GlesTexture>(&mut renderer, Fourcc::Argb8888, [0, 0, 255, 255]);
        partial_read_back::<_, GlesTexture>(&mut renderer, Fourcc::Abgr8888, [255, 0, 0, 255]);
    }
}
