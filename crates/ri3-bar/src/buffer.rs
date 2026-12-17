//! From a cairo image to a Wayland surface.

use pangocairo::cairo::ImageSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::protocol::{wl_shm, wl_surface::WlSurface};

/// Attaches `image` to `surface` as its next contents; the caller commits.
pub fn attach_image(
    pool: &mut SlotPool,
    surface: &WlSurface,
    image: &mut ImageSurface,
) -> Result<(), Box<dyn std::error::Error>> {
    let (width, height, src_stride) = (image.width(), image.height(), image.stride() as usize);
    let stride = width * 4;
    let (buffer, canvas) = pool.create_buffer(width, height, stride, wl_shm::Format::Argb8888)?;
    let data = image.data()?;
    // cairo's ARGB32 is premultiplied native-endian ARGB: wl_shm's Argb8888 on little-endian machines.
    for (row, dst) in canvas.chunks_exact_mut(stride as usize).take(height as usize).enumerate() {
        dst.copy_from_slice(&data[row * src_stride..row * src_stride + stride as usize]);
    }
    buffer.attach_to(surface)?;
    surface.damage_buffer(0, 0, width, height);
    Ok(())
}
