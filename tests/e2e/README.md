End-to-end scripts. Each runs inside a headless ri3 session (so `I3SOCK`, `WAYLAND_DISPLAY` and `DISPLAY` point
at it):

    ./dev cargo build
    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
        -c /src/tests/e2e/test.config --exec /src/tests/e2e/commands.sh'

Screenshots land in `target/e2e/`.

`bar.sh` needs `-c /src/tests/e2e/bar.config` and the layer-shell test client from
`./dev cargo build --workspace --examples`.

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
