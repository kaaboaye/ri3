//! Passing the monitors from one ri3 to the next without turning them off.
//!
//! A monitor needs one to two seconds to show a picture again once its signal was gone, or only changed its mode. So
//! when ri3 starts, it first looks at what the monitors do: if that is what it would set up itself, it goes on from
//! there and only replaces the picture ([`misfit`]). That works after another ri3, and also after a console or a
//! login screen in the same mode.
//!
//! At its end, ri3 must leave the picture ([`leave_picture`]). The kernel takes a framebuffer off the screen when it
//! is removed or the program that made it closes the GPU, and amdgpu cannot drive a monitor without one: it turns the
//! monitor off.

use std::collections::HashMap;

use smithay::backend::drm::DrmDevice;
use smithay::reexports::drm::control::{Device as _, Mode, connector, crtc};
use smithay::reexports::rustix::fd::AsFd;
use smithay::reexports::rustix::ioctl::{Opcode, Updater, ioctl, opcode};

/// `DRM_IOCTL_MODE_CLOSEFB`: lets go of a framebuffer, which lives on for as long as a monitor shows it. Since Linux
/// 6.8; the drm crate does not have it.
const CLOSE_FRAMEBUFFER: Opcode = opcode::read_write::<CloseFramebuffer>(b'd', 0xD0);

#[repr(C)]
struct CloseFramebuffer {
    id: u32,
    padding: u32,
}

/// Why ri3 cannot go on with what a GPU's monitors are doing and has to set them up from scratch. `wanted` has the
/// monitor and the mode for every display controller ri3 is going to use. The ones that are still off do not matter.
pub fn misfit(drm: &DrmDevice, wanted: &HashMap<crtc::Handle, (connector::Handle, Mode)>, overlays: bool) -> Option<String> {
    let resources = match drm.resource_handles() {
        Ok(resources) => resources,
        Err(err) => return Some(format!("their state cannot be read: {err}")),
    };
    // Which monitors each display controller drives.
    let mut driven: HashMap<crtc::Handle, Vec<connector::Handle>> = HashMap::new();
    for &connector in resources.connectors() {
        let encoder = drm.get_connector(connector, false).ok().and_then(|info| info.current_encoder());
        if let Some(crtc) = encoder.and_then(|e| drm.get_encoder(e).ok()).and_then(|e| e.crtc()) {
            driven.entry(crtc).or_default().push(connector);
        }
    }
    for &crtc in resources.crtcs() {
        let Some(mode) = drm.get_crtc(crtc).ok().and_then(|info| info.mode()) else { continue };
        let monitors = driven.remove(&crtc).unwrap_or_default();
        let Some((connector, wanted_mode)) = wanted.get(&crtc) else {
            return Some("a monitor is on that should be off".into());
        };
        if monitors != [*connector] {
            return Some("they are wired up in another way".into());
        }
        if !same_signal(&mode, wanted_mode) {
            return Some(format!("a monitor runs at {}, not {}", describe(&mode), describe(wanted_mode)));
        }
        // ri3 does not touch the planes it does not use, so nothing may be left on them.
        let is_used = |plane| drm.get_plane(plane).is_ok_and(|info| info.crtc() == Some(crtc));
        if !overlays && drm.planes(&crtc).is_ok_and(|planes| planes.overlay.iter().any(|p| is_used(p.handle))) {
            return Some("something is drawn over the picture".into());
        }
    }
    None
}

/// Whether two modes are the same for the monitor. Their names and where they come from may differ.
fn same_signal(a: &Mode, b: &Mode) -> bool {
    let signal = |m: &Mode| (m.clock(), m.size(), m.hsync(), m.vsync(), m.hskew(), m.vscan(), m.flags());
    signal(a) == signal(b)
}

fn describe(mode: &Mode) -> String {
    format!("{}x{}@{}Hz", mode.size().0, mode.size().1, mode.vrefresh())
}

/// Lets go of this process's framebuffers in a way that keeps the last picture on the monitors. Before Linux 6.8 they
/// turn black. The GPU must not be used for the monitors anymore afterwards.
pub fn leave_picture(drm: &DrmDevice) {
    let Ok(resources) = drm.resource_handles() else { return };
    for framebuffer in resources.framebuffers() {
        let mut request = CloseFramebuffer { id: (*framebuffer).into(), padding: 0 };
        // Safety: the number and the argument are the ones the kernel defines for this request.
        let result = unsafe { ioctl(drm.as_fd(), Updater::<CLOSE_FRAMEBUFFER, _>::new(&mut request)) };
        if let Err(err) = result {
            tracing::debug!(?err, "cannot leave the picture on the monitors");
            return;
        }
    }
}
