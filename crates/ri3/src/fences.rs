//! Waiting for the GPU.
//!
//! Clients hand over buffers their GPU may still be drawing. Using one at once would make ri3's whole frame,
//! and every other window in it, wait for the slowest client. Instead a commit is applied when its buffer is
//! finished; until then the previous contents stay on screen.
//!
//! When a buffer is finished comes from the client (`linux-drm-syncobj-v1`, explicit sync) or else from the
//! kernel's fence on the dmabuf (implicit sync).

use std::io;

use smithay::backend::allocator::dmabuf::AlreadyReady;
use smithay::backend::renderer::sync::Fence as _;
use smithay::reexports::calloop::{EventSource, Interest};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Resource};
use smithay::wayland::compositor::{
    Blocker, BufferAssignment, CompositorHandler, SurfaceAttributes, add_blocker, get_parent, with_states,
};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState};

use crate::state::Ri3;

/// Commits waiting for a GPU.
#[derive(Default)]
pub struct Fences {
    /// Explicit sync; `None` when the GPU driver does not support it.
    pub syncobj: Option<DrmSyncobjState>,
    last_id: u64,
    pending: Vec<Fence>,
}

struct Fence {
    id: u64,
    /// The surface at the top of the tree (a window, popup or layer surface) that is waiting.
    root: WlSurface,
}

impl Fences {
    /// The unfinished buffers committed so far to `root` and its subsurfaces.
    pub fn pending_for(&self, root: &WlSurface) -> Vec<u64> {
        self.pending.iter().filter(|f| f.root == *root).map(|f| f.id).collect()
    }
}

impl Ri3 {
    /// Runs before any surface's commit: holds it back while its new buffer is still being drawn.
    pub fn wait_for_buffer(&mut self, surface: &WlSurface) {
        let (dmabuf, acquire_point) = with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let Some(BufferAssignment::NewBuffer(buffer)) = &attributes.pending().buffer else { return (None, None) };
            let dmabuf = get_dmabuf(buffer).ok().cloned();
            let mut sync = states.cached_state.get::<DrmSyncobjCachedState>();
            (dmabuf, sync.pending().acquire_point.clone())
        });
        let (Some(dmabuf), Some(client)) = (dmabuf, surface.client()) else { return };

        let waiting = match acquire_point {
            Some(point) if point.is_signaled() => return,
            Some(point) => point.generate_blocker().and_then(|wait| self.block_commit(surface, client, wait)),
            None => match dmabuf.generate_blocker(Interest::READ) {
                Ok(wait) => self.block_commit(surface, client, wait),
                Err(AlreadyReady) => return,
            },
        };
        if let Err(err) = waiting {
            // The buffer is used right away; at worst the frame waits for it or shows it half drawn.
            tracing::warn!(%err, "cannot wait for a client's buffer");
        }
    }

    /// Holds back the commit being processed until `source` reports that its buffer is finished.
    fn block_commit<B, S>(&mut self, surface: &WlSurface, client: Client, (blocker, source): (B, S)) -> io::Result<()>
    where
        B: Blocker + Send + 'static,
        S: EventSource<Event = (), Ret = io::Result<()>> + 'static,
    {
        self.fences.last_id += 1;
        let id = self.fences.last_id;
        let done = self.loop_handle.insert_source(source, move |_, _, state| {
            state.buffer_finished(id, &client);
            Ok(())
        });
        done.map_err(|err| io::Error::other(err.error))?;
        add_blocker(surface, blocker);
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.fences.pending.push(Fence { id, root });
        Ok(())
    }

    fn buffer_finished(&mut self, id: u64, client: &Client) {
        self.fences.pending.retain(|f| f.id != id);
        self.fence_signaled_in_layouts(id);
        let dh = self.display_handle.clone();
        self.client_compositor_state(client).blocker_cleared(self, &dh);
    }
}

impl DrmSyncobjHandler for Ri3 {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.fences.syncobj.as_mut()
    }
}
