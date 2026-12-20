#!/bin/sh
# An agent's program must not gain the host's privileged globals through a long process chain.
set -eu
agent=/src/target/debug/ri3-agent
out=/src/target/e2e
host=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY
$agent session start security-probe >/dev/null
trap '$agent session stop security-probe >/dev/null 2>&1 || :; /src/target/debug/ri3-msg -q exit >/dev/null 2>&1 || :' EXIT
for depth in 0 65; do
    file=$out/agent-origin-$depth.txt
    rm -f "$file"
    $agent --session security-probe launch \
        "python3 /src/tests/e2e/agent-origin.py '$host' $depth '$file'" >/dev/null
    tries=0
    until [ -s "$file" ]; do
        tries=$((tries + 1))
        [ "$tries" -lt 100 ] || { echo "FAIL no probe output for depth $depth"; exit 1; }
        sleep 0.1
    done
    if grep -q "interface: 'zwlr_screencopy_manager_v1'" "$file"; then
        echo "FAIL agent with $depth ancestors sees host screencopy"
        exit 1
    fi
    echo "ok   agent with $depth ancestors cannot see host screencopy"
done
