//! Drawing what a cast shows into its own offscreen buffer, independent of what the screen shows, and handing
//! the pixels to PipeWire. Generic over the renderer, so it works with the GPU (udev, winit) and the CPU
//! (headless, nested) alike.

use std::any::Any;
use std::sync::Mutex;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::surface::render_elements_from_surface_tree;
use smithay::backend::renderer::element::{AsRenderElements, surface::WaylandSurfaceRenderElement};
use smithay::backend::renderer::{Bind, ExportMem, ImportAll, ImportMem, Offscreen, Renderer, Texture};
use smithay::desktop::Window;
use smithay::input::pointer::{CursorImageAttributes, CursorImageStatus};
use smithay::output::Output;
use smithay::utils::{Buffer, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::with_states;

use ri3_tree::Rect;

use super::stream::{CastStream, Negotiated};
use crate::backend::CLEAR_COLOR;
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

/// A cast's offscreen picture, kept between frames so only what changed is drawn again.
pub struct OffscreenFrame {
    /// The renderer's buffer type (`pixman::Image`, `GlesTexture`).
    buffer: Box<dyn Any>,
    size: (i32, i32),
    scale: f64,
    fourcc: Fourcc,
    damage: OutputDamageTracker,
    /// The buffer holds a complete picture.
    filled: bool,
}

/// Per-cast state the renderer needs.
pub struct CastRender<'a> {
    pub stream: &'a CastStream,
    pub offscreen: &'a mut Option<OffscreenFrame>,
    /// The renderer cannot produce the blue-first layout: render red-first and swap while copying.
    pub swap_fallback: &'a mut bool,
    pub source: Source,
    pub geometry: Geometry,
    /// Draw the pointer (it is over what the cast shows).
    pub cursor: bool,
    pub seq: u64,
}

/// Renders one frame of a cast if something changed (or the stream wants one) and a buffer is free.
/// Returns whether a frame was sent.
pub fn render_frame<R, T>(
    renderer: &mut R,
    scene: &mut Scene,
    pointer: &mut Pointer,
    cast: CastRender,
    pts: i64,
) -> Result<bool, String>
where
    R: Renderer + ImportAll + ImportMem + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Send + Clone + Texture + 'static,
    T: 'static,
{
    let Some(format) = cast.stream.shared.borrow().format else { return Ok(false) };
    let geometry = cast.geometry;
    let origin = Origin { x: geometry.rect.x, y: geometry.rect.y, scale: geometry.scale };

    let mut elements: Vec<OutputElements<R>> = Vec::new();
    if cast.cursor {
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

    // The picture has the negotiated size; while a new size is being negotiated it is cropped or padded.
    let size = (format.width as i32, format.height as i32);
    let swap = format.format.blue_first() && *cast.swap_fallback;
    let fourcc = if format.format.blue_first() && !swap { Fourcc::Argb8888 } else { Fourcc::Abgr8888 };
    let stale = cast.offscreen.as_ref().is_none_or(|o| o.size != size || o.fourcc != fourcc || o.scale != geometry.scale);
    if stale {
        let buffer_size: Size<i32, Buffer> = size.into();
        let buffer = match renderer.create_buffer(fourcc, buffer_size) {
            Ok(buffer) => buffer,
            Err(err) if fourcc == Fourcc::Argb8888 => {
                tracing::info!(?err, "screen cast: no BGRA buffers, swapping channels instead");
                *cast.swap_fallback = true;
                return Ok(false);
            }
            Err(err) => return Err(format!("offscreen buffer: {err:?}")),
        };
        *cast.offscreen = Some(OffscreenFrame {
            buffer: Box::new(buffer),
            size,
            scale: geometry.scale,
            fourcc,
            damage: OutputDamageTracker::new(size, geometry.scale, smithay::utils::Transform::Normal),
            filled: false,
        });
    }
    let offscreen = cast.offscreen.as_mut().expect("offscreen buffer");
    let needs_frame = std::mem::take(&mut cast.stream.shared.borrow_mut().needs_frame);
    let buffer = offscreen.buffer.downcast_mut::<T>().ok_or("offscreen buffer of another renderer")?;
    let mut framebuffer = renderer.bind(buffer).map_err(|e| format!("bind: {e:?}"))?;
    let age = if offscreen.filled { 1 } else { 0 };
    let damaged = offscreen
        .damage
        .render_output(renderer, &mut framebuffer, age, &elements, CLEAR_COLOR)
        .map_err(|e| format!("render: {e:?}"))?
        .damage
        .is_some();
    offscreen.filled = true;
    if !damaged && !needs_frame {
        return Ok(false);
    }
    let Some(mut frame) = cast.stream.dequeue() else {
        // No free buffer: send this picture as soon as one is back.
        cast.stream.shared.borrow_mut().needs_frame = true;
        return Ok(false);
    };
    let region = Rectangle::from_size(Size::<i32, Buffer>::from(size));
    let mapping = match renderer.copy_framebuffer(&framebuffer, region, fourcc) {
        Ok(mapping) => mapping,
        Err(err) => {
            cast.stream.shared.borrow_mut().needs_frame = true;
            drop(frame);
            if fourcc == Fourcc::Argb8888 {
                tracing::info!(?err, "screen cast: cannot read BGRA, swapping channels instead");
                *cast.swap_fallback = true;
                return Ok(false);
            }
            return Err(format!("read back: {err:?}"));
        }
    };
    drop(framebuffer);
    let bytes = renderer.map_texture(&mapping).map_err(|e| format!("map: {e:?}"))?;
    copy_rows(bytes, size, frame.pixels(), &format, swap);
    cast.stream.queue(frame, cast.seq, pts);
    Ok(true)
}

/// Copies a read-back picture (tightly or loosely packed rows) into a stream buffer of `format`, swapping red
/// and blue when the layouts differ.
pub fn copy_rows(src: &[u8], size: (i32, i32), dst: &mut [u8], format: &Negotiated, swap: bool) {
    let (width, height) = (size.0 as usize, size.1 as usize);
    if height == 0 || width == 0 {
        return;
    }
    let src_stride = src.len() / height;
    let dst_stride = format.stride();
    let row_bytes = (width * 4).min(src_stride).min(dst_stride);
    for row in 0..height {
        let (s, d) = (row * src_stride, row * dst_stride);
        if s + row_bytes > src.len() || d + row_bytes > dst.len() {
            break;
        }
        let out = &mut dst[d..d + row_bytes];
        out.copy_from_slice(&src[s..s + row_bytes]);
        if swap {
            for pixel in out.chunks_exact_mut(4) {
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
    use super::*;
    use crate::screencast::stream::PixelFormat;

    #[test]
    fn copy_swaps_and_restrides() {
        // 2×2 RGBA with a padded source stride of 12 bytes.
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0];
        let format = Negotiated { format: PixelFormat::Bgrx, width: 2, height: 2, max_fps: 30 };
        let mut dst = [0u8; 16];
        copy_rows(&src, (2, 2), &mut dst, &format, true);
        assert_eq!(dst, [3, 2, 1, 4, 7, 6, 5, 8, 11, 10, 9, 12, 15, 14, 13, 16]);
        copy_rows(&src, (2, 2), &mut dst, &format, false);
        assert_eq!(&dst[8..12], &[9, 10, 11, 12]);
    }

    #[test]
    fn geometry_rounds_to_pixels() {
        let g = Geometry::new(Rect::new(10, 20, 101, 51), 1.5);
        assert_eq!(g.size, (152, 77));
    }
}
