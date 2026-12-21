# Installing and running ri3

ri3 runs as a standalone desktop session from a text console (VT) or a display manager using DRM/KMS, libinput and a seat session (`systemd-logind` or `seatd`). This is the `udev` backend, selected automatically when ri3 starts on a VT with neither `WAYLAND_DISPLAY` nor `DISPLAY` set.

- Coming from i3? See [moving-from-i3.md](moving-from-i3.md) for config differences and tool replacements.
- For monitors, input devices, agent sessions, tray and portals, see [configuring.md](configuring.md).
- For logs, recovery and performance diagnostics, see [troubleshooting.md](troubleshooting.md).

## Building and prerequisites

1. **Build.** Inside the provided Arch Linux dev container:
   ```sh
   ./dev cargo build --release --workspace --bins
   ```
   For faster iteration while testing, `./dev cargo build` builds `target/debug/ri3` (ri3's crates unoptimized, heavy dependencies optimized).

   To build directly on the host without Docker, install the build dependencies listed in [docker/dev/Dockerfile](../docker/dev/Dockerfile) and run `cargo build --release --workspace --bins`.

2. **Host libraries.** If you built inside `./dev`, the host needs the matching shared libraries. Check with:
   ```sh
   ldd target/release/ri3 | grep 'not found'
   ```
   The library most often missing is `libseat.so.1` from `seatd` (`sudo pacman -S seatd` on Arch). You do not need to enable the `seatd` service; `libseat` talks to `systemd-logind` automatically.

3. **Recommended runtime tools.**
   - `xorg-xwayland` for X11 applications (started automatically unless `--no-xwayland` is passed, which also leaves the agent sessions of that ri3 without X11).
   - A Wayland or GTK terminal such as `foot`, `alacritty`, `kitty` or `wezterm` on `$mod+Return`.
   - `swaylock`, `swayidle`, `grim`, `slurp` and `wl-clipboard` for locking, idle timeouts, screenshots and clipboard CLI access.

4. **Check your config before starting:**
   ```sh
   target/release/ri3 -C
   ```
   `-C` validates the config ri3 will load and lists any `exec` lines that invoke X11-only tools alongside their Wayland replacements.

5. **Know how to exit.** `Ctrl+Alt+BackSpace` always exits ri3 on real hardware (except while the screen is locked). i3's default `$mod+Shift+e` binding and `ri3-msg exit` also exit the session.

## Trying ri3 nested in a window

Inside an existing Wayland or X11 session, ri3 defaults to the `winit` backend and opens in a regular window:

```sh
# Using the dev container:
RI3_NESTED=1 ./dev target/debug/ri3

# Or directly on the host:
./target/release/ri3
```

## Trying ri3 from a text console (VT)

1. Switch to an unused VT (for example `Ctrl+Alt+F3`) and log in. An existing X session stays on its own VT (check its number with `loginctl show-session $XDG_SESSION_ID -p VTNr`; with LightDM it is often VT7, `Ctrl+Alt+F7`).
2. From your ri3 checkout, start `ri3-session` and redirect stderr to a log file:
   ```sh
   ./target/release/ri3-session 2>/tmp/ri3.log
   ```
   If you have not configured keyboard layouts with `input` directives yet, prefix with `XKB_DEFAULT_LAYOUT=de` (or your layout code).

   `ri3` logs `ri3 is running` with its Wayland and IPC sockets and one `enabled` line per monitor. If it cannot open the seat, GPU or any monitor, it exits with an error and returns the console.

   **Note on running alongside X:** Single-instance applications (such as Chromium, Thunderbird or `xfce4-terminal`) open new windows in the session where they are already running. While an X session is still open, launch a standalone terminal (`foot` or `xfce4-terminal --disable-server`), or log out of X first.

3. The monitors switch modes briefly, then show an empty desktop with a pointer and any `bar {}` blocks drawn by `ri3-bar` (`ri3-bar` must sit next to `ri3` or be in `PATH`). Startup `exec` lines, bindings, tiling and IPC (`ri3-msg`, `i3ipc` scripts) work immediately.
4. Switch back to another VT with `Ctrl+Alt+F7` (ri3 pauses rendering while inactive) and return with `Ctrl+Alt+F3`.
5. Exit with `Ctrl+Alt+BackSpace` or `ri3-msg exit`.

If ri3 ever hangs on a VT, see [Recovering from a hang](troubleshooting.md#recovering-from-a-hang).

## Installing as a display manager session

To build release binaries into `dist/` and register ri3 with LightDM, SDDM or GDM:

```sh
./update
sed "s|^Exec=.*|Exec=${PWD}/dist/ri3-session --backend udev|" contrib/ri3.desktop |
    sudo tee /usr/share/wayland-sessions/ri3.desktop
```

After this, choose **ri3** on your login screen.

## Updating and restarting without closing apps

`ri3-session` supervises `ri3` and proxies Wayland connections so applications stay open across restarts and upgrades. Start `ri3-session` instead of `ri3` (it accepts the same options).

- **`./update`** builds the current checkout, replaces the binaries in `dist/` and restarts the running `ri3` into the new version. The screen pauses briefly (about 0.05 s in the test VM, `tests/perf/restart.sh`), then resumes with all windows, tabs, focus, marks, scratchpad, floating state, pointer position, binding mode, clipboard, bars and agent sessions intact. Input typed during the switch is preserved. If a key or mouse button is held down, ri3 waits up to 2 seconds before restarting.
- **`ri3-msg restart`** (or `$mod+Shift+r` in i3's default config) restarts the current binary without rebuilding.
- **Failure handling:** If the new binary fails to start, the running `ri3` stays active and reports the error. If `ri3` crashes, `ri3-session` restarts it while holding the last frame on the monitors. After repeated crashes within a minute, it retries without the saved layout, then falls back to the last version that ran stably, and exits to the console or display manager if all attempts fail.
- **Watchdogs:** If `ri3` stops or spends 3 seconds handling events without returning to the event loop, `ri3-session` checks whether it responds. After 10 seconds without an answer it restarts `ri3` while keeping apps open. If Xwayland hangs for 3 seconds (or hangs during a restart), it is terminated so the Wayland desktop stays responsive; X11 windows close and the next X11 app starts a fresh Xwayland.
- **State preservation:** A locked screen stays locked. Powered-off monitors stay off. A restart triggered while another VT is active waits until you switch back.

What resets across a restart: open popup menus, active pointer drags and active screen shares (the sharing app must start a new share). `exec_always` runs again while `exec` does not, matching i3. `ri3-bar` continues running unless its config or binary changed; a custom `i3bar_command` restarts.

Monitors keep their signal if the new `ri3` configures the same modes; if `output` lines changed, monitors blank for 1–2 seconds. The log records either `the monitors go on as they are` or `setting up the monitors from scratch` (with the reason), followed by `the desktop is back on the monitors`.

`ri3-session` itself only updates on the next login. If you run `ri3` directly without `ri3-session`, `restart` only reloads the configuration.

## Session environment

Programs launched by ri3 receive `WAYLAND_DISPLAY`, `I3SOCK`, `XDG_SESSION_TYPE=wayland`, `XDG_CURRENT_DESKTOP=ri3` and Xwayland's `DISPLAY`. On real hardware, ri3 also exports these to D-Bus and `systemd --user` so activated services (portals, notification daemons) connect to the session. Because the user D-Bus and systemd instances are shared across sessions, services launched while ri3 runs alongside an X session open their windows in ri3. ri3 restores the previous values on normal exit (see [troubleshooting.md](troubleshooting.md#session-environment-after-a-crash) if a crash leaves stale values).

ri3 also exports:

- `RI3_DOCS`: path to `$XDG_RUNTIME_DIR/ri3/AGENTS.md` (the built-in copy of [for-agents.md](for-agents.md) for AI agents and scripts; also printed by `ri3 --guide` and referenced by `ri3-msg -t get_version`).
- A directory prepended to `PATH` containing stand-in wrappers for `i3-msg`, `i3-nagbar`, `i3bar`, `i3-sensible-terminal`, `i3-sensible-editor`, `i3-sensible-pager`, `i3lock`, `nm-applet` and `pasystray`.

### Environment variables read at startup

| Variable | Effect |
| --- | --- |
| `XKB_DEFAULT_LAYOUT`, `XKB_DEFAULT_VARIANT`, `XKB_DEFAULT_OPTIONS` | Fallback keyboard layout when no `input` directive sets one |
| `XCURSOR_THEME`, `XCURSOR_SIZE` | Cursor theme and size (default `default`, `24`) |
| `RI3_DRM_DEVICE` | Override the rendering GPU, e.g. `/dev/dri/card1`, instead of the boot GPU (used even if it can only render in software) |
| `RI3_PLANES` | Hardware display planes: `default` (cursor and fullscreen scanout), `none` (disable hardware planes; try this if the screen flickers or the cursor misbehaves), `overlays` (use overlay planes for other windows too; saves power, may drop frames) |
| `RI3_LATE_FRAMES` | Set to `0` to render immediately after the previous scanout instead of delaying until just before vblank (try if video or animations stutter; slightly increases input latency) |
| `RI3_FOCUS_WAIT_MS` | How long a change of focus, tab or workspace waits for the windows to draw their new state where the picture is shown at once (tearing, headless); default half a refresh. On monitors in step with vblank it waits until the last safe moment before the next refresh. `0` shows the change at once; the windows then follow one refresh later |
| `RUST_LOG` | Log verbosity (e.g. `info`, `debug`, `info,ri3=debug,smithay::backend::drm=debug`) |

Current Chromium, Electron, Firefox, GTK and Qt apps run natively on Wayland with zero-copy `linux-dmabuf` buffers (see [moving-from-i3.md](moving-from-i3.md#apps)).

## Desktop portals

ri3 provides its own `xdg-desktop-portal` backend for [screen sharing](configuring.md#screen-sharing), [remote control and input capture](configuring.md#remote-control-and-input-capture), [app screenshots and color picking](configuring.md#screenshots-for-apps) and [global shortcuts](configuring.md#shortcuts-of-apps). `xdg-desktop-portal-gtk` handles file choosers, settings and remaining portals.

Install `pipewire`, `wireplumber`, `xdg-desktop-portal` and `xdg-desktop-portal-gtk`, then install the portal files (re-run whenever these files change):

```sh
sudo install -m644 contrib/ri3.portal /usr/share/xdg-desktop-portal/portals/ri3.portal
install -Dm644 contrib/ri3-portals.conf ~/.config/xdg-desktop-portal/ri3-portals.conf
systemctl --user try-restart xdg-desktop-portal
```

Add the following to `~/.config/ri3/config` so a portal process left running from a previous session (such as i3) picks up ri3:

```
exec systemctl --user try-restart xdg-desktop-portal
```

If an app does not receive portal responses, see [troubleshooting.md](troubleshooting.md#desktop-portals-not-answering).

## What is tested and what is not

`tests/vm/run.sh` tests the `udev` backend and `ri3-session` inside a QEMU virtual machine (see [tests/vm/README.md](../tests/vm/README.md)): console login, keyboard and mouse input, monitor modes, scaling and rotation, monitor and GPU hotplug, DPMS, VT switching, screen locking, direct scanout, hardware cursor, restarts, exit, crash recovery and startup errors. Virtual monitors do not take time to re-sync their signal, so restart tests verify kernel KMS operations directly via ftrace.

Behaviors that only real hardware exercises: GPU driver framebuffer modifiers and memory bandwidth limits across multiple monitors, hardware cursor rendering, direct fullscreen scanout for browsers, high refresh rates, DisplayPort link renegotiation, docks and suspend/resume. When reporting hardware issues, include the log and whether `RI3_PLANES=none` changes the behavior.

Not yet tested with real clients: pointer lock and confinement, cursor shapes, presentation timing.

Not yet implemented: custom modes (`mode --custom`), adaptive sync (VRR), including the pointer in screenshots, dmabuf screencopy.
