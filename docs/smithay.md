# smithay

ri3 builds on [smithay](https://github.com/Smithay/smithay). It uses smithay's `master` from
[a fork](https://github.com/kaaboaye/smithay/tree/ri3), branch `ri3`, which adds fixes ri3 needs before they are
upstream. Cargo.toml names the commit.

## The fixes

| commit on `ri3` | what | upstream |
| --- | --- | --- |
| `wayland/virtual_keyboard: Copy bounded keymaps instead of mapping client fds` | a client could declare a keymap longer than its fd (or truncate it during parsing), causing SIGBUS and killing ri3; smithay now reads at most 4 MiB from a regular file before handing a stable copy to xkbcommon | not submitted |
| `xwayland/xwm: Ignore negative X11 size hints` | an X11 client could set a negative `WM_NORMAL_HINTS` minimum, maximum or base size and panic ri3 when smithay constructed a `Size`; the hint is ignored | not submitted |
| `wayland/wlr_layer: Reject sizes that overflow i32` | `set_size(0xffffffff, 4096)` wrapped to a negative size and panicked in geometry construction; the client now receives `invalid_size` | not submitted |
| `wayland/xdg_toplevel_icon: Stop after immutable icon protocol error` | a client that called `set_name` or `add_buffer` after assigning an icon to a toplevel made smithay hit its own immutability assertion and panic the compositor; the client now receives `immutable` and only its connection ends | not submitted |
| `xwayland/xwm: Clear _NET_WM_STATE on withdrawal` | a window that remapped after being fullscreen took fullscreen from another window | not submitted |
| `desktop/layer: Round logical output size up like Space` | a full-width panel was configured one logical pixel short at fractional scales | not submitted |
| `xwayland/xwm: Forget pending surface serials on unmap, destroy or replacement` | a window could disappear before its Wayland commit, logging a warning or matching a reused XID | not submitted |
| `xwayland/xwm: Don't hold a surface's state while withdrawing it` | the compositor hung as soon as an X11 window was unmapped (from smithay af83268 on) | not reported yet |
| `xwayland/xwm: Select PropertyChange on requestors of incremental transfers` | pasting 64 KiB or more from a Wayland app into an X11 GTK 3 app got nothing | not reported yet |
| `xwayland/xwm: Bound INCR transfers and close them when owners vanish` | a second deletion of the property could erase the next chunk of an X11 → Wayland INCR transfer (a correct 3 MB paste ended after 96–164 KiB); an X11 owner that vanished in the middle left its Wayland receiver waiting forever; an X11 requestor that never deleted its property made ri3 buffer the whole Wayland clipboard | not reported yet |
| `xwayland/xwm: Validate XDND drop source before ending drag` | a forged `XdndDrop` from another X11 client ended the real drag without its data | not reported yet |
| `xwayland/xwm: Bound idle transfers and validate XDND messages` | an X11 owner that withheld the final INCR chunk kept a Wayland receiver open; an X11 requestor that never deleted its property kept a writer open; forged XDND messages with a foreign source or wrong target could poison or end an active drag, and an unbounded `XdndTypeList` could consume time and memory | not reported yet |
| `drm: Allow isolated frames to reach the display without waiting for vblank` | optional asynchronous primary plane flips with synchronized fallback | not submitted |
| `xwayland/xwm: Hold back commits while a window is resized` | X11 windows showed black for a frame where they grew: Xwayland could commit the frame between its resize and the window's | not reported yet |
| `xwayland/xwm: Keep a sync request when answering a ConfigureRequest` | X11 apps that size themselves to their contents (GTK 3 with wrapping text) showed black where they grew: the answer to their request ended the wait for them to draw | not reported yet |
| `xwayland/xwm: Stop holding back commits for a client that missed a sync request` | an X11 app that announces `_NET_WM_SYNC_REQUEST` but never answers stayed at its old size for the whole timeout (half a second) at every resize; after one missed answer it is still asked but not waited for until it answers again (`X11Surface::sync_request_missed`), and a counter change that answers nothing is no ack | not submitted |
| `xwayland/xwm: Set the sync request timeout without waiting for the X server` | each resize of an app with `_NET_WM_SYNC_REQUEST` waited twice for Xwayland's answer, and a stuck Xwayland stopped ri3 there | not reported yet |
| `xwayland/xwm: Let the compositor hold back commits via _XWAYLAND_ALLOW_COMMITS` | non-sync X11 apps (such as xterm) committed an unredrawn buffer on `ConfigureWindow` and lost a frame to `wl_surface.frame` | not reported yet |
| `xwayland: Allow creating XWaylandClientData for an externally managed Xwayland` | every ri3 under `ri3-session` left a defunct `Xwayland` stand-in child until Xwayland disconnected | not reported yet |
| `wayland/shell/xdg: Ignore popup pre-commit hook after xdg_popup is destroyed` | committing a `wl_surface` after destroying its `xdg_popup` (Thunderbird, Chromium) logged `surface missing from known popups` | not reported yet |
| `drm/compositor: Add cursor buffer cache, cursor-only update fast path, and primary_plane_rendered` | moving the mouse redrew the whole picture for every frame and uploaded a new cursor buffer each time: now a move commits only the cursor plane, with its buffers cached | not reported yet |
| `egl: Skip redundant eglMakeCurrent when context and surfaces match` | each GLES frame called `eglMakeCurrent` several times even when the same context and surfaces were already current | not submitted |
| `renderer/gles: Cache texture FBOs, skip single-context sync fences and redundant frame GL state` | binding a `GlesTexture` or `Dmabuf` created, validated (`glCheckFramebufferStatus`) and deleted an FBO on every frame; single-context GLES also created/waited `GLsync` fences on every texture draw and re-issued redundant blend, program, filter and projection state (note for upstream: textures uploaded before a shared context is later created via `EGLContext::new_shared` have no `TextureSync` fence until written in shared mode) | not submitted |
| `renderer, xdg, space: Avoid per-frame allocations in solid elements, toplevel state, Space::refresh and single_renderer` | per-frame heap allocations in `SolidColorRenderElement::opaque_regions`, `ToplevelState` (`ToplevelStateSet`/`WmCapabilitySet`), `Space::refresh` and single-GPU `GpuManager::single_renderer` | not submitted |
| `renderer/pixman: Copy shm buffers of surfaces into images of the renderer's own` | the pixman renderer drew from the client's buffer itself, so it could not give the buffer back before the next one came; the copy costs one image per mapped surface | not submitted |
| `renderer/utils: Allow releasing shm buffers once they are imported` | smithay kept every buffer until the client attached the next one: GTK 3 took a new buffer and pool for nearly every frame, foot a second one; 2000 page faults for a window of 1920x1080 (`RendererSurfaceState::release_shm_buffer`, which ri3 calls at each commit, `backend::release_shm`) | not submitted |
| `renderer/damage: Optionally leave an older framebuffer alone when nothing changed` | a commit that changed nothing on the screen (Chromium redraws a corner of its shadow, which ri3 cuts off, after every change of focus) made a whole frame that drew the frame before once more: the monitor's swapchain flips between two buffers, and the tracker brought the older one up to date although nothing was new. One frame in three of a change of focus to or from Chromium (`OutputDamageTracker::set_skip_unchanged`, which `DrmCompositor` uses) | not submitted |
| `renderer/pixman: Copy opaque regions of textures instead of blending them` | drawing with the processor blended every window with an alpha channel (OVER, 4.3 instructions a pixel) also where it said it is opaque; copying (SRC) is 0.8, as the GLES renderer already did | not submitted |
| `wayland/seat: Upgrade only the focused client's pointers for pointer events` | every motion and frame event upgraded the handle of every client's `wl_pointer`, locking the display's state twice for each, only to keep those of the focused client: now the client is compared first | not submitted |
| `utils/user_data, compositor/cache: Find values by their TypeId` | every lookup of a surface's user data or cached state asked each value before the one it wanted for its type, a call through its vtable each; each value now keeps its `TypeId`: 2.6 % of ri3's instructions per frame of a video | not submitted |
| `renderer: Hash element ids with foldhash` | the damage tracker, `DrmCompositor` and `RenderElementStates` hash element ids about six times per element and frame, with SipHash 7 % of the instructions of a frame (`IdHasher`; `RenderElementStates::states` has it as its hasher) | not submitted |
| `renderer: Hash renderer contexts with foldhash` | the same for the textures of a surface or memory buffer, kept by the renderer's context and looked up at every commit and frame | not submitted |
| `renderer/damage: Ask each element for its geometry once a frame` | the damage tracker asked each element for its geometry four times, looked its last state up twice and a new render state twice: 2 % of a frame | not submitted |
| `desktop/space: Ask which elements are on an output without collecting their outputs` | going through a monitor's windows with `outputs_for_element` looked each up twice and collected its outputs into a new `Vec`, for frame callbacks, presentation and dmabuf feedback at every frame (`Space::elements_on_output`, `is_element_on_output`) | not submitted |
| `desktop/space: Let the compositor limit the outputs of an element to a part of the space` | a window entered every monitor its bounding box overlapped: Chromium's shadow margin of 10 px (also when tiled), or its buffer from before going fullscreen shown for a frame in its new place, made it enter the monitor next to its own, on which ri3 draws nothing of it, and count there for frame callbacks, damage and where its popups fit; ri3 limits each window to the monitors that show it (`Space::set_element_output_clip`) | not submitted |
| `desktop/space: Put an element with nothing to show on no output` | a window before its first buffer entered the output its location lay within (an empty bounding box inside an output counted as overlapping it) and was left by its surface at once: a new window later with its first picture than its layout waited got `leave` and `enter` of its own monitor, which ri3 had told it before that picture (Chromium as it starts) | not submitted |
| `renderer/utils: Allow releasing the shm buffer of a held-back first commit before it is applied` | a new window whose first picture waited for the other windows of its layout got its turn to draw the next picture at once (ri3 lets it draw ahead), but its shm buffer back only when the layout was shown: GTK 3 took a new buffer and pool for that picture, foot a second buffer it keeps (`release_pending_shm_buffer`, which ri3 calls as it holds such a commit back, `backend::release_held_shm_buffer`) | not submitted |
| `renderer/damage, drm, geometry: Speed up opaque region subtraction and skip unchanged opaque diffs` | every frame subtracted its opaque regions from those of the frame before (to damage what they no longer cover), also where they were the same, and checked each element against the opaque regions above it one at a time, working out the element's edges anew for each: 6 % of ri3's instructions for a workspace switch among 50 windows (drawing with the GPU), 2.4 % of a video frame (`frame_cost.sh`) | not submitted |
| `renderer/damage: Keep the state of elements that stay where they were` | at every frame the damage tracker looked each element's last state up by its id, went through all last states for elements that are gone and built its map of states anew, hashing every id again, also when the elements were those of the frame before in the same places (each picture of a video): 3 % of ri3's instructions per picture (`frame_cost.sh`) | not submitted |
| `renderer/damage: Draw elements with the geometry the damage pass found` | drawing asked every element for its geometry again, found its opaque regions from the end of the list and looked up whether it needs its framebuffer captured, which only a framebuffer effect can: 1 % of a picture | not submitted |

To try out a change, commit it on a branch of `refs/smithay` (from `ri3` of the fork) and build ri3 against that checkout
with a `[patch."https://github.com/kaaboaye/smithay"]` section in the root Cargo.toml naming `refs/smithay` and
`refs/smithay/smithay-drm-extras`. Once the commit is on `ri3` of the fork, the section goes and `crates/ri3/Cargo.toml`
names the commit.

Other things ri3 does differently from smithay live in ri3 itself, for example text input and input methods
(`crates/ri3/src/text_input.rs`, `input_method.rs`) and layout transactions.

## Moving to a newer smithay

    git clone https://github.com/kaaboaye/smithay && cd smithay
    git remote add upstream https://github.com/Smithay/smithay && git fetch upstream
    git checkout ri3 && git rebase upstream/master     # drop the fixes upstream has taken
    git push --force-with-lease origin ri3

Then put the new commit into `crates/ri3/Cargo.toml` (both `smithay` and `smithay-drm-extras`), and run all checks,
the GPU scenarios and `tests/vm/run.sh`: smithay changes reach every part of ri3.
