# ri3 is an i3 rewrite in Rust, as a Wayland compositor, with extra features

## Decisions

1.  The basic UX is the same as in i3. It is to be as easy to migrate from i3 as possible.
    - The compatibility target is the *interface* of i3 4.25: config file syntax and semantics, the command
      language (`i3-msg`, `bindsym … exec`, `for_window`), the IPC protocol (i3ipc libraries, `i3-msg`
      equivalents) and the i3bar protocol (`status_command`, e.g. i3status). How ri3 works inside does not
      follow i3.
    - An existing `~/.config/i3/config` must load unchanged. ri3-only features are new directives.
      [docs/moving-from-i3.md](docs/moving-from-i3.md) is for people who come from i3.
    - X11-only helpers started from the config (`xrandr`, `i3lock`, `xset`, `xss-lock`, …) need their Wayland
      counterparts. ri3 implements the protocols those need (layer-shell, session-lock, idle-notify,
      output-management, screencopy, …) and has an `output` directive for monitor layout and scaling.
2.  ri3 is a Wayland compositor, not an X11 window manager. Long term X11 is in maintenance mode, and points 3
    and 4 need the display server itself to own rendering and input routing. X11 apps run through Xwayland.
3.  Sharing window groups. When sharing a screen in Chromium for a Google Meet or something similar I can also
    select a window group instead of only a window or an entire screen.
    - A group is any container in the tree, typically a tabbed or split container holding several windows.
    - The stream follows the container live: windows moved in or out during a call appear or disappear,
      switching tabs switches what is shown, and the stream keeps rendering when the container is not visible.
    - Implemented as an xdg-desktop-portal ScreenCast backend (one of the portals ri3 serves) that offers outputs, windows and groups, streaming
      through PipeWire.
4.  Computer Use for AI agents. Several agents can work in parallel with the user in the same session, like
    several people sharing one computer. Example: an agent opens a website in a normal Chromium and uploads
    files through the native file chooser while I keep working.
    - Each agent works in an agent session: a separate ri3 (`ri3 --agent NAME`) that shows up as one window in my ri3,
      titled with the name the agent gave it. It opens like any app, on the workspace I am looking at, and can be moved,
      tabbed, floated and closed (which ends the session). The one difference: it never takes my focus. `assign` and
      `for_window` rules send sessions elsewhere.
    - The session is a whole desktop of its own: its own Wayland socket, seat (keyboard focus, pointer),
      clipboard, tiling (every app full screen, tabbed), D-Bus session bus and runtime directory. Windows, popups and
      dialogs (including the file chooser) can only appear inside it, and nothing in it can take my focus or read my
      screen. A crash in a session does not affect my session.
    - That desktop always has 1280×800 pixels. Agents work from their last screenshot, so nothing may move in it when I
      rearrange my windows, and web pages need that width. It is scaled down to fit its window, with black bars where
      the shape differs, and drawn at a higher resolution where there is room, so it is sharp when I look closer.
    - Sessions draw on the CPU and keep rendering while nobody sees them (in a tab behind another, on another
      workspace), so screenshots work while I am elsewhere or my screen is locked.
    - I take control by doing something in the window: a click, a key, scrolling. Passing over it with the pointer or
      focusing it means nothing. While I am in control the title says so and agent actions fail with
      `user_in_control`, e.g. while I solve a captcha or MFA for it. The agent goes on when I leave the window, or
      after two minutes without input.
    - Apps that keep one instance per user (Chromium) run as a separate instance inside the session, with
      their own profile, kept per session name so logins survive.
    - A session keeps access to my files and to services that work through sockets, like 1Password and ssh-agent, but
      starts none that would get in the way of mine, and leaves nothing behind when it ends
      ([what it shares](docs/running.md#agent-sessions)).
    - Consent is given once per agent session, not per action.
5.  ri3 can be replaced by a new version while I work. `restart` (and a crash) keeps all apps running and puts
    their windows back where they were, like `restart` in i3.

Any agent, also one that just works in a terminal, finds out where it is from [docs/for-agents.md](docs/for-agents.md):
what ri3 is, which tools work and how not to disturb the user. It is compiled into ri3, which puts it next to its socket
as `AGENTS.md` and points `$RI3_DOCS` there.

### Computer Use API

- One protocol: JSON messages on IPC sockets. `session start|stop|list` go to my ri3; actions go to the session's
  own socket (`$XDG_RUNTIME_DIR/ri3/agent-NAME.sock`). Scaling, key mapping and input live in the compositor.
- One binary with two front ends, both thin translators of that protocol:
  - `ri3-agent <action> …` is a CLI. It works in every harness through the shell; screenshots are written to a
    PNG file the harness then reads. Secrets can be piped (`ri3-agent type --stdin`) so they never enter the
    model's context.
  - `ri3-agent mcp` is a stdio MCP server that returns screenshots inline. It starts instantly and connects to
    the socket lazily. Claude Code's and Codex's built-in computer use does not run on Linux, so this fills that gap.
- Actions mirror Anthropic's computer-use toolset (it also covers OpenAI's and Gemini's sets): `screenshot`,
  `zoom`, `left_click`/`right_click`/`middle_click`/`double_click`/`triple_click` (with modifiers),
  `left_click_drag`, `mouse_move`, `left_mouse_down`/`left_mouse_up`, `cursor_position`, `scroll`, `type`, `key`,
  `hold_key`, `wait`. Coordinates are pixels of the session's screenshot, which shows its 1280×800 desktop.
  `type` handles any Unicode regardless of the keyboard layout (characters missing from it are typed through a
  temporary keymap, emoji through text-input where the text field has it).
- ri3-specific: `session start|stop|list`, `launch` (start an app inside the session; tells the windows it opened, or
  why it failed), `i3_command` (i3 commands in the session's own ri3), `windows` (the session's windows with app id,
  title, geometry, focus), `session_status` and `wait_for_control` (whether the user is in control).
- `batch` runs a list of actions in one call and can end with a screenshot once the picture is still: harnesses spend
  seconds on every call, ri3 milliseconds.
- `type` takes the text from a program's output if asked (`op read …`): the agent never sees the secret, and it is only
  typed into the window that had the focus when the agent asked.
- Failures carry a code next to the message; the MCP server returns replies as `structuredContent` too.
- ri3 answers at once. What takes time (waiting, holding a key, watching what a launched program does, typing long
  texts piece by piece, waiting for a still picture) happens in `ri3-agent`.
- Later: an accessibility tree with element refs (AT-SPI), per-seat clipboard access.

## Architecture

Cargo workspace. Heavy dependencies stay in one crate so the rest compiles in seconds:

| crate | what | heavy deps |
| --- | --- | --- |
| `ri3-config` | i3 config and command parser, driven by i3's own parser specs | none |
| `ri3-ipc` | i3 IPC wire format and message types, shared by server and clients | serde |
| `ri3-tree` | layout tree and command semantics, layout snapshots, transactions | none |
| `ri3-icons` | application icons from desktop files and icon themes, for titlebars and the tray | resvg |
| `ri3` | the compositor: backends, rendering, input, Xwayland, IPC server, agent sessions, screen casting | smithay, pipewire, zbus |
| `ri3-keeper` | `ri3-session`: keeps apps connected while ri3 restarts | none |
| `ri3-msg` | `i3-msg` compatible client | none |
| `ri3-compat` | stand-ins for programs i3 configs start: `i3-sensible-terminal` and its siblings, `i3lock`, tray applets | none |
| `ri3-agent` | Computer Use CLI and MCP server | none |
| `ri3-bar` | i3bar as a layer-shell panel: workspace buttons, binding mode, i3bar protocol status line, tray; `ri3-nagbar` | sctk, pango, zbus |

The compositor has these backends: `udev` (real hardware: DRM/KMS, libinput, a logind/seatd session; see
[docs/running.md](docs/running.md)), `headless` and `headless-gpu` (tests), `winit` (a window in another session, for development)
and `nested` (agent sessions: a CPU-rendered window in the parent ri3).

Every agent session has a small process of ri3 that looks after it (`ri3-supervisor`). It makes the session's runtime
directory and bus, starts the session's ri3 and ends everything in order: windows are closed first, then apps are asked to
end, then killed. It also does that when the session's ri3 crashes or mine is gone, and it is the parent of whatever
loses its own, so nothing gets away.

How a change gets on screen: a command or a new window changes the tree at once. The resulting layout becomes an
immutable snapshot, its windows are asked for their new sizes, and the snapshot replaces the one on screen in a
single frame once they have drawn themselves, so there are no half-resized frames. Most windows need a few
milliseconds for that. Nobody waits longer than 30 ms, and not at all for a window that was slower the last time: it
is cut off at its new place, or its edge is continued, until it has drawn itself. Rendering reads the snapshot, not the
tree. A frame is only drawn when something changed. `ri3-msg -t timings` tells how long each change took and what it
waited for; [tests/perf](tests/perf/README.md) compares that with i3.

How apps survive a restart: on Wayland the compositor is the display server, so apps end with it. `ri3-session`
therefore starts ri3 and stands between it and the apps. It reads every message on the way, so it knows each app's
windows, buffers, clipboard and so on. When ri3 ends, it starts ri3 again, creates all of that anew there (the app
only sees what can happen at any time, such as losing the focus for a moment) and ri3 puts the windows into the
layout it saved. It also runs Xwayland, from the first X11 app on. The keeper itself costs less than 2 MB. It is small
and changes rarely: a new version of it is used from the next login on.

How a restart stays invisible: a monitor needs one to two seconds to show a picture again after its signal was gone, so
it must never go. The keeper therefore also holds the seat (logind's permission to use the GPUs and input devices) and
hands the devices to the ri3 it started, and to nobody else. The next ri3 gets ready while the old one still runs; one
that fails to changes nothing. Then the old one ends and leaves its last picture on the monitors. The new one goes on in
the same mode, and replaces the picture once every window, panel and lock screen has its contents back. What was typed
meanwhile waits in the devices.

## Local development setup

1. Everything is built and tested inside the `ri3-dev` Docker image (`docker/dev/Dockerfile`) so the host stays
   clean. `./dev <command>` runs a command in it, e.g. `./dev cargo test`.
2. `./dev` can run ri3 headless (end-to-end tests drive it through `ri3-msg` and `ri3-agent`, screenshots
   included) or, with `RI3_NESTED=1`, as a window on the host session to look at it. The host's Wayland socket
   is forwarded if it has one, otherwise its X display. `tests/vm/run.sh` runs it on the hardware of a virtual
   machine; do that after changing the `udev` backend.
3. For reference, i3 is cloned into `./i3` and smithay (with its example compositor `anvil`) into
   `./refs/smithay`. Both are gitignored.
4. Licensing: ri3 is MIT. i3 (BSD-3-Clause), sway, wlroots and smithay (MIT) are permissive; code ported from
   them keeps its copyright notice. niri and cosmic-comp are GPL-3.0: read them for ideas, never copy code.
