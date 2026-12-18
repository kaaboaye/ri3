# Development and architecture

This document covers ri3's design decisions, crate layout, internals and local development workflow. For installing and using ri3, see [running.md](running.md).

## Design decisions

1. **i3 4.25 interface compatibility.** The compatibility target is the external interface of i3 4.25: config syntax and semantics, the command language (`i3-msg`, `bindsym ... exec`, `for_window`), the IPC protocol (`i3-msg`, `i3ipc` libraries) and the i3bar protocol (`status_command`, e.g. `i3status`). Internal architecture does not follow i3.
   - An existing `~/.config/i3/config` loads unchanged. ri3-specific features use new directives. See [moving-from-i3.md](moving-from-i3.md).
   - Commands look to the user as they did under i3, also where Wayland clients would react differently. The `fullscreen` command gives a Wayland window the whole output without telling it that it is fullscreen (it stays tiled): in that state Chromium and other apps hide their tabs and toolbars, which as X11 apps under i3 they never did. Only a window that asks for fullscreen itself (F11, a video) is told; the tree remembers that across restarts (`AppFullscreen` in `ri3-tree`).
   - X11-only tools started from an i3 config (`xrandr`, `i3lock`, `xset`, `xss-lock`) need Wayland counterparts. ri3 implements the Wayland protocols they require (`layer-shell`, `session-lock`, `idle-notify`, `output-management`, `screencopy`, and others; see [protocols.md](protocols.md)) and supports sway's `output` and `input` directives.
2. **Wayland compositor, not an X11 window manager.** X11 is in maintenance mode, and window-group screen sharing and isolated agent sessions require the display server to own rendering and input routing. X11 applications run through Xwayland.
3. **Sharing window groups.** The xdg-desktop-portal `ScreenCast` backend offers outputs, individual windows and *groups* (any container in the layout tree, such as a tabbed or split container), streamed over PipeWire.
   - The stream tracks the container live: moving windows in or out updates what is shown, switching tabs changes the frame, and the stream keeps rendering while the container is on a hidden workspace.
4. **Computer use for AI agents.** Multiple agents can work in parallel alongside the user in the same desktop session.
   - Each agent works in an *agent session*: a separate `ri3 --agent NAME` instance that appears as an ordinary window on the user's current workspace, titled `NAME (agent)`. It can be moved, tabbed, floated or closed (which ends the session). Unlike normal apps, opening it never steals focus. `assign` and `for_window` rules can move or float sessions.
   - Inside, the session is an isolated desktop with its own Wayland socket, seat (pointer and keyboard focus), clipboard, tiling tree (every app maximized/tabbed), private D-Bus session bus and runtime directory. Popups and file choosers stay inside it, nothing inside can steal the user's focus or read their screen, and a crash inside does not affect the user's session.
   - The session desktop is always 1280x800 pixels so agent coordinates stay stable when the user resizes or rearranges the window. It is scaled to fit the window with letterboxing where aspect ratios differ, and rendered at higher resolution when the window is larger.
   - Sessions render on the CPU and keep drawing while hidden (behind another tab, on another workspace, or while the screen is locked).
   - The user takes control by clicking, typing or scrolling in the session window (hovering or focusing does nothing). While the user is in control, the title changes to `NAME (you are in control)` and agent actions fail with `user_in_control`. Control returns to the agent when the user leaves the window or after two minutes without input.
   - Single-instance apps (such as Chromium) run as separate instances inside the session with a per-session profile kept in `~/.local/state/ri3/sessions/NAME` so logins persist across restarts.
   - Sessions share the user's home directory and socket-based services (such as 1Password and `ssh-agent`), do not start conflicting user services, and clean up when stopped (see [configuring.md](configuring.md#agent-sessions)).
   - Consent is granted per agent session, not per individual action.
5. **Hot reload across restarts and upgrades.** `ri3-msg restart` (and crash recovery) replaces the compositor process while keeping applications open and restoring their window layout.

AI agents running on a ri3 desktop learn how to interact with it from [docs/for-agents.md](for-agents.md). That file is compiled into `ri3`, written next to the IPC socket as `$XDG_RUNTIME_DIR/ri3/AGENTS.md`, and exposed via `$RI3_DOCS` and `ri3 --guide`.

### Computer use API

- **Protocol:** JSON messages over IPC sockets. Session lifecycle (`session start|stop|list`) goes to the host compositor's socket; input and inspection actions go to the session's socket (`$XDG_RUNTIME_DIR/ri3/agent-NAME.sock`). Coordinate scaling, key mapping and input injection happen inside the compositor.
- **One binary, two front ends** (`ri3-agent`):
  - `ri3-agent <action> ...`: CLI for shell-based harnesses. Screenshots are saved as PNG files; secrets can be piped with `ri3-agent type --stdin` or read via `--command` so they never enter model context.
  - `ri3-agent mcp`: stdio MCP server that returns screenshots inline and structured JSON (`structuredContent`). Starts immediately and connects lazily to the socket.
- **Actions:** Mirrors Anthropic's computer-use toolset (also covering OpenAI and Gemini toolsets): `screenshot`, `zoom`, `left_click`, `right_click`, `middle_click`, `double_click`, `triple_click` (with modifiers), `left_click_drag`, `mouse_move`, `left_mouse_down`, `left_mouse_up`, `cursor_position`, `scroll`, `type`, `key`, `hold_key`, `wait`. Coordinates are pixels of the 1280x800 desktop. `type` handles arbitrary Unicode regardless of keyboard layout (missing characters use a temporary keymap; emoji use `text-input` where supported).
- **ri3-specific actions:** `session start|stop|list`, `launch` (starts an app in the session and reports opened windows or errors), `i3_command` (runs i3 commands in the session's compositor), `windows` (lists session windows with app id, title, geometry and focus), `session_status` and `wait_for_control`.
- **Batching:** `batch` runs a list of actions in one call, stops on the first failure (`failed_at`, `done`), and can capture a final screenshot once frames settle. `wait_for_window`, `expect_focus`, `wait_for_change` (a region) and `wait_for_idle` (the focused window took all input and stopped drawing) wait inside it.
- **Input at the pace of the apps:** Every app that gets agent input is asked to confirm it (`xdg_wm_base.ping`, `_NET_WM_PING` twice for X11 windows). Replies to input actions, and typing, wait while an app has more than 128 events it has not confirmed, so a fast agent cannot fill an app's socket (which costs the app its connection). An app that ends with unconfirmed input stops the batch with `window_gone`. Settled pictures count their reaction window from when the app took the input (`settle: "input"` skips it). Return right after `type` first waits until a dialog is idle (GTK's file chooser ignores it for ~0.2 s after a name was typed), and text beyond U+FFFF waits until the app enabled the text field it was clicked into (as keys, Chromium cuts it to 16 bits).
- **Secret entry:** `type --command PROGRAM ARGS...` (`from_command` in MCP) types the command's stdout (without trailing newline) into the currently focused window, aborting with `focus_changed` if focus moves. The agent never sees the output.
- **Timing and responsiveness:** The compositor replies immediately; operations that wait (sleeps, key holds, watching launched windows, chunked typing, settling screenshots) run in `ri3-agent`.
- **Planned:** Accessibility tree with element references (AT-SPI), per-seat clipboard access.

## Architecture

ri3 is a Cargo workspace designed to keep compile times short. Heavy dependencies stay isolated so the core logic crates compile in seconds and can be unit tested without a display:

| Crate | Role | Heavy deps |
| --- | --- | --- |
| `ri3-config` | i3 config and command parser driven by i3's parser specs | none |
| `ri3-ipc` | i3 IPC wire format and message types | `serde` |
| `ri3-tree` | Layout tree, command semantics, layout snapshots, transactions | none |
| `ri3-icons` | Application icons from `.desktop` files and icon themes (titlebars, tray) | `resvg` |
| `ri3` | Compositor: backends, rendering, input, Xwayland, IPC, agent sessions, portals | `smithay`, `pipewire`, `zbus` |
| `ri3-keeper` | `ri3-session` binary: Wayland proxy and supervisor keeping apps alive across restarts | none |
| `ri3-msg` | `i3-msg`-compatible IPC client | none |
| `ri3-compat` | Stand-ins for i3 config helpers (`i3-sensible-*`, `i3lock`, tray wrappers) | none |
| `ri3-agent` | Computer use CLI and stdio MCP server | none |
| `ri3-bar` | `i3bar` layer-shell panel (workspaces, binding mode, i3bar protocol, SNI tray) and `ri3-nagbar` | `sctk`, `pango`, `zbus` |

### Compositor backends

- `udev`: Real hardware via DRM/KMS, libinput and logind/seatd (see [running.md](running.md)).
- `headless` and `headless-gpu`: Offscreen CPU (pixman) and GPU render-node backends for end-to-end tests and benchmarks.
- `winit`: Runs inside an existing Wayland or X11 session as a regular window for development and testing.
- `nested`: Used by agent sessions to run a CPU-rendered compositor inside a window of the parent `ri3`.

### Agent session supervisor

Each agent session is managed by a dedicated `ri3-supervisor` process (invoked through `ri3 --agent-session`). It creates the session's runtime directory and D-Bus bus, starts the nested `ri3`, and tears everything down in order on exit (closing windows, signaling processes, then killing stragglers). It also cleans up if either compositor crashes and reaps orphaned grandchildren.

### Layout snapshots and rendering

A command or new window updates the layout tree immediately and produces an immutable snapshot. Affected windows are asked to redraw at their new sizes, and the snapshot goes live atomically in one frame once they respond, preventing half-resized frames.

Most clients respond within a few milliseconds. Transactions wait at most 30 ms, and do not wait at all for windows that missed the deadline previously; those windows are clipped to their tile (or edge-extended) until they commit a new buffer. Windows a layout hides, or does not wait for, have their new buffers held back until it is shown, and so has what windows draw in answer to anything else a layout tells them.

Windows that gain or lose the focus (also by a change of tab or workspace) are waited for as well, but only as long as that does not delay the picture: on a monitor in step with vblank until the last moment a frame can start for its next refresh, where frames are shown at once (tearing, headless) at most half a refresh, which is how much later the windows' answer would come otherwise. Most redraw that within a millisecond or two, so the first frame shows the change complete instead of the windows one refresh later.

X11 windows answer with their first buffer of the new size, and with a commit of the current size when their focus changes (using the same focus-wait and slow-window fallback as Wayland windows). Xwayland holds back their commits while ri3 resizes the frame and the window in it (otherwise the larger frame can show black where the window has not reached yet), and for apps that support `_NET_WM_SYNC_REQUEST` (GTK, Qt, Chromium, Firefox) until they say they have drawn it. For other X11 apps, ri3 briefly holds back commits (`_XWAYLAND_ALLOW_COMMITS`) across a resize or initial map — up to 5 ms where frames are shown at once, or until shortly before the vblank render deadline on monitors in step with vblank — so the client finishes redrawing before Xwayland commits. New X11 windows are configured to their tile before being mapped, and closing X11 windows keep their last contents until remaining windows have redrawn. Rendering reads only from the active snapshot and draws on demand when damage occurs. Use `ri3-msg -t timings` to inspect per-change latency, `ri3-msg -t frames` for how many frames each monitor was sent and how many of them ri3 drew anew (a cursor that moves on its own plane draws nothing), and see [tests/perf/README.md](../tests/perf/README.md) for the i3 latency comparison and the efficiency suite.

### Restarting without closing apps

On Wayland, closing the display server normally terminates every client. `ri3-session` (`ri3-keeper`) sits between applications and `ri3`, tracking each client's Wayland objects (surfaces, windows, buffers, selections, input devices). When `ri3` restarts or crashes, `ri3-session` starts a new `ri3`, replays the client state onto it (clients only observe routine events like a brief focus loss), and `ri3` restores windows into the saved layout tree. `ri3-session` also owns Xwayland (started lazily on the first X11 client). The keeper uses under 2 MB of memory and is replaced only on the next login.

To keep monitors from blanking for 1–2 seconds during a restart, `ri3-session` holds the logind/seatd seat and passes DRM and input file descriptors to `ri3`. During a restart, the new `ri3` starts and initializes while the old one is still displaying frames (if the new binary fails, the old one keeps running). The old `ri3` then exits while leaving its last scanout buffer on the monitors; the new `ri3` keeps the same display mode and presents once all windows, bars and lock screens have redrawn. Input events queued during the handoff remain in the kernel device buffers.

## Local development setup

1. **Containerized builds and tests:** Everything builds and runs inside the `ri3-dev` Arch Linux container (`docker/dev/Dockerfile`) so the host stays clean. Run commands through `./dev`:
   ```sh
   ./dev cargo test
   ./dev tests/check.sh          # unit tests, clippy, and all headless e2e scenarios
   ```
   After rendering changes, also run the GPU headless suite:
   ```sh
   ./dev env RI3_E2E_BACKEND=headless-gpu tests/e2e/run-all.sh
   ```
2. **Nested window and VM testing:**
   - `RI3_NESTED=1 ./dev target/debug/ri3` opens ri3 in a window on your current Wayland or X11 desktop.
   - `tests/vm/run.sh` boots a QEMU virtual machine with systemd-logind, virtio-gpu and virtual monitors to test the `udev` backend and `ri3-session` restarts (see [tests/vm/README.md](../tests/vm/README.md)).
3. **Efficiency suite:** `tests/perf/suite.sh` measures everyday workloads (idle, moving the mouse within a window, across windows and over an empty desktop, typing, scrolling, video, dragging windows, switching workspaces, fifty windows, screen sharing, two monitors) in the VM on the `udev` backend, for ri3 and for i3 on Xorg: CPU time, wakeups, memory growth and the frames ri3 sent. `--check` fails when ri3 does more than i3, than the work needs, or than in the last good run (`tests/perf/suite-baseline.json`). Run `--quick --check` (about 3 minutes) after changes to drawing, input or frame timing; the whole suite runs daily on `main`. See [tests/perf/README.md](../tests/perf/README.md#the-efficiency-suite).
4. **Reference checkouts:** For compatibility work, i3 4.25.1 is expected at `./i3` and the smithay ri3 builds on (including `anvil`) at `./refs/smithay`. Both directories are gitignored.
   - ri3 uses smithay's `master` from a fork that carries fixes not upstream yet; [smithay.md](smithay.md) lists them and how to move to a newer smithay.
   - `crates/ri3-config/specs/*.spec` are copied from `i3/parser-specs` and drive the config and command parsers at runtime.
5. **Licensing rules:** ri3 is MIT-licensed. i3 (BSD-3-Clause), sway, wlroots and smithay (MIT) are permissively licensed; any code ported from them must keep its copyright notice. niri and cosmic-comp are GPL-3.0: read them for ideas only, never copy code.
6. **Patched crates:** `vendor/` holds third-party crates ri3 builds with a patch of its own, each with its license and a note of what changed and why (`vendor/reis/RI3.md`). The root `Cargo.toml` puts them in place of the crates.io release (`[patch.crates-io]`) and keeps them out of the workspace, so they are not linted or tested as ri3's crates.
