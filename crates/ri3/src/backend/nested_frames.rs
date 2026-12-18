//! Showing an agent session's picture in its window: as often as the parent compositor wants a frame (once a second
//! while the window is hidden), copying and reporting only what changed.

use smithay::utils::{Physical, Rectangle};
use smithay_client_toolkit::compositor::FrameCallbackData;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::protocol::wl_shm;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Dispatch, QueueHandle};

type Rect = Rectangle<i32, Physical>;

/// A parent ri3 gives a buffer back once it has a copy, so one is usually enough; it holds on to them while the window
/// is hidden, as other compositors do with the buffer they show until the next one comes.
const MAX_BUFFERS: usize = 3;
/// More separate changes than this are handled as one area around them.
const MAX_RECTS: usize = 16;

/// The picture the session has drawn.
pub struct Picture<'a> {
    pub pixels: &'a [u8],
    pub stride: usize,
    pub size: (i32, i32),
}

#[derive(Default)]
pub struct Frames {
    size: (i32, i32),
    buffers: Vec<Shared>,
    /// What changed since the window showed the picture last.
    changed: Vec<Rect>,
    /// The parent has not asked for another frame yet.
    waiting: bool,
}

/// A buffer shared with the parent.
struct Shared {
    buffer: Buffer,
    /// Where its contents are older than the picture.
    stale: Vec<Rect>,
}

fn add(rects: &mut Vec<Rect>, more: &[Rect]) {
    rects.extend(more);
    if rects.len() > MAX_RECTS {
        let around = rects.iter().copied().reduce(Rectangle::merge);
        rects.clear();
        rects.extend(around);
    }
}

impl Frames {
    /// The picture changed in these places.
    pub fn damage(&mut self, rects: &[Rect]) {
        add(&mut self.changed, rects);
        for shared in &mut self.buffers {
            add(&mut shared.stale, rects);
        }
    }

    /// The parent wants the next frame.
    pub fn wanted(&mut self) {
        self.waiting = false;
    }

    /// Shows the picture if it changed and the parent is ready for it.
    pub fn present<D>(&mut self, picture: &Picture, pool: &mut SlotPool, surface: &WlSurface, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlCallback, FrameCallbackData> + 'static,
    {
        if self.size != picture.size {
            self.size = picture.size;
            self.buffers.clear();
            self.changed = vec![Rectangle::from_size(picture.size.into())];
        }
        if self.waiting || self.changed.is_empty() {
            return;
        }
        let (w, h) = picture.size;
        let free = self.buffers.iter().position(|shared| shared.buffer.canvas(pool).is_some());
        let index = match free {
            Some(index) => index,
            // A release makes one free again, and with it comes the next chance.
            None if self.buffers.len() >= MAX_BUFFERS => return,
            None => {
                let Ok((buffer, _)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return };
                self.buffers.push(Shared { buffer, stale: vec![Rectangle::from_size((w, h).into())] });
                self.buffers.len() - 1
            }
        };
        let shared = &mut self.buffers[index];
        let Some(canvas) = shared.buffer.canvas(pool) else { return };
        for rect in shared.stale.drain(..) {
            copy(picture, canvas, rect);
        }
        if shared.buffer.attach_to(surface).is_err() {
            return;
        }
        for rect in self.changed.drain(..) {
            surface.damage_buffer(rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
        }
        surface.frame(qh, FrameCallbackData(surface.clone()));
        surface.commit();
        self.waiting = true;
    }
}

/// Copies a part of the picture to the same place in `canvas`, whose rows follow each other without gaps.
fn copy(picture: &Picture, canvas: &mut [u8], rect: Rect) {
    let Some(rect) = rect.intersection(Rectangle::from_size(picture.size.into())) else { return };
    let (x, len) = (rect.loc.x as usize * 4, rect.size.w as usize * 4);
    let row_len = picture.size.0 as usize * 4;
    for y in rect.loc.y as usize..(rect.loc.y + rect.size.h) as usize {
        let (from, to) = (y * picture.stride + x, y * row_len + x);
        canvas[to..to + len].copy_from_slice(&picture.pixels[from..from + len]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_changed_part_is_copied() {
        // 3×2 pixels, in rows of 4.
        let pixels: Vec<u8> = (0..32).collect();
        let picture = Picture { pixels: &pixels, stride: 16, size: (3, 2) };
        let mut canvas = [0xff; 24];
        copy(&picture, &mut canvas, Rectangle::new((1, 1).into(), (5, 5).into()));
        assert_eq!(canvas[..16], [0xff; 16]);
        assert_eq!(canvas[16..], [20, 21, 22, 23, 24, 25, 26, 27]);
    }

    #[test]
    fn many_changes_become_one() {
        let mut rects = Vec::new();
        for i in 0..20 {
            add(&mut rects, &[Rectangle::new((i * 10, i).into(), (1, 1).into())]);
        }
        assert!(rects.len() <= MAX_RECTS);
        assert!(rects.iter().any(|r| r.contains((0, 0))));
    }
}
