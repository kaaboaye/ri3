# What ri3 offers to apps, and what is missing

Compared in December 2026 with the sources of sway, labwc, river, Hyprland, jay, niri and cosmic-comp ("of 7" below), and
with what the programs on the developer's machine ask for (the interface names in Chromium, Chrome, T3 Code, GTK 3 and 4,
Qt 6, SDL 3, Mesa, Xwayland, Thunderbird).

A protocol is done when every request does something sensible. Announcing one and ignoring a request is worse than not
having it: the app believes it worked. smithay's handler traits have empty default methods, so nothing warns about that
(`xdg_toplevel.set_fullscreen` was lost this way). Look through them when adding a protocol or updating smithay.

`ri3-session` only lets protocols through that it understands (`globals()` in `crates/ri3-keeper/src/protocols.rs`). It is
replaced at login, so a protocol that is new there works from the next login on.

## Missing, in the order to do them

| what | who has it | why | known to ri3-session |
| --- | --- | --- | --- |
| **1. Noticed every day** | | | |
| Picture under the pointer while dragging (`wl_data_device.start_drag` icon) | all | ri3 gets it and draws nothing: dragging files, tabs or text looks broken | yes |
| `text-input-v3`, `input-method-v2` | 7 of 7 | asked for by 6 of the programs. Emoji and IME input; dictation can insert text in any language without a keyboard layout | yes |
| Portal `GlobalShortcuts` | Hyprland | keys an app gets everywhere, press and release: push-to-talk | - |
| Portal `Screenshot`, with `PickColor` | sway, Hyprland | without it screenshot and color tools of apps and Flatpaks fail | - |
| `keyboard-shortcuts-inhibit`, `xwayland-keyboard-grab` | 4 of 7 | remote desktops and virtual machines (Remmina) get Mod+… themselves | the first |
| X11: sticky, `_NET_WM_DESKTOP`, `_NET_CURRENT_DESKTOP`, `_NET_CLOSE_WINDOW` from clients | i3 | i3 answers these | - |
| **2. Small, smithay has most of it** | | | |
| `gamma-control` | 6 of 7 | night light (gammastep, wlsunset) | yes |
| `ext-workspace` | 7 of 7 | workspaces in other bars, docks and pagers | no |
| `security-context` | 7 of 7 | Flatpaks must not capture the screen or read the clipboard behind the portal's back | no |
| `xdg-dialog`, `xdg-system-bell` | 4, 1 | modal dialogs float; a bell makes the window urgent | yes |
| `content-type`, `tearing-control`, `fifo`, `commit-timing` | 4, 5, 2, 2 | games and video: Mesa's Vulkan and SDL 3 ask for them | yes |
| `pointer-gestures` | 7 of 7 | pinch and swipe on touchpads | yes |
| `virtual-pointer`, capture of single windows (`ext-foreign-toplevel-image-capture-source`) | 6, 6 | automation; OBS and `grim` without the portal | yes |
| `alpha-modifier`, `pointer-warp`, `wl_fixes` | 6, 2 | cheap | the first |
| **3. Big** | | | |
| `color-management`, `color-representation`, HDR output | 5 of 7 | asked for by 8 of the programs | no |
| `xdg-toplevel-drag` | jay | browser tabs are dragged out as the window itself | no |
| Portals `RemoteDesktop`, `InputCapture` (libei) | Hyprland | controlling this machine from another one | - |
| `tablet-v2` | 7 of 7 | drawing tablets | yes |
| `xdg-session-management` | jay | apps get their windows back where they were after a login | no |

Not planned: `drm-lease` (VR headsets), `transient-seat`, `export-dmabuf` (replaced by image-copy-capture), old versions of
text-input, `background-effect` (i3 has no blur).

## There

Windows: `xdg-shell`, `xdg-decoration` and KDE's, `xdg-activation`, `xdg-foreign`, `xdg-toplevel-icon`, `layer-shell`,
`session-lock`, `wlr-foreign-toplevel-management`, `ext-foreign-toplevel-list`, Xwayland. Pictures: `linux-dmabuf`,
`linux-drm-syncobj`, `viewporter`, `fractional-scale`, `presentation-time`, `single-pixel-buffer`. Input: `cursor-shape`,
`relative-pointer`, `pointer-constraints`, `virtual-keyboard`, `idle-notify`, `idle-inhibit`. Clipboard: core, primary
selection, `data-control` (wlr and ext). Screens: `xdg-output`, `output-management`, `output-power-management`. Capture:
`wlr-screencopy`, `ext-image-copy-capture` of outputs, the ScreenCast portal. Control: i3's IPC, complete.
