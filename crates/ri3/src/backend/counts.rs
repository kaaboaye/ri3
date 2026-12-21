//! What each monitor was sent since ri3 started, for `ri3-msg -t frames`: how many frames, and how many of them made ri3
//! draw the picture (the primary plane) again rather than only move the pointer on its own plane or show a window's own
//! buffer. `tests/perf/suite.py` compares them between workloads and runs (a pointer that moves over a window should
//! not redraw anything), and `./health` tells by `pointer_motions` whether the mouse moved while it looked. `turns`
//! counts the turns of the event loop, with every backend: ri3 that waits for something should not keep turning.
//! Counting costs next to nothing, so it is always on.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Serialize;
use smithay::backend::allocator::Buffer;
use smithay::backend::drm::Framebuffer;
use smithay::backend::drm::compositor::{PrimaryPlaneElement, RenderFrameResult};
use smithay::backend::renderer::utils::CommitCounter;

#[derive(Debug, Default, Serialize)]
pub struct Counts {
    /// Pointer motion events from input devices (relative and absolute).
    pub pointer_motions: u64,
    pub outputs: BTreeMap<String, OutputCounts>,
}

#[derive(Debug, Default, Serialize)]
pub struct OutputCounts {
    /// Frames ri3 put together (smithay's `render_frame`), sent or not.
    pub renders: u64,
    /// How long that took, in milliseconds (smithay's `render_frame`: what is drawn, and what goes on which plane).
    pub render_ms: f64,
    /// Frames sent to the monitor.
    pub frames: u64,
    /// Sent frames for which ri3 drew the picture on the primary plane anew.
    pub primary_redraws: u64,
    /// Pixels drawn on the primary plane, all frames together.
    pub redrawn_px: u64,
    /// Sent frames that showed a window's own buffer on the primary plane (direct scanout).
    pub scanouts: u64,
    /// Sent frames with the pointer on the cursor plane.
    pub cursor_plane: u64,
    /// Sent frames with windows on overlay planes.
    pub overlay_planes: u64,
    /// Sent frames that did not wait for the vblank.
    pub torn: u64,
    /// Flips that did not wake ri3, of frames on a quiet monitor that nobody waited for (the bar's clock): ri3 read
    /// them when it woke up for something else.
    pub unwatched_flips: u64,
    /// The primary plane's damage the last frame had seen.
    #[serde(skip)]
    primary: Option<CommitCounter>,
}

/// What a frame that was put together has on the monitor's planes, until it is sent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Planes {
    /// Pixels ri3 drew on the primary plane: `None` if a window's own buffer is there.
    redrawn: Option<u64>,
    cursor: bool,
    overlays: bool,
}

impl Planes {
    /// A frame that only moved the pointer, or changed its picture, on the cursor plane (no `render_frame`).
    pub fn pointer_only() -> Planes {
        Planes { redrawn: Some(0), cursor: true, overlays: false }
    }
}

impl crate::state::Ri3 {
    /// Answers `ri3-msg -t frames`. Only monitors driven by ri3 itself (the `udev` backend) are counted.
    pub fn frames_reply(&self) -> Vec<u8> {
        #[derive(Serialize)]
        struct Reply<'a> {
            #[serde(flatten)]
            counts: &'a Counts,
            turns: u64,
        }
        let empty = Counts::default();
        let counts = match &self.backend { super::Backend::Udev(udev) => &udev.counts, _ => &empty };
        serde_json::to_vec(&Reply { counts, turns: self.loop_turns }).expect("frame counts serialize")
    }
}

impl Counts {
    /// The counts of `output`, without a new `String` for every frame.
    fn output(&mut self, output: &str) -> &mut OutputCounts {
        if !self.outputs.contains_key(output) {
            self.outputs.insert(output.to_string(), OutputCounts::default());
        }
        self.outputs.get_mut(output).expect("just inserted")
    }

    /// A frame was put together for `output`, in `took`.
    pub fn rendered<B: Buffer, F: Framebuffer, E>(
        &mut self,
        output: &str,
        result: Option<&RenderFrameResult<'_, B, F, E>>,
        took: Duration,
    ) -> Planes {
        let counts = self.output(output);
        counts.renders += 1;
        counts.render_ms += took.as_secs_f64() * 1000.0;
        let Some(result) = result else { return Planes::default() };
        let redrawn = match &result.primary_element {
            PrimaryPlaneElement::Swapchain(element) => {
                let damage = &element.damage;
                let pixels = match damage.damage_since(counts.primary) {
                    Some(rects) => rects.iter().map(|r| r.size.w.max(0) as u64 * r.size.h.max(0) as u64).sum(),
                    // Too long ago or never: all of it.
                    None => element.buffer().size().w as u64 * element.buffer().size().h as u64,
                };
                counts.primary = Some(damage.current_commit());
                Some(pixels)
            }
            PrimaryPlaneElement::Element(_) => {
                counts.primary = None;
                None
            }
        };
        Planes { redrawn, cursor: result.cursor_element.is_some(), overlays: !result.overlay_elements.is_empty() }
    }

    /// A flip of `output` that did not wake ri3 was read.
    pub fn unwatched_flip(&mut self, output: &str) {
        self.output(output).unwatched_flips += 1;
    }

    /// The frame is on its way to the monitor.
    pub fn sent(&mut self, output: &str, planes: Planes, torn: bool) {
        let counts = self.output(output);
        counts.frames += 1;
        match planes.redrawn {
            Some(0) => {}
            Some(pixels) => {
                counts.primary_redraws += 1;
                counts.redrawn_px += pixels;
            }
            None => counts.scanouts += 1,
        }
        counts.cursor_plane += planes.cursor as u64;
        counts.overlay_planes += planes.overlays as u64;
        counts.torn += torn as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_that_only_move_the_pointer_are_not_redraws() {
        let mut counts = Counts::default();
        let pointer = Planes::pointer_only();
        let drawn = Planes { redrawn: Some(640 * 480), cursor: true, overlays: false };
        let window = Planes { redrawn: None, cursor: false, overlays: false };
        for (planes, torn) in [(pointer, false), (drawn, true), (window, false), (pointer, false)] {
            counts.sent("Virtual-1", planes, torn);
        }
        let out = &counts.outputs["Virtual-1"];
        assert_eq!((out.frames, out.primary_redraws, out.redrawn_px), (4, 1, 640 * 480));
        assert_eq!((out.scanouts, out.cursor_plane, out.torn), (1, 3, 1));
    }
}
