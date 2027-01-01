End-to-end scenarios: shell scripts that run inside a headless ri3 session, so `I3SOCK`, `WAYLAND_DISPLAY` and
`DISPLAY` point at it.

    ./dev tests/check.sh                              unit tests, clippy and all scenarios (about a minute)
    ./dev tests/e2e/run-all.sh                        all scenarios side by side, with a summary
    ./dev tests/e2e/one.sh commands [BACKEND]         one of them
    ./dev env RI3_E2E_BACKEND=headless-gpu tests/e2e/run-all.sh    drawn by the GPU

`input-method.sh`, `restart-input.sh` and, with the real fcitx5, `fcitx.sh` are about input methods; their clients are
`crates/ri3-bar/examples/input_method_client.rs` and `text_field_client.rs`, and `entry_gtk.py`.

`restart.sh` (also xsettingsd, which has to keep its XSETTINGS selection, read with `xsettings.py`), `restart-input.sh`,
`restart-windows.sh`, `restart-outputs.sh` (monitors set with wlr-randr, and unplugged ones) and `restart-apps.sh` (foot,
xterm, xfce4-terminal, GTK on Wayland and X11, Chromium, two monitors, restarts with menus and dialogs open, while
dragging, opening a window, fullscreen) restart ri3 under `ri3-session`. `restart-windows.sh`'s app
(`crates/ri3-bar/examples/restart_client.rs`) has several windows with icons, like Chromium. run-all.sh runs it once more
as `restart-windows-old` under an older `ri3-session` if `target/e2e/old-ri3-session` is one: the developer's is from
their last login, and ri3 has to cope with it (copy `target/debug/ri3-session` there before changing the keeper).

`bar-ends.sh` kills the bar: ri3 starts it again, at most every 5 seconds and not after three ends within a minute.
`restart-bar.sh` restarts ri3 under `ri3-session` while the session is locked and the monitor is off, with
`RI3_LAYER_CONFIGURE_DELAY_MS`: ri3 gives the bar its size only after `ri3-session` stopped waiting for it, and the bar
draws meanwhile. Its pictures have to wait for that size (ri3-bar was ended for them on 2026-12-20).

`drag.sh` (drag and drop between Wayland and X11 apps) needs two outputs; its clients are
`crates/ri3-bar/examples/drag_client.rs` and, for GTK on either protocol, `drag_gtk.py`.

Scripts check themselves (`ok`/`FAIL` lines) or print what happened, which is compared with `expected/NAME`; after
an intended change, copy the new output from `target/e2e/out/NAME`. Screenshots and logs land in `target/e2e/`.

run-all.sh runs the scenarios side by side in one container, each with its own `XDG_RUNTIME_DIR`
(`/tmp/ri3-e2e/NAME`) and `XDG_STATE_HOME` (`/tmp/ri3-e2e/state/NAME`, where its agent sessions keep their Chromium
profiles). A scenario keeps its files there or in a `mktemp` directory, and ends and deletes only what is
its own: `pkill -f` and `rm /tmp/…-*` reach the others. Both made scenarios fail now and then in full runs (lock.sh
deleted move.sh's unlock file, app-shortcuts.sh ended screencast.sh's xdg-desktop-portal). Chromium runs once per
profile: one started outside an agent session gets a `--user-data-dir` of the scenario's own. A new one that finds
another with its profile gives that one its page; if that one is just closing its last window, it drops the page, or
the new one gives up (`SingletonLock: File exists`). So a scenario that starts Chromium again after closing its last
window waits until the old one has ended (`launch_chromium` in `agent_mcp4.py`).

There are three ways to draw without a monitor: `headless` uses the CPU, `headless-gpu` a GPU's render node through
the code that also drives real monitors (run the scenarios on it after changing anything about rendering), and
`one.sh NAME winit` a window on a virtual X server. `fences.sh` needs the GPU: its client
(`crates/ri3/examples/gpu_client.rs`) hands over buffers that are not finished.

`bar.sh` needs `-c /src/tests/e2e/bar.config` and the layer-shell test client from
`./dev cargo build --workspace --examples`.

What goes through xdg-desktop-portal needs a session bus, PipeWire and the portal around ri3, which `with-portal.sh`
starts: `screencast.sh` (sharing a window group), `screenshot.sh` (pictures and colors for apps), `app-shortcuts.sh` (keys apps have everywhere; under `ri3-session`, as it
restarts ri3), `app-shortcuts-chromium.sh` and `app-shortcuts-electron.sh` (the same with real apps). run-all.sh runs
`screencast.sh` with `RI3_CAST_FRAME_ON_PAUSE=1`, so that a frame goes out each time the consumer pauses the stream for
a new size, as a busy machine does now and then:

    ./dev cargo build --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/screencast.sh
    ./dev tests/e2e/with-portal.sh debug 1920x1080,1280x720 /src/tests/e2e/screenshot.sh screenshot.config
    ./dev env RI3_E2E_PROGRAM=ri3-session tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/app-shortcuts.sh app-shortcuts.config

`ipc-clients.sh` (IPC clients that stop, read slowly or ask for more than they read) needs `-c
/src/tests/e2e/ipc-clients.config`, where ri3 loses patience sooner.

`x11-frames.sh` records every frame (`RI3_HEADLESS_RECORD`) on a 3840x2160 output and looks for black where X11 windows
(xterm, and GTK 3 with `_NET_WM_SYNC_REQUEST`) grow or open; `frames.py` reads the recording. `x11-redraw.sh` counts
the frames of each change that resizes xterm: one, with what xterm drew, as its commits are held back while it draws.
`x11-sync.sh` resizes an X11 window (`x11_sync.py`) that supports `_NET_WM_SYNC_REQUEST` and answers when told: one
that missed an answer is not waited for until it answers again.
`waited-frames.sh` resizes a window that draws without pause (`drawing_client.py`) and answers late, at once or with its
next picture: while a layout waits for it, it draws at its monitor's pace and answers as soon as before.

`fullscreen.sh` is fullscreen as people use it (tabs, splits, two monitors, by the binding and by the window),
`fullscreen-video.sh` a video in Chromium (`video-page.sh` makes the page, whose title says what it sees) and
`fullscreen-state.sh` what a Wayland window is told: the `fullscreen` command leaves it tiled, only a window that asks
itself is told it is fullscreen, also after ri3 restarted under `ri3-session`.

`shadow.sh` has a window with Chromium's margin of 10 px around it (`test_client shadow`, opaque magenta there) on the
monitor right of another one: it enters only the monitor its place is on, also tiled at the edge, in the `fullscreen`
command's fullscreen and while a layout that stopped waiting for it shows its buffer from before going fullscreen, and
the frames of the other monitor (all recorded where ri3 draws with the CPU) never show it.

`outputs.sh` (monitor setup: scale, rotation, wlr-output-management) needs two outputs and its own config:

    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1920x1080,1280x720 \
        -c /src/tests/e2e/outputs.config --exec /src/tests/e2e/outputs.sh'

Scenarios that inject keys or pointer events (`lock.sh`, `idle.sh`, `input.sh`, `mouse.sh`, `menus.sh`, `tray.sh`,
`fullscreen.sh`, `fullscreen-video.sh`, `drag.sh`, `shortcuts.sh`) run ri3 as an agent session, whose socket accepts `ri3-agent`'s input actions;
real devices and agent input share one input path:

    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 -c /src/tests/e2e/mouse.config \
        --agent mouse --ipc-socket $XDG_RUNTIME_DIR/ri3/agent-mouse.sock --exec /src/tests/e2e/mouse.sh'

`move.sh` (an i3 config with the usual X11 programs, and a ri3 config around it) needs a pretended logind, which
`with-logind.sh` provides with python-dbusmock; `rofi.sh` needs rofi, `typing.sh` wtype. run-all.sh leaves out what is
not installed. `nagbar.sh` gets `nagbar-editor.sh` as `$VISUAL` and `$PAGER` and a config with an error from run-all.sh.

`agent.sh` plays the user as well as the agent: the outer ri3 runs as an agent session too, so `ri3-agent` can click and
type in it. `agent-typing.sh` types into a page in Chromium (`agent_typing.py`). `agent-input.sh` (`agent_input.py`):
the agent's input at the pace of the apps, big batches to GTK, windows that go away in a batch, Return in GTK's file
dialog, text beyond U+FFFF right after a click, settling and `wait_for_idle`. `agent-mcp4.sh` (`agent_mcp4.py`, with `editor_gtk.py` and `form_gtk.py`): the accessibility actions of a batch pinned to a
window go into its dialog, never behind it (GTK's Save As); dropdowns, states, elements that go away, scrolling into
view, only the page's elements; typed text that replaces a selection, and keys into a busy page that are never called
settled too early. `agent-mcp5.sh` (`agent_mcp5.py`, round 5, with `agent_mcp4.py`'s helpers): a pinned batch leaves
the dialogs of another window of the same app alone (`editor_gtk.py`'s second window) and takes the question of its own
Save As; a disabled option; conditions in a batch and `document: true`; emoji in a replaced selection; ten everyday
steps into a browser (`tests/perf/agent.py`'s page); key bursts that `wait_for_idle` does not forget, waits without a
step at 400 keys, and a wait for the result that confirms them; a heading at the end of a page too large to read in
full. `agent-mcp4-scaled` runs its page coordinates in a session drawn at scale 2. `agent-timers.sh` (`agent_timers.py`)
waits in every way, in its ri3 and in a session started from it, and fails if calloop complains about an event for a
timer that is gone, or if the event loop keeps turning (`turns` of `ri3-msg -t frames`) while a wait has nothing left
but an app's late answer. `session.sh` (what an agent session starts,
shares and leaves behind) runs on a session bus whose `$XDG_DATA_HOME` has services that must not be started; run-all.sh
sets both up.

`controls.sh` (the bar's sound, network, Bluetooth and session controls) runs in `with-services.sh`: a real PipeWire and
WirePlumber with pretended devices, and `services_mock.py` for NetworkManager, BlueZ, logind and tailscaled.

`tray.sh` (tray icons and their menus) also needs a private session bus, which `dbus-run-session` in front of
`target/debug/ri3` gives it. Its items are `crates/ri3-bar/examples/tray_item.rs`, plus the real nm-applet where the
image has it.

They use the test clients in `crates/ri3-bar/examples/test_client.rs` (a screen locker that unlocks through the
protocol, output power, an idle inhibitor, xdg-activation, fullscreen, wlr-screencopy) and `foreign_toplevels.rs` (the
window list), `png.py` and `pictures.py` to read screenshots and `layout.py` and `places.py` to print the tree.
