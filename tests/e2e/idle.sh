#!/bin/sh
# Idle (ext-idle-notify-v1 with swayidle), idle inhibition by a visible window, and output power the way the
# documented swayidle line uses it (`output * power off|on`; read back through wlr-output-power-management).
# Runs as an agent session (`--agent idle`) so input can be injected.
A="/src/target/debug/ri3-agent --session idle"
T=/src/target/debug/examples/test_client
E=/src/target/e2e
rm -f $E/idle-*
M=/src/target/debug/ri3-msg
swayidle -w timeout 1 "echo idle >> $E/idle-events.txt; $M 'output * power off' >/dev/null; $T power get >> $E/idle-events.txt" \
    resume "echo resume >> $E/idle-events.txt; $M 'output * power on' >/dev/null; $T power get >> $E/idle-events.txt" &
IDLE=$!
sleep 2
echo "after 2 s without input: $(tr '\n' ' ' < $E/idle-events.txt)"
$A mouse_move 100 100 >/dev/null
sleep 0.5
echo "after moving the mouse: $(tr '\n' ' ' < $E/idle-events.txt)"
echo "power now: $($T power get)"
$A mouse_move 150 150 >/dev/null
: > $E/idle-events.txt
$T inhibit inhibitor > /dev/null &
INHIBIT=$!
sleep 0.5; $A mouse_move 200 200 >/dev/null
sleep 2
echo "with a visible inhibitor: '$(tr '\n' ' ' < $E/idle-events.txt)'"
/src/target/debug/ri3-msg 'workspace 2' >/dev/null
sleep 2
echo "inhibitor on a hidden workspace: $(tr '\n' ' ' < $E/idle-events.txt)"
kill $INHIBIT $IDLE
echo "wlopm-style client: $($T power off | tr '\n' ' ')/ $($T power on | tr '\n' ' ')"
$M 'output * power off' >/dev/null
echo "turned off by a command: $($T power get)"
$A key a >/dev/null
echo "any input turns dark monitors on, like X: $($T power get)"
/src/target/debug/ri3-msg exit >/dev/null
