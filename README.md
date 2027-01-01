# ri3

An i3-compatible tiling Wayland compositor written in Rust on [smithay](https://github.com/Smithay/smithay), with hot reload, window-group screen sharing and built-in computer use for AI agents.

ri3 loads an existing `~/.config/i3/config` as-is, speaks i3's IPC and i3bar protocols, and adds three things that require owning the display server: restarting the compositor without closing applications, sharing any tiling container as a single screen-cast stream, and running AI agents in isolated desktop sessions tiled alongside your own windows.

![ri3 running a tabbed terminal container, an i3status bar, and a live agent session window](docs/images/desktop.png)

## Features

- **i3 4.25 interface compatibility.** Config syntax and semantics (driven at runtime by i3's own parser specs), the command language (`for_window`, `assign`, marks, scratchpad), the IPC protocol (`i3-msg`, `i3ipc` libraries) and the `i3bar` protocol (`i3status` via `ri3-bar`, plus StatusNotifierItem tray icons and controls of its own for sound, network, Bluetooth and the session). The parser is checked with test cases ported from i3's own test suite, and the rest by end-to-end scenarios (`tests/e2e`).
- **Wayland and X11 apps.** Built on smithay (DRM/KMS, libinput, `systemd-logind`/`seatd`), with Xwayland started on demand for X11 clients. Monitors and input devices are configured with sway's `output` and `input` syntax.
- **Hot reload without losing windows.** `ri3-session` proxies Wayland connections and holds the seat while `ri3` restarts or upgrades. Applications stay open, windows return to their layout, and monitors keep their picture without re-syncing.
- **Computer use for AI agents.** `ri3-agent session start NAME` opens a separate 1280x800 desktop as an ordinary tiled window on your workspace without stealing focus. Each session has its own Wayland socket, pointer, keyboard focus, clipboard and private D-Bus bus, and keeps rendering while hidden or locked. Agents drive it via the `ri3-agent` CLI or stdio MCP server (`ri3-agent mcp`) with `screenshot`, `zoom`, mouse/keyboard actions, `launch`, `i3_command`, `batch` and secret typing (`type --command`). Clicking, typing or scrolling in the window hands control to you until you leave it or go idle for two minutes.
- **Window-group screen sharing and portals.** Built-in `xdg-desktop-portal` backend for `ScreenCast`, `Screenshot`, `PickColor` and `GlobalShortcuts` (push-to-talk with press and release). `ScreenCast` shares monitors, single windows or any layout container (such as a tabbed split) over PipeWire, tracking tab switches and window moves live without exposing tab titles or hidden panes.

![ri3 screen-share picker highlighting a tabbed window group](docs/images/share-picker.png)

### Latency compared to i3

`tests/perf/latency.py` benchmarks ri3 (under `ri3-session`) side by side against i3 on Xvfb, sending identical IPC commands on dedicated CPU cores and measuring framebuffer changes (headless CPU rendering; display refresh latency is excluded on both sides):

- Most layout changes appear within 10 ms, including next to a client that takes 150 ms to redraw (transactions wait at most 30 ms and stop waiting for slow windows).
- A change of focus, tab or workspace is finished in its first frame: with terminals that draw at once 1.2–1.7 ms (i3: 1.5–3.5 ms), with Chromium 1.5–1.9 ms (i3: 3.0–9.7 ms), with xfce4-terminal 5.1–6.0 ms (i3: 6.3–23.6 ms).
- What windows draw after the first frame of a change (a terminal's text, GTK's second picture after a new size) comes as soon as it is drawn, not a refresh later: xfce4-terminal finishes a resize in 10 ms (i3: 29 ms), a tab switch in 6 ms (i3: 10 ms) and a change of workspace in 5 ms (i3: 24 ms); opening a terminal takes 21 ms (foot; xterm on i3: 18 ms), xfce4-terminal 57 ms (i3: 61 ms), a terminal next to gtk3-demo or Chromium 23 ms (i3: 22–23 ms).
- Still behind i3 in `latency.py`: the first change of a layout that resizes windows takes 6–10 ms vs 1 ms on i3, because ri3 shows it once the windows have drawn their new size, so nothing is half-drawn. With `immediate_resize enabled` it shows at once, in 0.4–1.5 ms, as on X11, and the windows' new contents follow a few milliseconds later. For fast terminals (foot vs xterm) and X11 apps through Xwayland (xterm), the finished picture of a resize also takes 7–9 ms vs 4–5 ms on i3 (foot redraws in 5–6 ms; for non-sync X11 windows ri3 holds commits up to 5 ms so Xwayland does not commit half-drawn frames). xfce4-terminal's first picture of a new window comes at 55 ms (i3 shows its empty window at 20 ms).

On a monitor, from a key press to the picture (`tests/perf/monitor.sh`: a virtual machine with a 60 Hz vblank, i3 on Xorg without a compositor, everything drawn by the CPU), the middle of the screen shows the first change after 21 ms with ri3 and 9 ms with i3, the finished picture after 23 ms and 10 ms (terminals that draw at once); with xfce4-terminal, 23 ms vs 10 ms for the first change and 36 ms vs 39 ms for the finished picture. Most of the difference on fast terminals is waiting for the next refresh: X without a compositor draws into the picture being scanned out, with tearing, and ri3's software rendering there takes 3–6 ms a frame. On GPUs that can flip without waiting for vblank, ri3 lets the first change after a key press tear the same way (`tearing_on_input`); the virtual machine cannot do that, so it is not measured yet.

Run `ri3-msg -t timings` in any live session to inspect per-change timings on real hardware.

## Quick start

There are no distribution packages yet; build from source. The repository includes a Docker build environment (`./dev`, based on `docker/dev/Dockerfile`) so the host does not need Rust or build headers installed.

### 1. Build

```sh
git clone https://github.com/kaaboaye/ri3.git
cd ri3
./dev cargo build --release --workspace --bins
```

To build directly on the host without Docker, install the packages listed in [docker/dev/Dockerfile](docker/dev/Dockerfile) and run `cargo build --release --workspace --bins`.

If you built inside `./dev`, check that the host has the runtime libraries (usually `seatd` for `libseat.so.1` and `xorg-xwayland` for X11 apps):

```sh
ldd target/release/ri3 | grep 'not found'
```

### 2. Try it in a window

Inside an existing Wayland or X11 session, ri3 opens in a nested window automatically (`winit` backend):

```sh
# Check how ri3 reads your existing i3 config (reports any X11-only exec lines):
./target/release/ri3 -C

# Run nested inside the dev container:
RI3_NESTED=1 ./dev target/release/ri3

# Or run nested directly on the host:
./target/release/ri3
```

### 3. Install as a login session

Build release binaries into `dist/` and register a Wayland session entry for LightDM, SDDM or GDM:

```sh
./update
sed "s|^Exec=.*|Exec=${PWD}/dist/ri3-session --backend udev|" contrib/ri3.desktop |
    sudo tee /usr/share/wayland-sessions/ri3.desktop
```

Log out and pick **ri3** on the login screen (or try it from a text console first; see [docs/running.md](docs/running.md)). For screen sharing, screenshots and global shortcuts, also install the portal files described in [docs/running.md#desktop-portals](docs/running.md#desktop-portals).

## Documentation

- [Installing and running](docs/running.md) — prerequisites, running from a VT or display manager, hot reload (`ri3-session` and `./update`), environment variables and portal setup.
- [Moving from i3](docs/moving-from-i3.md) — reusing `~/.config/i3/config`, X11-to-Wayland tool replacements, output naming, HiDPI scaling and locking.
- [Configuring ri3](docs/configuring.md) — monitors, input devices, remote desktops, idle/locking, screenshots, input methods, agent sessions, the bar's sound and network controls, tray and desktop portals.
- [Troubleshooting](docs/troubleshooting.md) — log locations, hang/crash recovery, blurry X11 apps, tray/portal checks and `ri3-msg -t timings`.
- [Protocol support](docs/protocols.md) — implemented and missing Wayland protocols, X11/EWMH properties and portals.
- [Guide for AI agents](docs/for-agents.md) — self-contained reference shipped inside `ri3` (`ri3 --guide`, `$RI3_DOCS`) for agents operating on a ri3 desktop.
- [Development and architecture](docs/development.md) — design decisions, crate layout, internals (`ri3-session`, layout snapshots, backends) and test suites.

## Status and limitations

ri3 is its author's daily desktop. It is tested with unit tests, headless e2e scenarios and a QEMU VM suite for the `udev` backend.

Current limitations:

- **No distro packages yet:** built from source.
- **Missing display features:** no color management or HDR, no custom modes (`mode --custom`), no adaptive sync (VRR), no pointer in screenshots, no dmabuf screencopy.
- **X11 limitations:** X11 apps are blurry on scaled monitors; XEmbed tray icons are not supported (StatusNotifierItem only); a few X11/EWMH requests (`sticky`, `_NET_WM_DESKTOP`, `_NET_CURRENT_DESKTOP`, `_NET_CLOSE_WINDOW`) are still missing.
- **Missing Wayland protocols:** `gamma-control` (night light), `ext-workspace`, `security-context` (Flatpak isolation), `pointer-gestures`, `tablet-v2`, `xdg-toplevel-drag` and `xdg-session-management` are not implemented yet. See [docs/protocols.md](docs/protocols.md) for the full list.
- **Hardware coverage:** real hardware so far means one desktop; most GPUs (NVIDIA, Intel) and multi-GPU dock setups have not been tried.

## License

MIT. See [LICENSE](LICENSE).
