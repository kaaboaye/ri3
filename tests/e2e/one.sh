#!/bin/sh
# Runs one scenario and shows its output: ./dev tests/e2e/one.sh NAME [headless|winit] [CONFIG]
# RI3_E2E_PROGRAM=ri3-session runs it the way users start ri3, with a process that keeps apps over restarts.
# winit draws with GLES in a window on a virtual X server. ri3's log goes to target/e2e/NAME.log.
cd /src || exit 1
cargo build -q --workspace --bins --examples || exit 1
XDG_RUNTIME_DIR=$(mktemp -d /tmp/ri3-one.XXXXXX)
export XDG_RUNTIME_DIR RI3_LAYOUT_TIMEOUT_MS=2000
case ${2:-headless} in
    winit)
        Xvfb :5 -screen 0 1280x800x24 >/dev/null 2>&1 &
        sleep 1
        export DISPLAY=:5
        backend="winit"
        ;;
    *) backend="${2:-headless} --headless-outputs 1280x720" ;;
esac
mkdir -p target/e2e
# shellcheck disable=SC2086
timeout 180 "target/debug/${RI3_E2E_PROGRAM:-ri3}" --backend $backend -c "/src/tests/e2e/${3:-test.config}" --exec "/src/tests/e2e/$1.sh" 2>"target/e2e/$1.log"
