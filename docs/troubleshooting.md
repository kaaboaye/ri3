# Troubleshooting and diagnostics

## Logs

ri3 writes logs to stderr:

- **From a text console:** Redirect stderr when starting (`./target/release/ri3-session 2>/tmp/ri3.log`).
- **From a display manager:**
  - LightDM: `~/.xsession-errors`
  - SDDM: `~/.local/share/sddm/wayland-session.log`
  - GDM: `journalctl --user -b`

Increase verbosity with `RUST_LOG`:

```sh
RUST_LOG=debug ./target/release/ri3-session 2>/tmp/ri3.log
RUST_LOG=info,ri3=debug,smithay::backend::drm=debug ./target/release/ri3-session 2>/tmp/ri3.log
```

Key log lines to search for:

- `starting on real hardware`: selected seat and GPU.
- `GPU added`: DRM device initialization.
- `monitor connected`: connector name and `"make model serial"` string for `output` rules.
- `enabled`: active mode per output.
- `session paused` / `resumed`: VT switches.
- `the monitors go on as they are` / `setting up the monitors from scratch` / `the desktop is back on the monitors`: hot-restart progress.

## Config errors

Validate a config without starting ri3:

```sh
ri3 -C
ri3 -C -c ~/.config/i3/config
```

At startup or on `reload`, config errors appear in a red `ri3-nagbar` banner at the top of the screen with buttons to view the error list and open the config in an editor. `ri3-nagbar` accepts `i3-nagbar` flags plus swaynag's `-e bottom`. ri3 continues running with the valid parts of the config.

## Recovering from a hang

Because ri3 requests VT switches from `logind`, a completely wedged compositor can also block `Ctrl+Alt+F*` switching. Under `ri3-session`, an unresponsive `ri3` is automatically killed and restarted after 10 seconds.

If you need to recover manually, log in over SSH and kill the compositor:

```sh
pkill ri3
# or if it does not exit:
pkill -9 ri3
```

`systemd-logind` releases the VT and restores the console automatically when the process exits.

## Recovering if the screen locker crashes

If `swaylock` crashes, ri3 keeps the session locked and displays a black screen rather than exposing your windows. Switch to another VT or connect via SSH and start a new locker:

```sh
I3SOCK=$(ls "$XDG_RUNTIME_DIR"/ri3/ipc-socket.*) ri3-msg exec swaylock
```

## Session environment after a crash

When running ri3 alongside an X11 session, ri3 updates `systemd --user` and D-Bus activation environments and restores them on normal exit. If ri3 crashes without restoring them, reset the environment from inside the X session:

```sh
dbus-update-activation-environment --systemd DISPLAY XAUTHORITY XDG_CURRENT_DESKTOP
systemctl --user unset-environment WAYLAND_DISPLAY
```

## Blurry applications on scaled monitors

Blurry text means the application is running under Xwayland instead of native Wayland. Check with:

```sh
ri3-msg -t get_tree | jq -r '.. | objects | select(.window?) | "\(.window_properties.class)\t\(.name)"'
```

Windows with a non-null `window` ID are X11 clients. Check your shell environment or app flags for `--ozone-platform=x11`, `GDK_BACKEND=x11` or `QT_QPA_PLATFORM=xcb`. For Qt apps, ensure `qt6-wayland` (or `qt5-wayland`) is installed.

Also check that `Xft.dpi` is not set in `~/.Xresources` (see [moving-from-i3.md](moving-from-i3.md#scaling)).

## Missing tray icons

Check which applications registered with `ri3-bar`'s StatusNotifierWatcher:

```sh
busctl --user get-property org.kde.StatusNotifierWatcher /StatusNotifierWatcher \
    org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems
```

Applications may register with status `Passive` and intentionally hide their icon (for example, `blueman-applet` without a Bluetooth adapter). `nm-applet` is [not started](configuring.md#sound-network-bluetooth-and-session-controls) while the bar has network controls of its own. Remember that X11 XEmbed tray icons are not supported; apps must use StatusNotifierItem (`libappindicator`).

## Desktop portals not answering

1. Check ri3's log for `desktop portals on the session bus`.
2. Inspect the portal daemon logs:
   ```sh
   journalctl --user -u xdg-desktop-portal -b
   ```
3. Verify `systemctl --user show-environment` contains ri3's `WAYLAND_DISPLAY` and `XDG_CURRENT_DESKTOP=ri3`, then restart the portal:
   ```sh
   systemctl --user try-restart xdg-desktop-portal
   ```

## Diagnosing slow layout changes and display glitches

ri3 records the timing of recent layout changes with zero overhead. Inspect them with:

```sh
ri3-msg -t timings | jq -c '.[]'
```

Example output (all times in milliseconds from the triggering command or event):

```json
{"cause":"resize set width 70 ppt","ago":4236.0,"input":-0.2,"asked":0.1,"windows":[{"window":"chromium#1","drew":61.0},{"window":"foot#2","drew":7.0}],"shown":7.1,"rendered":9.3,"presented":14.9}
```

- `input`: when the key or button behind the command went down (negative: before the command ran). Large values mean
  ri3 was busy when the key came.
- `asked`: when affected windows were sent their new sizes.
- `windows[].drew`: when each window that had to redraw (a new size, or gaining or losing the focus) committed its redrawn buffer.
- `shown`: when the new layout snapshot went live.
- `rendered`: when the first frame with it was drawn and handed to the monitor.
- `presented`: when the frame reached the monitor.

Notice that `shown` (7.1 ms) did not wait for `chromium#1` (61.0 ms): ri3 waits at most 30 ms per transaction and skips waiting for windows that missed the deadline previously. From `rendered` to `presented` the frame waited for the monitor's refresh.

For display-specific troubleshooting:

- **Flickering or cursor issues:** try `RI3_PLANES=none` to disable hardware cursor and fullscreen scanout planes.
- **Video or animation stutter:** try `RI3_LATE_FRAMES=0` to present immediately after each scanout instead of delaying until just before vblank.

To benchmark ri3 head-to-head against i3 on your machine, see [tests/perf/README.md](../tests/perf/README.md).
