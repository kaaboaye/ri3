//! From a cairo image to a Wayland surface.

use pangocairo::cairo::ImageSurface;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use wayland_client::protocol::{wl_shm, wl_surface::WlSurface};

/// Attaches `image` to `surface` as its next contents; the caller commits. `kept` holds the buffer of the last call for
/// this surface: drawn into again once the compositor gave it back, instead of a new buffer at each redraw, which had to
/// be destroyed again once given back (a round trip through ri3 and ri3-session at every tick of the clock).
pub fn attach_image(
    pool: &mut SlotPool,
    surface: &WlSurface,
    image: &mut ImageSurface,
    kept: &mut Option<Buffer>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (width, height, src_stride) = (image.width(), image.height(), image.stride() as usize);
    let stride = width * 4;
    let reusable = kept.as_ref().is_some_and(|b| b.height() == height && b.stride() == stride && b.canvas(pool).is_some());
    if !reusable {
        *kept = Some(pool.create_buffer(width, height, stride, wl_shm::Format::Argb8888)?.0);
    }
    let buffer = kept.as_ref().expect("a buffer was just made");
    let canvas = buffer.canvas(pool).ok_or("the buffer is in use")?;
    let data = image.data()?;
    // cairo's ARGB32 is premultiplied native-endian ARGB: wl_shm's Argb8888 on little-endian machines.
    for (row, dst) in canvas.chunks_exact_mut(stride as usize).take(height as usize).enumerate() {
        dst.copy_from_slice(&data[row * src_stride..row * src_stride + stride as usize]);
    }
    buffer.attach_to(surface)?;
    surface.damage_buffer(0, 0, width, height);
    Ok(())
}
