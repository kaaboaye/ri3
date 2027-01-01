# Moving from i3

ri3 reads your existing `~/.config/i3/config` unchanged. The main differences are the X11 helper tools that i3 configs launch for monitors, input devices, screenshots and screen locking—on Wayland, the compositor or Wayland-native tools handle those jobs.

For building and starting ri3, see [running.md](running.md).

## Quick migration

1. **Check your i3 config.** `-C` parses the config, reports errors and lists every `exec` line calling an X11-only program along with its replacement:
   ```sh
   ri3 -C -c ~/.config/i3/config
   ```

2. **Install Wayland companion tools** (Arch package names):
   ```sh
   sudo pacman -S xorg-xwayland swaylock swayidle grim slurp wl-clipboard
   ```
   ri3 starts `Xwayland` automatically for X11 apps. `rofi` supports Wayland starting with version 2.0 (`rofi -version`).

3. **Create `~/.config/ri3/config`.** ri3 prefers this file over `~/.config/i3/config`. Include your i3 config and place only Wayland-specific lines here so both i3 and ri3 keep working from one shared setup:
   ```
   include ~/.config/i3/config

   # Monitors (replaces xrandr; X11 output names work too, see below)
   output DisplayPort-0 mode 2560x1440@144Hz position 0 0
   output DisplayPort-2 mode 3840x2160@60Hz scale 1.5 position 2560 0

   # Keyboard (replaces setxkbmap, /etc/X11/xorg.conf.d and numlockx)
   input type:keyboard {
       xkb_layout us
       xkb_numlock enabled
   }
   # Replaces xmousepasteblock
   primary_selection disabled

   # Locking and monitor power (replaces xss-lock and xset)
   exec swayidle -w \
       timeout 600 'swaylock -f -c 1a1a1a' \
       timeout 630 'ri3-msg -q "output * power off"' \
       timeout 30 'pgrep -x swaylock && ri3-msg -q "output * power off"' \
       before-sleep 'swaylock -f -c 1a1a1a' \
       lock 'swaylock -f -c 1a1a1a'
   bindsym $mod+Shift+o exec swaylock -f -c 1a1a1a && ri3-msg -q 'output * power off'

   # Screenshots (replaces maim and xclip)
   bindsym Print exec grim - | wl-copy -t image/png
   bindsym $mod+Shift+s exec region=$(slurp) && grim -g "$region" - | wl-copy -t image/png
   ```

## How ri3 reads an i3 config

- **Overriding bindings across `include`:** A file's keybindings replace matching bindings from files it includes, whether placed before or after the `include` line. (In i3, binding the same key in two files is an error.) Variables defined in the included file (such as `$mod`) can be used after the `include`. Other directives (`exec`, `for_window`, `assign`, `bar`) accumulate.
- **X11-only `exec` lines are skipped:** Lines that only run X11-only tools (`xss-lock`, `xset`, `numlockx`, `xrandr`) are skipped and reported by `ri3 -C` and in the log. Inside shell scripts those commands still execute against Xwayland without affecting the Wayland display (`xrandr` will not find your X11 output names; `xset dpms` prints usage).
- **X11 output names work:** Both `output` directives and commands accept X11 driver names in addition to the kernel connector names reported by `ri3-msg -t get_outputs`:

  | Kernel / ri3 | amdgpu, radeon | modesetting, nouveau | intel | nvidia |
  | --- | --- | --- | --- | --- |
  | `DP-1` | `DisplayPort-0` | `DP-1` | `DP1` | `DP-0` |
  | `DP-3` | `DisplayPort-2` | `DP-3` | `DP3` | *(use kernel name)* |
  | `HDMI-A-1` | `HDMI-A-0` | `HDMI-1` | `HDMI1` | `HDMI-0` |
  | `eDP-1` | `eDP` | `eDP-1` | `eDP1` | `eDP-0` |

  Kernel connector names always take precedence: `HDMI-A-1` refers to the first HDMI connector even though `amdgpu` uses that name for the second. Monitors behind a DisplayPort MST hub or on a secondary GPU require the kernel name.
- **i3 helper stand-ins:** ri3 prepends `$XDG_RUNTIME_DIR/ri3/bin-<WAYLAND_DISPLAY>` to `PATH` for everything it launches, providing compatible versions of `i3-msg`, `i3-nagbar`, `i3bar`, `i3-sensible-terminal`, `i3-sensible-editor` and `i3-sensible-pager`. i3 itself does not need to be installed; `$TERMINAL` works as in i3.
  - `i3lock` forwards to `swaylock` with matching flags (if `swaylock` is missing, it shows a warning that the screen is **not** locked).
  - `nm-applet` is not started while the bar has [controls of its own](configuring.md#sound-network-bluetooth-and-session-controls), unless it is called with `--indicator`; otherwise it receives `--indicator` so its tray icon appears.
  - `pasystray` is only launched if built with libappindicator (see [configuring.md](configuring.md#tray)).
- **Config errors:** Errors show up in a red `ri3-nagbar` banner at the top with a button to edit the config. ri3 continues running with the valid directives.
- **A bar that ends by itself starts again:** i3 leaves the desktop without a bar when i3bar crashes, until the next reload or restart. ri3 starts it again after a few seconds (at most every 5 seconds), unless it was asked to end (`kill` with `TERM`, `INT` or `HUP`, or an exit code of 0). After three ends within a minute it stays ended and a banner says so; `ri3-msg reload` starts it again.

## What replaces what

| On i3 | On ri3 |
| --- | --- |
| `xrandr`, `autorandr`, `arandr` | `output` lines (applied on hotplug too); `wlr-randr`, `kanshi` |
| `setxkbmap`, `xset r rate`, `xinput` | `input` blocks ([keyboard, mouse and touchpad](configuring.md#keyboard-mouse-and-touchpad)) |
| `numlockx on` | `input type:keyboard xkb_numlock enabled` |
| `xmousepasteblock` | `primary_selection disabled` (X11 apps can still middle-click paste among themselves) |
| `xss-lock`, `xautolock`, `i3lock` | `swayidle` and `swaylock` (see below) |
| `xset s`, `xset dpms` | `swayidle` timeouts; `ri3-msg 'output * power off'` |
| `xsetroot -solid`, `feh --bg-fill`, `nitrogen` | Default background is black; use `swaybg -c '#202020'` or `swaybg -i image.png` |
| `maim`, `scrot` | `grim`, `grim -g "$(slurp)"` for a region (`maim` produces black images) |
| `xclip`, `xsel` | `wl-copy`, `wl-paste` (`xclip` still works; Wayland and X11 share the clipboard) |
| `xdotool type`, `xdotool key` | `wtype` for Wayland windows (`xdotool` only reaches X11 windows) |
| `rofi -show drun`, `run`, `window`, `calc` | Same commands with `rofi` 2.0+ |
| `picom`, `compton` | Not needed |
| `xsettingsd` | Still used by X11 apps; Wayland apps read GSettings (`gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark`) |
| `xrdb -merge ~/.Xresources` | Still read by X11 apps (see [Scaling](#scaling) for `Xft.dpi`) |
| `dex --autostart --environment i3` | Same |
| `polkit-gnome`, `dunst`, `playerctl`, `pactl`, `blueman` | Same |
| `i3status \| script`, `killall -SIGUSR1 i3status` | Same |
| `pasystray`, `nm-applet`, `pavucontrol` for everyday things | The bar's own [controls](configuring.md#sound-network-bluetooth-and-session-controls) for sound, network, Bluetooth and the session |
| Other tray applets | Work if they use StatusNotifierItem (`blueman-applet`, [tray](configuring.md#tray)) |

## Scaling

On X11, HiDPI setups often set `Xft.dpi: 144` globally and scale down a lower-DPI monitor with `xrandr --scale 1.5x1.5`. On Wayland, each monitor has its own scale factor and `scale 1.5` makes things *larger*: a 4K monitor gets `scale 1.5`, a 1440p monitor stays at `1`, and font sizes remain consistent across titlebars and bars. Positions use logical (scaled) pixels: a 3840x2160 monitor at scale 1.5 is 2560 logical pixels wide.

Do not apply `Xft.dpi` under ri3, or X11 apps will be scaled twice. If you share `~/.Xresources` with i3, override it in `~/.config/ri3/config`:

```
exec sleep 1 && echo 'Xft.dpi: 96' | xrdb -merge
```

## Locking and suspending

`swayidle` replaces both `xss-lock` and `xset`, and `swaylock` behaves like `i3lock`:

- `timeout 600 ...`: locks after 10 minutes of inactivity (inhibited while a visible window plays video).
- `timeout 630 ...`: powers off monitors after locking; any key or mouse movement wakes them. `timeout 30 ...` powers off sooner when already locked.
- `before-sleep ...` with `-w`: delays suspend until the lock screen is active (equivalent to `xss-lock --transfer-sleep-lock`).
- `lock ...`: handles `loginctl lock-session`.

Because ri3 skips `exec xss-lock ...`, **your screen will not lock on suspend unless you configure `swayidle`**. Autologin scripts calling `i3lock` continue working via ri3's `i3lock` wrapper. To autologin into ri3, point your display manager at the `ri3` session (for LightDM: `autologin-session=ri3`).

## Apps

Current toolkits run natively on Wayland and render sharply on scaled monitors with no extra flags:

- **Chromium / Chrome (140+) and Electron (38+):** follow `XDG_SESSION_TYPE=wayland` (set by ri3). For Electron 28–37, ri3 also sets `ELECTRON_OZONE_PLATFORM_HINT=auto` unless already set. Older builds need `--ozone-platform=wayland`. Pass `--ozone-platform=x11` to fall back to Xwayland.
- **Firefox, Thunderbird and GTK 3/4 apps:** run on Wayland by default.
- **Qt apps:** run on Wayland when `qt6-wayland` (or `qt5-wayland`) is installed.

Check which windows are running via Xwayland with `ri3-msg -t get_tree`: X11 windows have a numeric `window` ID, while Wayland windows have `window: null` and an `app_id`.

Other app notes:

- **Dialogs larger than the monitor** (an X11 file chooser that kept its size from a larger monitor) open on the monitor, made to fit it, with their title at its top. i3 keeps such a dialog where the app put it, which GTK does in the monitor's middle, so its top with the name field is above the screen there.
- **Fullscreen** (`fullscreen`, usually `$mod+f`) gives a window the whole monitor as on i3, and Wayland apps stay as they are: Chromium keeps its tabs and address bar, as it did as an X11 app under i3. Only an app's own fullscreen (F11, the fullscreen button of a video) hides them. `$mod+f` ends that one too, and leaving it (`Escape`) inside the fullscreen of `$mod+f` goes back to it. X11 apps are told that they are fullscreen either way, as on i3, and `fullscreen_mode` in `ri3-msg -t get_tree` is the same for both.
- **Chromium's "To exit full screen, press Esc"** is now and then off center when a page goes fullscreen from a window narrower than the monitor (a split, tabs next to another window): Chromium (159) places it as it asks for fullscreen, from the size it had, and moves it only if it lays the window out again after the notice appeared. ri3's answer, the whole monitor, comes at once; Chromium's own fix is to wait for it: put `--enable-features=AsyncFullscreenWindowState` in `~/.config/chromium-flags.conf`. As an X11 app under i3, Chromium set its new size itself before it placed the notice.
- **Dragging browser tabs (`xdg-toplevel-drag`):** Dragging a tab out of a browser (such as Chromium) detaches it into a floating window that follows the pointer (including across workspace switches and monitors) without blocking the browser underneath from seeing the drag. Dropping it back onto a tab bar reattaches the tab to the browser; dropping it outside tiles the new window next to the window under the pointer (where i3 would place a new window), or leaves it floating if the dragged window was already floating. Pressing `Escape` cancels the drag without dropping, so the browser reverts the tab.
- **Window session restoration (`xdg-session-management`):** Applications that speak `xdg_session_manager_v1` (such as GTK 4, Qt 6 and Firefox) can remember floating geometry, fullscreen state and—when recovering or restoring a session—the workspace (created on its saved output if it does not exist yet; existing workspaces are never moved) of their windows in `$XDG_STATE_HOME/ri3/xdg-sessions.json`. Across a `ri3-msg restart` under `ri3-session`, live windows stay in their containers via ri3's own restart state and `xdg_session_v1` receives `replaced` so apps can re-establish their session on the successor.
- **Remote desktops and VMs** receive all keys while focused; press `Super+Escape` to return bindings to ri3 ([configuring.md](configuring.md#remote-desktops-and-virtual-machines)).
- **AltGr and compose sequences** (`xkb_options compose:menu`) work in all apps. For CJK or other input methods, start `fcitx5` and leave `GTK_IM_MODULE` and `QT_IM_MODULE` unset ([configuring.md](configuring.md#input-methods-dictation-and-programs-that-type)).
- **Portal configuration:** If you already maintain `~/.config/xdg-desktop-portal/portals.conf`, note that ri3's `ri3-portals.conf` takes precedence under `XDG_CURRENT_DESKTOP=ri3` (see [running.md](running.md#desktop-portals)). Copy custom entries such as `org.freedesktop.impl.portal.Settings=darkman` into `ri3-portals.conf`.
