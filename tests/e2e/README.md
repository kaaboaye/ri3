End-to-end scripts. Each runs inside a headless ri3 session (so `I3SOCK`, `WAYLAND_DISPLAY` and `DISPLAY` point
at it):

    ./dev cargo build
    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
        -c /src/tests/e2e/test.config --exec /src/tests/e2e/commands.sh'

Screenshots land in `target/e2e/`.

`bar.sh` needs `-c /src/tests/e2e/bar.config` and the layer-shell test client from
`./dev cargo build --workspace --examples`.

`screencast.sh` (sharing a window group through xdg-desktop-portal and PipeWire) needs a session bus, PipeWire and
the portal around ri3, which `with-portal.sh` starts:

    ./dev cargo build --workspace --bins --examples
    ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/screencast.sh

`outputs.sh` (monitor setup: scale, rotation, wlr-output-management) needs two outputs and its own config:

    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1920x1080,1280x720 \
        -c /src/tests/e2e/outputs.config --exec /src/tests/e2e/outputs.sh'
