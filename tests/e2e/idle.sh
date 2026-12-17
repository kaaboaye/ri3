#!/bin/sh
# Idle (ext-idle-notify-v1 with swayidle), idle inhibition by a visible window, and output power
# (wlr-output-power-management) the way the documented swayidle line uses it. Runs as an agent session
# (`--agent idle`) so input can be injected.
A="/src/target/debug/ri3-agent --session idle"
T=/src/target/debug/examples/test_client
E=/src/target/e2e
rm -f $E/idle-*
swayidle -w timeout 1 "echo idle >> $E/idle-events.txt; $T power off >> $E/idle-events.txt" \
    resume "echo resume >> $E/idle-events.txt; $T power on >> $E/idle-events.txt" &
IDLE=$!
sleep 2
echo "after 2 s without input: $(tr '\n' ' ' < $E/idle-events.txt)"
$A mouse_move 100 100 >/dev/null
sleep 0.5
echo "after moving the mouse: $(tr '\n' ' ' < $E/idle-events.txt)"
echo "power now: $($T power get)"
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
/src/target/debug/ri3-msg exit >/dev/null
