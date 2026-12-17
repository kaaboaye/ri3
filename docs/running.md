# Running ri3 on real hardware

ri3 can run as your session from a text console (VT) or a display manager. It then drives the monitors itself
(DRM/KMS), reads keyboard, mouse and touchpad through libinput, and gets access to them through a seat session
(systemd-logind or seatd), like sway does. This backend is `--backend udev`; it is picked automatically when ri3
starts on a VT and neither `WAYLAND_DISPLAY` nor `DISPLAY` is set.

## Before the first try

1. **Build** in the dev container: `./dev cargo build` gives `target/debug/ri3` (our crates unoptimized, the heavy
   dependencies optimized; fine for trying). `./dev cargo build --release` gives a smoother `target/release/ri3`.
2. **Host libraries.** The binary is built in the Arch container and runs on the host, so the host needs the
   same shared libraries. Check with `ldd target/debug/ri3 | grep 'not found'`. On this machine everything is there
   except `libseat.so.1`, which comes with the `seatd` package (`sudo pacman -S seatd`). Installing it is enough:
   libseat talks to systemd-logind, the seatd service does not need to run.
3. **A way out.** Ctrl+Alt+BackSpace always quits ri3 on real hardware. i3's default exit binding runs
   `i3-nagbar`, which is X11-only and does nothing here, so either use Ctrl+Alt+BackSpace, `ri3-msg exit`, or bind
   `bindsym $mod+Shift+e exit` (in `~/.config/ri3/config`, which ri3 reads before `~/.config/i3/config`).
4. **A terminal** on `$mod+Return`. Wayland terminals (foot, alacritty, kitty, wezterm) work natively; X11-only
   programs (xterm, urxvt, feh, …) run through Xwayland, which ri3 starts itself (`--no-xwayland` turns it off).
   X11 tools that manage the display itself (xrandr, xset, i3lock, xss-lock) do nothing useful on Wayland: use
   `output` lines in the config instead of xrandr, and swaylock/swayidle style tools for locking.

## Trying it from a text console

1. Switch to a free VT with Ctrl+Alt+F3 and log in. (Your X session stays where it is; with LightDM that is VT7,
   Ctrl+Alt+F7. `loginctl show-session $XDG_SESSION_ID -p VTNr` in a terminal of that session tells.)
2. Start ri3 with a log file, and your keyboard layout if it is not US:

       cd ~/code/ri3
       XKB_DEFAULT_LAYOUT=pl target/debug/ri3 2>/tmp/ri3.log

   ri3 logs `ri3 is running` with the Wayland socket and the IPC socket, one `enabled` line per monitor, and
   exits with an error (giving the console back) if it cannot open the seat, the GPU or any monitor.
3. What to expect: the monitors switch mode (they go black for a moment), then you see an empty black desktop
   with a mouse pointer and your `bar {}` blocks drawn by `ri3-bar` (it has to sit next to the `ri3` binary or
   be on `PATH`). Your config's `exec` lines run and your bindings work: `$mod+Return`
   opens a terminal, windows tile like in i3. Titlebars, borders, workspaces, IPC (`ri3-msg`, i3ipc scripts) work
   as in the nested window.
4. Back to X: Ctrl+Alt+F7 (or wherever your X session is). ri3 keeps running in the background (paused, it does
   not draw); Ctrl+Alt+F3 returns to it.
5. Quit with Ctrl+Alt+BackSpace or `ri3-msg exit` from a terminal inside it. You are back at the shell prompt.

If ri3 hangs, VT switching stops working too (ri3 itself asks for the switch). Then log in from another machine
(`ssh`) and run `pkill ri3`, or `pkill -9 ri3`: logind gives the console back when ri3 dies, even when it is killed.

## Logs

- ri3 logs to stderr; redirect it (`2>/tmp/ri3.log`) when starting from a console, since the screen is taken
  over. More detail: `RUST_LOG=debug`, or targeted, e.g. `RUST_LOG=info,ri3=debug,smithay::backend::drm=debug`.
- Started from a display manager, stderr ends up in the display manager's session log: with LightDM
  `~/.xsession-errors`, with SDDM `~/.local/share/sddm/wayland-session.log`, with GDM the user journal
  (`journalctl --user -b`).
- Useful lines: `starting on real hardware` (seat and GPU), `GPU added`, `monitor connected` (with the
  `make model serial` identifier for `output` lines), `enabled` (mode in use), `session paused` / `resumed` (VT
  switches).

## From a display manager

Copy `contrib/ri3.desktop` to `/usr/share/wayland-sessions/` and make `ri3` available on `PATH`, e.g.
`sudo install -m755 target/release/ri3 target/release/ri3-msg /usr/local/bin/`. LightDM, SDDM and GDM then offer
"ri3" next to "i3" at login.

## Session environment

Programs started by ri3 (`exec`, bindings, `ri3-msg exec`) get `WAYLAND_DISPLAY`, `I3SOCK`,
`XDG_SESSION_TYPE=wayland` and `XDG_CURRENT_DESKTOP=ri3`; `DISPLAY` is removed. Programs started by D-Bus or
systemd (portals, notification daemons) do not see these unless the config exports them:

    exec dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP I3SOCK

Other knobs, read when ri3 starts:

| variable | effect |
| --- | --- |
| `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_VARIANT`, `XKB_DEFAULT_OPTIONS` | keyboard layout (there is no `input` directive yet) |
| `XCURSOR_THEME`, `XCURSOR_SIZE` | pointer theme and size (default `default`, 24) |
| `RI3_DRM_DEVICE` | render with this GPU, e.g. `/dev/dri/card1`, instead of the boot GPU |
| `RUST_LOG` | log level |

Chromium and Electron apps need `--ozone-platform-hint=auto` (or `--ozone-platform=wayland`) to run as Wayland
clients; Firefox and GTK apps do so by default, Qt apps with `QT_QPA_PLATFORM=wayland`. GPU clients hand their
buffers over through linux-dmabuf.

## Monitors

Without configuration every monitor uses its preferred mode at scale 1, placed left to right in the order they
were found. The `output` directive (sway's syntax, a ri3 extension) changes that; lines for the same output add up
and are applied at startup, on `reload` and whenever a monitor is plugged in:

    output <name> [mode <width>x<height>[@<rate>Hz]] [position <x> <y>] [scale <factor>]
                  [transform normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270] [enable|disable]

`<name>` is the connector (`DP-1`, `HDMI-A-1`, `eDP-1`), the monitor's `"make model serial"` as logged at
`monitor connected` (it follows the monitor to another port), or `*` for all. Positions and sizes are in logical
pixels, so a 2560x1440 monitor at scale 1.5 is 1707x960 wide. The setup this was written for:

    # 1440p at 1.5 on the left, 4K at 1 on its right
    output DP-1 mode 2560x1440 scale 1.5 position 0 0
    output DP-2 mode 3840x2160@60Hz position 1707 0

Leaving out the positions places them the same way automatically. Clients that support
`wp-fractional-scale-v1` (GTK 4, Qt 6, Chromium, Firefox, foot, …) draw sharply at 1.5; others draw at 2 and are
scaled down. Titlebars are drawn at the monitor's resolution.

`wlr-randr` and `kanshi` work through wlr-output-management; what they change lasts until the next `reload`.

## Screen sharing

ri3 is its own xdg-desktop-portal backend for screen casts, so Chromium, Firefox, OBS and others can share a
monitor, a window or a *group*: any container, such as one tabbed half of the screen, or a whole workspace.

Setup, once (PipeWire, WirePlumber, `xdg-desktop-portal` and `xdg-desktop-portal-gtk` have to be installed):

    sudo install -m644 contrib/ri3.portal /usr/share/xdg-desktop-portal/portals/ri3.portal
    install -Dm644 contrib/ri3-portals.conf ~/.config/xdg-desktop-portal/ri3-portals.conf

and in `~/.config/ri3/config`, so the portal service sees this session even if it was already running:

    exec dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP I3SOCK && systemctl --user try-restart xdg-desktop-portal

When an app asks to share (in Chromium: the *Window* tab of its dialog offers windows and groups, *Entire screen*
monitors), ri3 dims the screen, outlines what can be shared and lists it, hidden workspaces included. Groups are
named like in i3, `T[firefox foot]`. Press the key shown or click; arrows and Enter work too, Escape cancels. The
group around the focused window is preselected.

A shared group is followed live. The stream shows the windows the container shows, without tabs, titlebars and
borders (so nobody reads the titles of your other tabs): switching tabs switches the picture, windows moved in or
out appear or disappear, and it keeps going on a hidden workspace. To add a window to a tabbed group, focus it and
`move left`/`right` into the group, or mark the group once and use `move container to mark share`. Closing the
group's last window ends the stream.

`ri3-msg -t screencast` prints running casts and the open picker. `ri3-msg -t screencast '{"action":"pick","hint":"c"}'`
(or `"con_id":12`, `"output":"DP-1"`) chooses, `{"action":"cancel"}` closes the picker, `{"action":"stop","cast":1}`
ends a cast.

If no picker appears, check that ri3 logged `screen cast portal on the session bus`, and what
`journalctl --user -u xdg-desktop-portal -b` says.

## Not tested yet

Everything that needs the GPU's display side or real input devices has only been compiled, not run: the
container cannot take over the GPU while the X session owns it. What was tested in the container: the `output`
parser and the mode/placement rules (unit tests), rendering at scale 1.5 and with rotated outputs on headless
outputs, wlr-output-management with `wlr-randr`, GLES offscreen rendering for screenshots on the real render
node, reading screen-cast regions back from it, and the error path when no seat is available. Expect the first run on hardware to find problems; the log
is the most useful thing to bring back.

Not there yet: Xwayland, a bar, input settings (tap-to-click, pointer speed, per-device layouts), custom modes
(`mode --custom`), adaptive sync, screencopy (so `grim` does not work yet), session lock and idle protocols.
