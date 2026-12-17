End-to-end scripts. Each runs inside a headless ri3 session (so `I3SOCK`, `WAYLAND_DISPLAY` and `DISPLAY` point
at it):

    ./dev cargo build
    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
        -c /src/tests/e2e/test.config --exec /src/tests/e2e/commands.sh'

`./dev tests/e2e/run-all.sh` runs all of them side by side (under a minute) and ends with a summary. Scripts check
themselves (`ok`/`FAIL` lines) or print what happened, which is compared with `expected/NAME`; after an intended
change, copy the new output from `target/e2e/out/NAME`.

Screenshots and logs land in `target/e2e/`.

`bar.sh` needs `-c /src/tests/e2e/bar.config` and the layer-shell test client from
`./dev cargo build --workspace --examples`.

`screencast.sh` (sharing a window group through xdg-desktop-portal and PipeWire) needs a session bus, PipeWire and
the portal around ri3, which `with-portal.sh` starts:

    ./dev cargo build --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/screencast.sh

`outputs.sh` (monitor setup: scale, rotation, wlr-output-management) needs two outputs and its own config:

    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1920x1080,1280x720 \
        -c /src/tests/e2e/outputs.config --exec /src/tests/e2e/outputs.sh'

Scenarios that inject keys or pointer events (`lock.sh`, `idle.sh`, `input.sh`, `mouse.sh`) run ri3 as an agent
session, whose socket accepts `ri3-agent`'s input actions; real devices and agent input share one input path:

    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 -c /src/tests/e2e/mouse.config \
        --agent mouse --ipc-socket $XDG_RUNTIME_DIR/ri3/agent-mouse.sock --exec /src/tests/e2e/mouse.sh'

They use the test clients in `crates/ri3-bar/examples/test_client.rs` (a screen locker that unlocks through the
protocol, output power, an idle inhibitor, xdg-activation, wlr-screencopy), `png.py` to read screenshots and
`layout.py` to print the tree. `./dev tests/e2e/run-all.sh` runs everything.
