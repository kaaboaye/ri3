# Configuring ri3

ri3 loads `~/.config/ri3/config` if it exists, otherwise `~/.config/i3/config` (and i3's standard fallback paths). It understands i3 4.25 syntax and adds sway-compatible `output` and `input` directives plus Wayland-specific options.

To share a config with i3, put `include ~/.config/i3/config` in `~/.config/ri3/config` and place ri3-specific directives alongside it. Bindings in `~/.config/ri3/config` replace matching bindings from included files regardless of whether they appear before or after the `include` (see [moving-from-i3.md](moving-from-i3.md#how-ri3-reads-an-i3-config)).

## Monitors

Without configuration, every monitor uses its preferred mode at scale 1, arranged left to right in discovery order. The `output` directive (sway syntax) applies at startup, on `reload` and when monitors are hotplugged. Multiple lines for the same output merge:

```
output <name> [mode <width>x<height>[@<rate>Hz]] [position <x> <y>] [scale <factor>]
              [transform normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270] [enable|disable]
```

`<name>` can be:

- The kernel connector name (`DP-1`, `HDMI-A-1`, `eDP-1`; list with `ri3-msg -t get_outputs` or `ls /sys/class/drm`).
- An X11 driver name such as `DisplayPort-0` (see [output name mapping](moving-from-i3.md#how-ri3-reads-an-i3-config)).
- `"make model serial"` as logged at `monitor connected` (follows the monitor across ports).
- `*` to match all outputs.

Positions and sizes are in logical pixels: a 3840x2160 monitor at `scale 1.5` is 2560x1440 logical pixels. Rotations are clockwise. Omitting `@<rate>Hz` uses the preferred refresh rate for that mode.

Example (1440p monitor on the left, 4K monitor scaled to 1.5 on the right):

```
output DP-1 mode 2560x1440@144Hz position 0 0
output DP-3 mode 3840x2160@60Hz scale 1.5 position 2560 0
```

Omitting `position` places outputs left to right automatically. Clients supporting `wp-fractional-scale-v1` (GTK 4, Qt 6, Chromium, Firefox, `foot`) render natively at fractional scales like `1.5`; older clients render at the next integer scale and are downscaled. Titlebars render at physical resolution.

When a monitor is unplugged or disconnects on sleep (common with DisplayPort), its workspaces move to an active output and return when the monitor reconnects.

`wlr-randr` and `kanshi` work via `wlr-output-management`; runtime changes persist until the next `reload`.

Night light: `exec wlsunset -l LATITUDE -L LONGITUDE` (or `gammastep`, the Wayland successor of redshift) sets the monitors' gamma ramps through `wlr-gamma-control`, one program per monitor. The ramps survive a restart of ri3 and a visit to another console, and are reset when the program ends. Monitors without ramps (often in virtual machines) are left out.

### Tearing on input

On a physical display, ri3 can show the answer to a key or mouse button press without waiting for the next refresh, as i3 without a compositor does. This reduces latency but can show parts of two frames at once. The answer is the first frame after the action and what windows the action told something (a new layout, a new size, the focus, a tab that comes into view) draw in answer to it, at most two pictures each, such as a terminal's first picture and its text after it; what several windows draw in answer to the same change comes in one frame. The display must have been quiet for 100 ms, and only frames within 100 ms of the action qualify, at most eight. Continuous updates (scrolling, a terminal's output, a video, animations) use vsync, as do displays that cannot flip asynchronously.

To always wait for the next refresh, set `tearing_on_input disabled`. The default is `tearing_on_input enabled`.

### Immediate resize layout

By default, a layout change that resizes windows waits (up to 30 ms) for them to draw at their new sizes so the screen changes atomically in one frame. To show the new layout immediately like on X11 — each window's new contents follow as soon as it has drawn them; until then it keeps its old contents where they were along an edge of its place that stayed, cut off at its place, and the rest is filled with its background color — set `immediate_resize enabled`. The first change then comes within a millisecond or two instead of when the slowest window has drawn (5–12 ms), the finished picture as before or up to a few milliseconds later: the screen is drawn once more in between. The default is `immediate_resize disabled`. New windows still wait for their first picture (their place shows the background of their app's last picture, or `client.background`, if they take longer than 30 ms), and focus/tab/workspace switches still wait for windows to draw their new state.

Games and other apps can ask to tear themselves (`tearing-control`; Mesa does for Vulkan's immediate present mode, Xwayland for X11 games that present asynchronously). ri3 lets them only while the window is fullscreen and its own buffer is on the monitor, so nothing else is torn with it, and only on displays that can flip asynchronously. `tearing_on_input` does not affect this.

## Keyboard, mouse and touchpad

ri3 configures input devices directly with sway's `input` directive instead of X11 tools (`setxkbmap`, `xset r rate`, `xinput`, `/etc/X11/xorg.conf.d`):

```
input type:keyboard {
    xkb_layout us
    xkb_options caps:escape
    repeat_delay 250
    repeat_rate 40
}
input type:touchpad {
    tap enabled
    natural_scroll enabled
    dwt enabled
}
input type:pointer accel_profile flat
```

Identifiers can be `*`, a device type (`type:keyboard`, `type:pointer`, `type:touchpad`, `type:touch`, `type:tablet_tool`, `type:switch`), or a specific device as `vendor:product:name` (logged at `input device` on connection, matching `swaymsg -t get_inputs`). More specific rules take precedence.

Supported options (boolean options accept `enabled` or `disabled`):

- **Keyboard:** `xkb_layout`, `xkb_variant`, `xkb_options`, `xkb_model`, `xkb_rules`, `xkb_numlock`, `xkb_capslock`, `repeat_delay` (ms), `repeat_rate` (keys/s).
- **Pointer and touchpad:** `natural_scroll`, `tap`, `tap_button_map lrm|lmr`, `accel_profile flat|adaptive`, `pointer_accel -1..1`, `left_handed`, `middle_emulation`, `dwt`, `scroll_method two_finger|edge|on_button_down|none`, `scroll_factor`, `click_method button_areas|clickfinger`.

Rules apply at startup, on `reload` and on device hotplug. If an individual keyboard has its own `xkb_*` settings, typing on it switches to its layout. Agent sessions use the active keyboard layout.

### Mouse behavior

Mouse interaction matches i3: clicking titlebars or tabs focuses windows, scrolling on tab bars switches tabs, `floating_modifier` + left-drag moves floating windows and + right-drag resizes (including tiled windows at the nearest border), border dragging resizes, `tiling_drag` moves tiled windows by titlebar or modifier (hold `tiling_drag swap_modifier` to swap), `bindsym button1..9` supports `--whole-window`, `--border`, `--exclude-titlebar` and `--release`, and `focus_follows_mouse` and `mouse_warping` work as in i3.

Any key press cancels a window drag; application drag-and-drop (files, links) is cancelled only by `Escape` so workspace keybindings remain usable mid-drag. Games and 3D apps can lock or confine the pointer.

A floating window follows its own header bar (GTK's, on Wayland and X11) as with `floating_modifier`; tiled windows stay where they are, as in i3. Touchpad swipes, pinches and holds go to the window under the pointer, which may use them (zooming, going back in a browser).

## Remote desktops and virtual machines

This desktop can be controlled remotely in two ways:

- **Desktop portals (`RemoteDesktop` and `InputCapture`):** Apps such as RustDesk, GNOME Connections, Chrome Remote Desktop, wayvnc (portal mode) and Input Leap / Deskflow use ri3's `RemoteDesktop` and `InputCapture` portals (both direct D-Bus input and `libei`/EIS, optionally combined with `ScreenCast` in one session). See [Remote control and input capture](#remote-control-and-input-capture).
- **Direct virtual input protocols:** `wayvnc` and tools like `wlrctl` can also use `wlr-virtual-pointer` and `zwp-virtual-keyboard` outside a sandbox. Programs started inside an agent session that connect to your desktop instead of their own get neither.

Applications displaying another desktop (such as Remmina or virt-manager) can request all keyboard input—including ri3's bindings—while focused via `keyboard-shortcuts-inhibit` (Wayland) or keyboard grabs (X11).

**Press `Super+Escape` to take bindings back** (press again to return them to the app). This works out of the box regardless of `$mod` unless overridden by a `bindsym --inhibited` rule. Moving focus to another window with the mouse also restores ri3's bindings.

```
# Runs even while an app inhibits shortcuts (sway syntax)
bindsym --inhibited $mod+Shift+q kill

# Never allow shortcut inhibition for matching windows
for_window [class="^chromium$"] shortcuts_inhibitor disable
```

Use `ri3-msg shortcuts_inhibitor disable` (or `enable`) to toggle the focused or matched window at runtime. The setting persists across restarts. `Ctrl+Alt+F1`–`F12`, `Ctrl+Alt+BackSpace`, the lock screen, mouse bindings and `floating_modifier` are never inhibited.

## Locking, idle and monitor power

Use `swaylock` and `swayidle` in place of `i3lock`, `xss-lock` and `xset dpms` (see [moving-from-i3.md](moving-from-i3.md#locking-and-suspending) for a complete config snippet). Monitors can be turned off with sway's `output <name|*> power off|on|toggle` command or any `wlr-output-power-management` client (`wlopm`); when all monitors are off, any key or pointer input turns them back on.

Visible windows playing video (such as `mpv`, Firefox or Chromium) inhibit idle timeouts while the session is unlocked.

While locked, only the lock screen is rendered (including to screenshots and screen shares), all input goes exclusively to the locker, and compositor bindings—including `Ctrl+Alt+BackSpace`—are disabled (VT switching still works). If the locker crashes, the screen remains locked and black; recover from another VT or SSH by launching a new locker:

```sh
I3SOCK=$(ls "$XDG_RUNTIME_DIR"/ri3/ipc-socket.*) ri3-msg exec swaylock
```

## Screenshots, recording and the clipboard

`grim` (full screen, `grim -o DP-1`, or a region with `grim -g "$(slurp)"`) and `wf-recorder` work via `wlr-screencopy` and `ext-image-copy-capture`. The pointer is not captured. A single window, also while it is on another workspace or in a background tab: `grim -T ID` with the window's identifier from `ext-foreign-toplevel-list` (as `lswt` prints it); it comes without ri3's border, and not while the screen is locked.

```
# Copy full screen or selected region to clipboard (Escape leaves clipboard unchanged)
bindsym Print exec grim - | wl-copy -t image/png
bindsym $mod+Shift+s exec region=$(slurp) && grim -g "$region" - | wl-copy -t image/png
```

Clipboard utilities (`wl-copy`, `wl-paste`, `--primary`) and clipboard managers (`cliphist`, `clipman`, `wl-paste --watch`) work without needing a focused window. Wayland and X11 apps share both the clipboard and primary selection.

To disable middle-click paste, add:

```
primary_selection disabled
```

Like sway, this stops advertising the primary selection protocol to newly started Wayland apps (after a `reload`) and stops syncing Wayland selections to X11. Standard text selection and Ctrl+C / Ctrl+Shift+C copy are unaffected.

Agent sessions have isolated displays and clipboards: nothing inside an agent session can capture your screen or read your clipboard.

## Input methods, dictation and programs that type

`fcitx5` works out of the box via `input-method-v2` and `text-input-v3`:

```
exec --no-startup-id fcitx5
```

Do not set `GTK_IM_MODULE` or `QT_IM_MODULE` for Wayland apps. Candidate popups appear at the cursor in `foot`, GTK and Chromium (older Chromium/Electron versions need `--enable-wayland-ime`). `ibus` uses the same protocols (untested); X11 apps use XIM as usual. Compositor keybindings take priority over input methods, and input methods receive no input while the screen is locked.

### Programs that insert text

Dictation tools and similar programs have two Wayland interfaces:

| | `zwp_input_method_v2` | `zwp_virtual_keyboard_v1` (used by `wtype`) |
| --- | --- | --- |
| Mechanism | Commits UTF-8 strings up to 4000 bytes directly | Presses keys using a custom keymap |
| Coverage | Text fields in `text-input-v3` apps (`foot`, GTK, Chromium; Qt untested) | All windows including X11 (first characters of an unusual keymap may misfire on X11) |
| Extras | Preedit text, surrounding text, password-field awareness | Key combinations, Enter, Ctrl+V |
| Limits | Exclusive (returns `unavailable` while `fcitx5` is running) | Triggers compositor bindings; temporarily changes active keymap |

Recommended flow: try `zwp_input_method_v2` first and fall back to `zwp_virtual_keyboard_v1`:

1. Bind `zwp_input_method_v2` on the seat. On `unavailable`, fall back to virtual keyboard.
2. Wait up to 500 ms for `activate` and `done`. If none arrive (no text field focused, X11 window or agent session), fall back to virtual keyboard.
3. Send `commit_string`, then `commit` with the current `done` serial. Text aimed at a field that lost focus is dropped.
4. Disconnect once done so other input methods can connect. Use `set_preedit_string` while connected for uncommitted text.

See [`crates/ri3-bar/examples/input_method_client.rs`](../crates/ri3-bar/examples/input_method_client.rs) for a working example (`type TEXT`). Known client quirks: `foot` can drop text arriving at the exact instant rapid output moves the cursor (4–9 of 200 insertions at 1000 cursor moves/s), and Chromium only reports an autofocused input field after a click or window focus change.

Neither protocol, nor a virtual pointer, is exposed inside agent sessions; use `ri3-agent type` there.

## Launchers, window switchers and taskbars

`rofi` (2.0 or later), `fuzzel` and `wofi` work as layer-shell overlays with keyboard focus. Window switchers (`rofi -show window`) and external taskbars (such as `waybar`) use `wlr-foreign-toplevel-management` and `ext-foreign-toplevel-list` to focus, close and fullscreen windows. Scratchpad windows appear as minimized, and minimizing a window moves it to the scratchpad. An agent session appears as a single window; windows inside it are not exposed.

Other bars, docks and pagers see the workspaces through `ext-workspace` (waybar's `ext/workspaces`): one group per monitor in i3's order, which workspace each monitor shows and which are urgent. A click shows a workspace; a workspace can be moved to another monitor, and a new one made on a monitor (which shows it, as i3 has no empty hidden workspaces). X11 pagers, `wmctrl` and `xdotool` get the same through EWMH, as from i3. X11 docks (`_NET_WM_WINDOW_TYPE_DOCK` and `_NET_WM_STRUT_PARTIAL`, such as `polybar`, `tint2`, `xfce4-panel` and `lemonbar`) dock into each output's `topdock`/`bottomdock` area, reserve space alongside layer-shell bars, appear under `dockarea` in `get_tree`, and never take focus or match criteria. `ext-workspace` needs a `ri3-session` from the next login after the update.

## Apps in a sandbox (Flatpak)

Flatpak gives its apps a Wayland socket of their own (`security-context`). They get what they need for their windows, also all keys while they have the focus (`Super+Escape` takes them back), but nothing that would let them watch or act as you behind the desktop portal's back: no screen capture, no clipboard without a focused window, no list of windows or workspaces, no changes to the monitors (layout, power, gamma), no virtual keyboard, pointer or input method, no lock screen, no panels or other surfaces above windows. Screenshots, screen sharing and global shortcuts go through the portal, which asks. An app that needs one of these groups gets it by its app id:

```
# layer_shell, screen_capture, clipboard, windows, outputs, input, lock or session_management; one per line
sandbox_allow org.example.Panel layer_shell
```

It applies to apps that connect after a `reload`. With `ri3-session`, sandboxed apps stay over a restart like others, which needs a `ri3-session` from the next login after the update. Programs started inside an agent session that connect to your desktop instead of their own are treated the same, without exceptions.

## Agent sessions

An agent session (`ri3-agent session start NAME`) opens on your current workspace without stealing focus. Its window has app id `ri3-agent` and title `NAME (agent)`, changing to `NAME (you are in control)` whenever you click, type or scroll in it.

Use normal i3 rules to place or float agent sessions:

```
assign [class="^ri3-agent$"] 11: agents
for_window [class="^ri3-agent$" title="^upload"] floating enable
```

Closing the window stops the session and terminates its processes. Browser profiles persist in `~/.local/state/ri3/sessions/NAME`. Agent sessions require `dbus-daemon` (package `dbus`).

### Isolation and shared resources

| Resource | Behavior inside an agent session |
| --- | --- |
| Home directory, network | Shared with your user |
| Environment | Inherited, minus display, D-Bus and host `ri3` variables |
| Audio, 1Password (`op`), `ssh-agent`, `gpg-agent`, other socket services | Shared: entries in `$XDG_RUNTIME_DIR` are symlinked into the session's runtime dir (including sockets created after the session starts) |
| Display, clipboard, pointer, keyboard focus | Isolated |
| Light/dark theme, accent color, fonts | Mirrored live from your desktop portal |
| D-Bus session bus | Private bus; only starts `xdg-desktop-portal-gtk` (for file choosers) and the accessibility bus |
| `systemctl --user`, notifications, gvfs, dconf writes | Unavailable (dconf settings are read-only) |
| Desktop keyring | Unavailable (Chromium stores session profiles without it) |
| File chooser recent files | Separate per session |

Each session gets its own directory at `$XDG_RUNTIME_DIR/ri3/session-NAME`, with symlinks pointing to allowed host sockets so restarting a daemon inside the session replaces only the symlink. Host D-Bus sockets, Wayland sockets, systemd, dconf, document portal/gvfs mounts and single-instance sockets for VS Code and qutebrowser are excluded so apps cannot open windows on your desktop.

For the full CLI and MCP reference, see [for-agents.md](for-agents.md).

## Sound, network, Bluetooth and session controls

`ri3-bar` has a button of its own at its right end, on every monitor. It shows the output and its volume, and beside it only what there is to tell: the microphone while an app listens to it (highlighted) or while it is muted, the network on Wi-Fi or without a connection, Bluetooth while something is connected, and a monitor while the screen is shared. A click anywhere on it opens a panel for everything:

| Part | What it does |
| --- | --- |
| **Output, Input** | Every device with its own volume, also before you switch to it. A click on a name uses it; the symbol in the heading mutes the one in use. `›` beside "Output" has a checkbox for WirePlumber's "mute all outputs when headphones disconnect" (off unless you turn it on; needs WirePlumber 0.5.11) |
| **Playing now** | Each app's volume (click its symbol to mute it) and, by the button beside it, the output it plays on |
| **Ethernet, Wi-Fi** | The address; networks around, with the password typed in place; a button when a network wants a sign-in |
| **Bluetooth** | Connects paired devices and shows their battery; `Pair a new device…` looks for new ones |
| **Tailscale** | On and off, if `tailscaled` runs (below) |
| **Night light, Stay awake** | Warmer colors on all monitors; no idle timeout (also `night_light` and `stay_awake`, below) |
| **Lock, Power** | Locks the way `loginctl lock-session` does (see [Locking](#locking-idle-and-monitor-power)); suspend, log out, restart and power off, the last three asked twice |

On the bar, the wheel changes the output's volume by 2% and a middle click mutes it; over the microphone, while it is there, they do the same for the microphone. The panel says who listens and can stop the sharing.

With the keyboard: arrows or `h` `j` `k` `l` move and change volumes by 5%, `Enter` uses a device or folds a row out, `Space` or `m` switches or mutes, `Escape` closes.

```
# Opens and closes the panel on the focused monitor (also `open`, `close`, and a bar id at the end)
bindsym $mod+a bar controls toggle

# Warmer colors, 4500 K unless given; `enable`, `disable` and `toggle`. Not where wlsunset or gammastep control the monitor
bindsym $mod+n night_light toggle 3800

# No idle timeout: the screen is not locked or turned off by itself
bindsym $mod+c stay_awake toggle

# No controls on the bar (the default is enabled)
system_controls disabled
```

`night_light` and `stay_awake` last until you log out, also across restarts of ri3. `ri3-msg -t desktop` prints both, whether the screen is locked, and running screen casts.

**What it needs:** PipeWire with WirePlumber, NetworkManager, BlueZ, logind. What does not run has no controls. Networks that need more than a password (802.1X, WEP, hidden ones) and VPNs are set up with `nmtui`, `nmcli` or `nm-connection-editor`; once saved, such a Wi-Fi network can be chosen in the panel.

**nm-applet** is not started while the bar has these controls. To have it anyway (it also asks for the secrets of VPNs), start it with `exec nm-applet --indicator`.

**Tailscale** only lets root change its state, and a user it was told about. The first time you use the switch the panel asks how: `Disconnect once…` (or `Connect once…`) asks for an administrator's password for this time, `Always allow…` gives your user the right with `tailscale set --operator=USER`. Any program you run can then change Tailscale's settings; the checkbox `Switch without a password` takes it back. The password goes to your polkit agent's own window, never to the bar. Without an agent the panel shows the command for a terminal.

## Tray

`ri3-bar` implements `StatusNotifierItem` (SNI) and provides the `org.kde.StatusNotifierWatcher` registry itself—no separate tray daemon is needed, and applets may start before or after the bar. X11 XEmbed tray icons are not supported.

`tray_output` and `tray_padding` work as in i3 (default: first bar output; `tray_output none` disables the tray). Left-click activates an item (or opens its menu), right-click opens its menu, and middle-click and scroll are forwarded. Icons come from `gtk-icon-theme-name` in `~/.config/gtk-3.0/settings.ini`.

| Applet | Behavior on ri3 |
| --- | --- |
| `nm-applet` | Not started while the bar has [network controls of its own](#sound-network-bluetooth-and-session-controls). With `system_controls disabled`, `exec nm-applet` works as-is: ri3's stand-in adds `--indicator`; with it in the config it starts always |
| `blueman-applet` | `exec blueman-applet` works out of the box |
| `pasystray` | Requires a build with `libappindicator-gtk3`. Distribution packages built without it (such as Arch's) crash on Wayland, so ri3 skips starting them. The bar's own sound controls do the same |

If an expected icon does not appear, see [troubleshooting.md](troubleshooting.md#missing-tray-icons).

## Screen sharing

With [desktop portals](running.md#desktop-portals) installed, Chromium, Firefox, OBS and other PipeWire clients can share a monitor, a single window or a *group* (any layout container, such as a tabbed split or an entire workspace).

When an app requests a share (in Chromium: *Window* lists windows and groups, *Entire screen* lists monitors), ri3 dims the desktop, highlights available targets and shows a picker including hidden workspaces. Groups use i3's naming, such as `T[firefox foot]`. The group containing the focused window is preselected. Pick with a shortcut key, click, or arrow keys + Enter; `Escape` cancels.

**Apps that keep asking:** Every question of an app (what to share or take a picture of, a color, its shortcuts, remote control, input capture) takes the keyboard and the pointer, so ri3 limits them. An app has one question open or waiting at a time; another request is turned down at once. After you say no (or the app takes its question back), ri3 turns the app down by itself for 30 s, doubling with each further no in a row up to 15 minutes, and anew once you allow it something or an hour has passed; the first no to a picker or a list of shortcuts is free, as one may well cancel and try again at once. `Shift+Escape` on any question says no and blocks the app's questions until ri3 restarts. The log says why an app was not asked.

Shared groups update live without tabs, titlebars or borders (so titles of other tabs stay hidden):

- Switching tabs switches the shared frame.
- Moving windows into or out of the container adds or removes them (`move left`/`right`, or mark the group and use `move container to mark share`).
- Hidden workspaces keep rendering for the stream.
- Closing the last window in the group ends the share.
- Locking the screen freezes the stream on its last frame and blocks new shares.

On a GPU, frames stay in GPU memory via dmabuf when the client supports it (Chromium does); other clients receive shared-memory buffers.

### IPC control (`ri3-msg -t screencast`)

```sh
ri3-msg -t screencast                                     # list active casts and open picker
ri3-msg -t screencast '{"action":"pick","hint":"c"}'      # pick by hint (or "con_id":12, "output":"DP-1")
ri3-msg -t screencast '{"action":"cancel"}'               # cancel picker
ri3-msg -t screencast '{"action":"stop","cast":1}'        # stop an active cast
```

## Remote control and input capture

With [desktop portals](running.md#desktop-portals) installed, ri3 implements `org.freedesktop.impl.portal.RemoteDesktop` (v2) and `org.freedesktop.impl.portal.InputCapture` (v2), including EIS (`libei`) over `ConnectToEIS`:

- **`RemoteDesktop`:** Lets an approved app inject keyboard, pointer and touchscreen events (via D-Bus `Notify*` calls or an EIS sender connection), either standalone or combined with a `ScreenCast` PipeWire stream in the same session.
- **`InputCapture`:** Lets a KVM-sharing app (such as Input Leap or Deskflow) install pointer barriers on external monitor edges (at most 64 per session; a call with more fails, and xdg-desktop-portal then closes the session). Moving the cursor across an armed barrier redirects local keyboard and pointer input over an EIS receiver connection until released.

### Consent and safety

- **Explicit consent every time:** Before a session starts, ri3 dims the desktop and displays a consent prompt naming the app and requested devices. Keys and clicks that would allow are ignored for 600 ms (reset on any key or click during that window) while you may still be typing or clicking; `Escape` (deny) and `Shift+Escape` (deny and block the app until ri3 restarts), or their buttons, work at once. `Enter` is deliberately ignored; press `A` (or click **Allow once: A**) to allow once.
- **No silent persistence (HMAC-signed grants):** Even when an app requests `persist_mode` (`restore_token`), allowing once (`A`) grants only the current session. Permission is remembered only if you explicitly choose **Allow & remember** (`R`). Restore tokens are signed with HMAC-SHA256 using a per-user secret in `$XDG_STATE_HOME/ri3/portal-secret` (`0600`) and bound to the app id, device mask, and active grant record in `$XDG_STATE_HOME/ri3/portal-grants.json` (`0600`). State files are verified on read (ownership, exact `0600` mode, no symlinks) and written atomically with `fsync` of both file and directory. Stopping a session as the user (**Stop** button, `Super+Escape`, or `ri3-msg ... stop`) durably revokes its remembered grant (and warns visibly if disk persistence fails while keeping it revoked in memory until restart). Combined `RemoteDesktop` + `ScreenCast` sessions open the source picker right after consent.
- **What consent protects against:** The prompt and the remembered grants keep apps in a sandbox (Flatpak, snap), which cannot see the files above, from controlling the desktop without you. They are no barrier against programs you run outside a sandbox: those run as you and could add a grant and sign a restore token themselves, but need not, as ri3's IPC socket (`exec`, as in i3), the config file and `~/.profile` already let them do anything. The boundary is the sandbox and your consent, not file permissions.
- **Visible active indicator:** While a `RemoteDesktop` session is active or an `InputCapture` session is armed/capturing, ri3 draws a status banner in the top-right corner of each monitor (above drag icons and IM popups, excluded from screen casts and screenshots) with a clickable **Stop** button that works even during a remote-initiated drag or active `InputCapture` when the local cursor is over it.
- **`Super+Escape` always takes control back:** Pressing `Super+Escape` on a local keyboard is evaluated using only local modifiers—before prompts, drags, bindings, and shortcut inhibitors—so a remote app holding modifiers or a drag cannot block it. It immediately releases active `InputCapture` back to the local desktop (where the mouse can also click **Stop**; per the XDG `InputCapture` specification, normal reverse edge crossing is handled by the client calling `Release`), or terminates active `RemoteDesktop` sessions.
- **Session lock, isolation, and limits:** All `impl.portal` methods reject any D-Bus sender other than the current owner of `org.freedesktop.portal.Desktop`. When the screen locks, held remote keys/buttons/touches are released cleanly before locking, all `RemoteDesktop` input is blocked, active `InputCapture` is deactivated, and new sessions are refused. `wl_touch` is advertised on the seat only while a touchscreen `RemoteDesktop` session is active. `RemoteDesktop` and `InputCapture` sessions close cleanly across `./update` restarts. An EIS client that sends file descriptors (no EI request carries one) is disconnected, and ri3 never holds any of them: the read that takes the client's bytes leaves no room for descriptors, so the kernel closes them. ri3 reads at most 32 KiB from one EIS client per round of its event loop, so a client writing without pause cannot stall the desktop. A client is disconnected, too, when it sends more than 512 events of one device without a frame, binds its seat more than 8 times (each new keyboard gets a keymap file descriptor), or leaves more than 4 MiB or 8 file descriptors of what ri3 sends it unread; an `InputCapture` receiver that stops reading ends the capture as `Super+Escape` does (input goes back to the local desktop, the app gets `Deactivated`). (ri3 builds `reis` with a patch for these limits, `vendor/reis/RI3.md`.)

### IPC control (`ri3-msg -t remote-desktop` and `-t input-capture`)

```sh
ri3-msg -t remote-desktop                                 # list active sessions ("eis": an EIS client is connected), remembered grants, and open prompt
ri3-msg -t remote-desktop '{"action":"allow"}'            # allow open consent prompt once
ri3-msg -t remote-desktop '{"action":"allow","remember":true}'  # allow and issue signed restore_token
ri3-msg -t remote-desktop '{"action":"deny"}'             # deny open prompt or picker
ri3-msg -t remote-desktop '{"action":"pick","hint":"a"}'  # pick source for combined RemoteDesktop+ScreenCast
ri3-msg -t remote-desktop '{"action":"stop","all":true}'  # stop all sessions and revoke their grants (or "id":1 / "session":"...")
ri3-msg -t remote-desktop '{"action":"revoke","all":true}' # revoke remembered grants (or "id":"..." / "app_id":"...")

ri3-msg -t input-capture                                  # list active sessions ("eis": an EIS client is connected), zones, remembered grants, and open prompt
ri3-msg -t input-capture '{"action":"allow"}'             # allow open consent prompt once
ri3-msg -t input-capture '{"action":"release"}'           # release ongoing capture
ri3-msg -t input-capture '{"action":"stop","all":true}'   # stop all sessions and revoke their grants (or "id":1 / "session":"...")
ri3-msg -t input-capture '{"action":"revoke","all":true}' # revoke remembered grants (or "id":"..." / "app_id":"...")
```

## Screenshots for apps

Sandboxed apps and Flatpaks take screenshots and pick screen colors through ri3's `Screenshot` portal (CLI tools like `grim` do not need the portal):

- **Non-interactive full-screen requests:** The portal prompts once and remembers the permission. Manage permissions with `flatpak permissions screenshot` and `flatpak permission-reset APP_ID`.
- **Interactive requests:** Opens the same picker as screen sharing, with all monitors combined as the first option. Dragging across the screen captures a rectangle.
- **Color picking:** Displays a pixel magnifier following the pointer; click or press `Enter` to pick, or use arrow keys to nudge by one pixel.

Overlays are excluded from the captured image. Captures use full physical monitor pixels (multi-monitor captures scale to the highest-DPI monitor). Requests are denied while the screen is locked. Captured PNGs live in `$XDG_RUNTIME_DIR/ri3/screenshots` (tmpfs, user-readable only; the last 10 are kept).

GTK 3/4 apps (including Firefox) show the screen color-picker button when running as a Flatpak or with `GTK_USE_PORTAL=1`.

### IPC control (`ri3-msg -t screenshot`)

```sh
ri3-msg -t screenshot
ri3-msg -t screenshot '{"action":"pick","output":"DP-1"}'        # or "*" for all outputs
ri3-msg -t screenshot '{"action":"pick","con_id":12}'
ri3-msg -t screenshot '{"action":"pick","area":[0,0,640,480]}'
ri3-msg -t screenshot '{"action":"pick","point":[100,200]}'      # color picker
ri3-msg -t screenshot '{"action":"cancel"}'
```

## Shortcuts of apps

Applications can register system-wide shortcuts (push-to-talk, dictation, media controls) through the `GlobalShortcuts` portal, receiving both press and release events.

Two ways to bind them:

1. **Interactive prompt:** When an app proposes shortcuts, ri3 prompts once on screen. Press `Enter` to allow, `Space` to rebind the selected shortcut, `Delete` to clear it, `Escape` to deny, or `N` to deny permanently. Choices are saved in `~/.local/state/ri3/shortcuts.json`.
2. **In the config (no prompt):** Bind any key (including unmodified keys) or mouse button:
   ```
   # global APP_ID SHORTCUT_ID
   bindsym Scroll_Lock global org.example.Dictation push-to-talk
   bindsym --whole-window button8 global org.example.Dictation push-to-talk
   ```

An active global shortcut stays held for as long as the physical key is pressed, regardless of focus, workspace, binding mode or config reloads, and is not delivered to the focused window. Locking the screen, switching VTs or restarting ri3 releases it cleanly. Your own bindings take precedence over app-proposed keys (config `global` bindings apply in their binding mode; interactively approved ones apply in all modes). Shortcut-inhibiting apps receive these keys unless bound with `bindsym --inhibited`. While the app is not running, the key behaves normally. Restarts of ri3 are transparent to the app.

### Managing shortcuts via IPC

```sh
ri3-msg -t shortcuts                                                                                # list apps and IDs
ri3-msg -t shortcuts '{"action":"configure","app_id":"org.example.Dictation"}'                      # open on-screen editor
ri3-msg -t shortcuts '{"action":"bind","app_id":"org.example.Dictation","shortcut":"push-to-talk","trigger":"CTRL+F9"}'
ri3-msg -t shortcuts '{"action":"forget","app_id":"org.example.Dictation"}'                         # revoke saved choices
```

Chromium extensions (shortcuts set to *Global* in `chrome://extensions/shortcuts`) and Electron `globalShortcut` work out of the box (press events only).

### Desktop file requirement and D-Bus usage

`xdg-desktop-portal` requires an identifiable app ID. Flatpaks have one automatically; unsandboxed apps register their ID via `org.freedesktop.host.portal.Registry.Register` and need a matching `NAME.desktop` in `/usr/share/applications` or `~/.local/share/applications`.

On Arch, Chromium registers as `org.chromium.Chromium` while shipping `chromium.desktop`. Create a hidden desktop file for global extension shortcuts:

```sh
printf '[Desktop Entry]\nType=Application\nName=Chromium\nExec=chromium\nNoDisplay=true\n' \
    >~/.local/share/applications/org.chromium.Chromium.desktop
```

For custom clients on the session bus (`org.freedesktop.portal.Desktop` at `/org/freedesktop/portal/desktop`; see the complete example in [`crates/ri3/examples/shortcuts_client.rs`](../crates/ri3/examples/shortcuts_client.rs)):

```
org.freedesktop.host.portal.Registry.Register("org.example.Dictation", {})
org.freedesktop.portal.GlobalShortcuts.CreateSession({handle_token: "a", session_handle_token: "b"})
    -> Response: {session_handle: S}
org.freedesktop.portal.GlobalShortcuts.BindShortcuts(S, [("push-to-talk",
    {description: "Talk while held", preferred_trigger: "Scroll_Lock"})], "", {handle_token: "c"})
    -> Response: 0 + {shortcuts: ...} (allowed), or 1 (denied)
signal Activated(S, "push-to-talk", milliseconds, {activation_token: ...})
signal Deactivated(S, "push-to-talk", milliseconds, {})
```

If the session emits `Closed` (ri3 exited) or `org.freedesktop.portal.Desktop` changes owner (portal restarted), create a new session.
