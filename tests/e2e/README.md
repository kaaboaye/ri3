End-to-end scripts. Each runs inside a headless ri3 session (so `I3SOCK`, `WAYLAND_DISPLAY` and `DISPLAY` point
at it):

    ./dev cargo build
    ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
        -c /src/tests/e2e/test.config --exec /src/tests/e2e/commands.sh'

Screenshots land in `target/e2e/`.
