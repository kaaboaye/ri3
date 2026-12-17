# Protocol support

Status of Wayland protocols, X11/EWMH interfaces and desktop portals in ri3.

The gap list below was audited in December 2026 against seven Wayland compositors (sway, labwc, river, Hyprland, jay, niri and cosmic-comp; "of 7" below) and common client toolkits/apps (Chromium, Chrome, Electron, GTK 3/4, Qt 6, SDL 3, Mesa, Xwayland and Thunderbird).

## Implemented

- **Windows & surfaces:** `xdg-shell`, `xdg-decoration`, `kde-server-decoration`, `xdg-activation`, `xdg-foreign`, `xdg-toplevel-icon`, `wlr-layer-shell`, `ext-session-lock`, `wlr-foreign-toplevel-management`, `ext-foreign-toplevel-list`, Xwayland.
- **Buffers & rendering:** `linux-dmabuf`, `linux-drm-syncobj`, `viewporter`, `fractional-scale`, `presentation-time`, `single-pixel-buffer`.
- **Input:** `cursor-shape`, `relative-pointer`, `pointer-constraints`, `virtual-keyboard`, `text-input-v3`, `input-method-v2`, `keyboard-shortcuts-inhibit`, `xwayland-keyboard-grab`, `ext-idle-notify`, `idle-inhibit`.
- **Clipboard & drag-and-drop:** core data device, primary selection, `wlr-data-control`, `ext-data-control`, drag-and-drop with drag icons including Wayland <-> X11 (XDND).
- **Outputs & capture:** `xdg-output`, `wlr-output-management`, `wlr-output-power-management`, `wlr-screencopy`, `ext-image-copy-capture` (outputs).
- **Desktop portals:** `ScreenCast`, `Screenshot` (v2, including `PickColor`), `GlobalShortcuts`.
- **IPC:** i3 4.25 IPC protocol (complete).

## Missing (in planned priority order)

| Protocol / feature | Compositors | Reason | Forwarded by `ri3-session` |
| --- | --- | --- | --- |
| **1. Daily X11 gaps** | | | |
| X11: `sticky`, `_NET_WM_DESKTOP`, `_NET_CURRENT_DESKTOP`, `_NET_CLOSE_WINDOW` from clients | i3 | Expected by i3 workflows and X11 tools (`wmctrl`, `xdotool`) | — |
| **2. Smaller protocols (mostly supported by smithay)** | | | |
| `gamma-control` | 6 of 7 | Night light (`gammastep`, `wlsunset`) | yes |
| `ext-workspace` | 7 of 7 | External bars, docks and pagers | no |
| `security-context` | 7 of 7 | Prevent Flatpaks from bypassing portals for screen capture or clipboard | no |
| `xdg-dialog`, `xdg-system-bell` | 4, 1 | Floating modal dialogs; urgency hint on bell | yes |
| `content-type`, `tearing-control`, `fifo`, `commit-timing` | 4, 5, 2, 2 | Requested by Mesa Vulkan and SDL 3 for games and video | yes |
| `pointer-gestures` | 7 of 7 | Touchpad pinch and swipe gestures | yes |
| `virtual-pointer`, `ext-foreign-toplevel-image-capture-source` | 6, 6 | Input automation; single-window capture in OBS and `grim` without portal | yes |
| `alpha-modifier`, `pointer-warp`, `wl_fixes` | 6, 2, — | Small protocol additions | `alpha-modifier` only |
| **3. Larger features** | | | |
| `color-management`, `color-representation`, HDR output | 5 of 7 | Requested by 8 of the audited clients | no |
| `xdg-toplevel-drag` | jay | Detaching browser tabs directly as windows | no |
| Portals `RemoteDesktop`, `InputCapture` (`libei`) | Hyprland | Remote input sharing between machines | — |
| `tablet-v2` | 7 of 7 | Drawing tablets | yes |
| `xdg-session-management` | jay | Restoring app window positions across logins | no |

**Not planned:** `drm-lease` (VR headsets), `transient-seat`, `export-dmabuf` (superseded by `ext-image-copy-capture`), legacy `text-input` versions, `background-effect` (i3 does not blur backgrounds).

## Implementation notes for contributors

- A protocol is only advertised once all of its requests behave sensibly. Advertising a global while silently ignoring requests misleads clients. Because smithay's handler traits provide empty default methods (which once caused `xdg_toplevel.set_fullscreen` to be missed), review every trait method when implementing a protocol or upgrading smithay.
- `ri3-session` only forwards Wayland globals it knows how to replay (`globals()` in [`crates/ri3-keeper/src/protocols.rs`](../crates/ri3-keeper/src/protocols.rs)). Because `ri3-session` only updates on the next login, newly forwarded protocols become active after logging out and back in.
