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
