#!/bin/sh
# Runs every e2e scenario in a fresh headless ri3 and prints each script's output.
# Usage (from the repository root): ./dev tests/e2e/run-all.sh
set -u
cd /src
cargo build -q --workspace --bins --examples || exit 1
mkdir -p target/e2e
: >target/e2e/input-extra.config # included by input.config
run() { # name outputs config [ri3 options…]
    name=$1 outputs=$2 config=$3
    shift 3
    echo "===== $name"
    timeout 180 target/debug/ri3 --backend headless --headless-outputs "$outputs" -c "/src/tests/e2e/$config" \
        --exec "/src/tests/e2e/$name.sh" "$@" 2>"target/e2e/$name.log" </dev/null | grep --line-buffered -v " INFO "
}
# Scenarios that inject input run as an agent session: its socket accepts ri3-agent's input actions.
agent() { # name
    echo "--agent $1 --ipc-socket ${XDG_RUNTIME_DIR}/ri3/agent-$1.sock"
}
run smoke 1280x720 test.config
run layout 1280x720 test.config
run commands 1280x720 test.config
run agent 1920x1080 test.config
run xwayland 1280x720 test.config
run bar 1280x720 bar.config
run outputs 1920x1080,1280x720 outputs.config
run lock 1280x720 test.config $(agent lock)
run idle 1280x720 test.config $(agent idle)
run screencopy 1280x720 test.config $(agent screencopy)
run clipboard 1280x720 test.config
run input 1280x720 input.config $(agent input)
run keymap 1280x720 input.config
run mouse 1280x720 mouse.config $(agent mouse)
