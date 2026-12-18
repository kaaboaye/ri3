# Protocol support

Status of Wayland protocols, X11/EWMH interfaces and desktop portals in ri3.

The gap list below was audited in December 2026 against seven Wayland compositors (sway, labwc, river, Hyprland, jay, niri and cosmic-comp; "of 7" below) and common client toolkits/apps (Chromium, Chrome, Electron, GTK 3/4, Qt 6, SDL 3, Mesa, Xwayland and Thunderbird).

## Implemented

- **Windows & surfaces:** `xdg-shell` (floating windows follow a header bar the app draws: `move` and `resize`), `xdg-decoration`, `kde-server-decoration`, `xdg-activation`, `xdg-foreign`, `xdg-toplevel-icon`, `xdg-toplevel-drag` (a detached window floats and follows the pointer during the drag, reattaches when dropped onto an accepting target such as a browser's tab bar without intermediate relayout, tiles next to the window under the pointer when dropped outside, and reverts to its original workspace and neighbor on `Escape`), `xdg-session-management` (`xdg_session_manager_v1`: persists bounded per-session window placement in `$XDG_STATE_HOME/ri3/xdg-sessions.json`; hidden from agent sessions and sandboxes unless allowed via `sandbox_allow`), `xdg-dialog` (dialogs float, modal or not), `xdg-system-bell` (a window without the focus becomes urgent), `wlr-layer-shell`, `ext-session-lock`, `wlr-foreign-toplevel-management`, `ext-foreign-toplevel-list`, `ext-workspace` (other bars and pagers, i3's semantics), Xwayland.
- **X11 (EWMH, ICCCM):** what i3 answers: desktops for pagers, `wmctrl` and `xdotool` (`_NET_CURRENT_DESKTOP`, `_NET_WM_DESKTOP`, `_NET_DESKTOP_NAMES`, …), dock windows (`_NET_WM_WINDOW_TYPE_DOCK` and `_NET_WM_STRUT_PARTIAL`, placed in output `dockarea` containers above/below workspaces without stealing focus), `_NET_WM_VISIBLE_NAME` (from `title_format`), window icons from `_NET_WM_ICON` in titlebars (falling back to `.desktop` / icon theme lookup), sticky windows, `_NET_CLOSE_WINDOW`, `_NET_MOVERESIZE_WINDOW` and `_NET_WM_MOVERESIZE` for floating windows, activation from pagers, `_NET_REQUEST_FRAME_EXTENTS`, i3's `I3_SYNC`, iconic state refused (Wine), modal windows float, windows that open fullscreen go to the monitor they cover, resized windows are shown once they have drawn their new size if they support `_NET_WM_SYNC_REQUEST`. `tests/e2e/ewmh.sh` compares this with the real i3.
- **Buffers & rendering:** `linux-dmabuf`, `linux-drm-syncobj`, `viewporter`, `fractional-scale`, `presentation-time`, `single-pixel-buffer`, `alpha-modifier`, `content-type` (video and games make their monitor draw each frame right after the previous one), `fifo` and `commit-timing` (Mesa's Vulkan keeps the monitor's pace with them; pictures nobody sees come once a second), `tearing-control` (a fullscreen window whose own buffer is on the monitor may tear, where the driver can flip asynchronously).
- **Input:** `cursor-shape`, `relative-pointer`, `pointer-constraints`, `pointer-warp`, `pointer-gestures`, `tablet-v2` (stylus proximity, motion, pressure, tilt, distance, rotation, slider, wheel, buttons and tool cursors from libinput; emulates pointer motion and clicks on surfaces without a tablet seat and on ri3 decorations/prompts; advertised under `ri3-session` once the keeper supports tablet farewells), `virtual-keyboard`, `virtual-pointer`, `text-input-v3`, `input-method-v2`, `keyboard-shortcuts-inhibit`, `xwayland-keyboard-grab`, `ext-idle-notify`, `idle-inhibit`.
- **Clipboard & drag-and-drop:** core data device, primary selection, `wlr-data-control`, `ext-data-control`, drag-and-drop with drag icons including Wayland <-> X11 (XDND).
- **Outputs & capture:** `xdg-output`, `wlr-output-management`, `wlr-output-power-management`, `wlr-gamma-control` (night light), `wlr-screencopy`, `ext-image-copy-capture` of outputs and of single windows (`ext-foreign-toplevel-image-capture-source`, `grim -T`).
- **Sandboxes:** `security-context`. Apps in a Flatpak see none of what would let them watch or act as the user behind the portal's back (screen capture, data control, window and workspace lists, monitor settings and gamma, virtual input and input methods, the lock screen, layer-shell); `sandbox_allow` in the config allows a group for an app ([configuring.md](configuring.md#apps-in-a-sandbox-flatpak)). Programs of agent sessions that connect to the user's desktop get none of it either.
- **Other:** `wl_fixes`.
- **Desktop portals:** `ScreenCast`, `Screenshot` (v2, including `PickColor`), `GlobalShortcuts`, `RemoteDesktop` (v2, D-Bus input and EIS/`libei`, standalone or combined with `ScreenCast`, HMAC-signed persistent grants), `InputCapture` (v2, monitor-edge pointer barriers and EIS/`libei`, HMAC-signed persistent grants). All `impl.portal` interfaces verify that calls come from the current `org.freedesktop.portal.Desktop` bus owner.
- **IPC:** i3 4.25 IPC protocol (complete).

## Missing (in planned priority order)

| Protocol / feature | Compositors | Reason | Forwarded by `ri3-session` |
| --- | --- | --- | --- |
| **Larger features** | | | |
| `color-management`, `color-representation`, HDR output | 5 of 7 | Requested by 8 of the audited clients | no |

**Not planned:** `drm-lease` (VR headsets), `transient-seat`, `export-dmabuf` (superseded by `ext-image-copy-capture`), legacy `text-input` versions, `background-effect` (i3 does not blur backgrounds).

## Implementation notes for contributors

- A protocol is only advertised once all of its requests behave sensibly. Advertising a global while silently ignoring requests misleads clients. Because smithay's handler traits provide empty default methods (which once caused `xdg_toplevel.set_fullscreen` to be missed), review every trait method when implementing a protocol or upgrading smithay.
- `ri3-session` only forwards Wayland globals it knows how to replay (`globals()` in [`crates/ri3-keeper/src/protocols.rs`](../crates/ri3-keeper/src/protocols.rs)). Because `ri3-session` only updates on the next login, newly forwarded protocols become active after logging out and back in. Added in December 2026 and so active only after that: `ext-workspace`, `security-context` (ri3-session listens on the sandbox's socket itself), `pointer-warp`, `wl_fixes`, `xdg-toplevel-drag`, `xdg-session-management`.
