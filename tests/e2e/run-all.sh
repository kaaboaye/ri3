#!/bin/sh
# Runs every e2e scenario in a fresh headless ri3 and prints each script's output.
# Usage (from the repository root): ./dev tests/e2e/run-all.sh
set -u
cd /src
cargo build -q --workspace --bins --examples || exit 1
mkdir -p target/e2e
run() { # name outputs config
    echo "===== $1"
    timeout 180 target/debug/ri3 --backend headless --headless-outputs "$2" -c "/src/tests/e2e/$3" \
        --exec "/src/tests/e2e/$1.sh" 2>"target/e2e/$1.log" </dev/null | grep --line-buffered -v " INFO "
}
run smoke 1280x720 test.config
run layout 1280x720 test.config
run commands 1280x720 test.config
run agent 1920x1080 test.config
run xwayland 1280x720 test.config
run bar 1280x720 bar.config
run outputs 1920x1080,1280x720 outputs.config
echo "===== screencast"
timeout 180 tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/screencast.sh
