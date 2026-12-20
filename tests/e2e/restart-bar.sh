#!/bin/sh
# Under ri3-session with tests/e2e/bar.config and RI3_LAYER_CONFIGURE_DELAY_MS=1500: ri3 gives panels their first size
# a second and a half late, like a ri3 that is still busy when the apps come back after a restart. ri3 restarts while
# the session is locked and the monitor is off. ri3-session stops waiting for the bar's size after a second, and the bar
# draws meanwhile (as soon as it reaches the new ri3's IPC, then every second for i3status): it had its size from the
# previous ri3. Those pictures have to wait for the new size. Before 2026-12-20 they reached ri3 first, which ended the
# bar ("must ack the initial configure before attaching buffer"), and the desktop stayed without a bar.
M=/src/target/debug/ri3-msg
A=/src/target/debug/ri3-agent
T=/src/target/debug/examples/test_client
P="python3 /src/tests/e2e/png.py"
E=/src/target/e2e
LOG=$E/restart-bar.log
UNLOCK=/tmp/ri3-restart-bar-unlock
rm -f $E/restart-bar-*.png $UNLOCK
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# ri3-session is the parent of the ri3 this script was started by.
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
# Bars of this ri3 only: other scenarios run side by side.
bars() { pgrep -c -f -- "ri3-bar .*--socket=$I3SOCK"; }
ws_rect() { $M -t get_workspaces | python3 -c 'import json, sys; print("%(x)d,%(y)d %(width)dx%(height)d" % json.load(sys.stdin)[0]["rect"])'; }
# Where the bar's focused workspace button is (i3's default colors).
button() { $A user-screenshot -o "$E/restart-bar-$1.png" >/dev/null; $P "$E/restart-bar-$1.png" box 285577; }

sleep 3 # the bar's first size comes late too
check "one bar" "$(bars)" 1
check "it reserves its space" "$(ws_rect)" "0,23 1280x697"
check "and shows the workspaces" "$(button before)" "1,2 16x19"

$T lock $UNLOCK >$E/restart-bar-locker.txt &
LOCKER=$!
sleep 1
$T power off >/dev/null
check "locked" "$(grep -x locked $E/restart-bar-locker.txt)" locked
old=$(ri3_pid)
$M restart >/dev/null
for _ in $(seq 100); do
    new=$(ri3_pid)
    [ -n "$new" ] && [ "$new" != "$old" ] && $M -t get_version >/dev/null 2>&1 && break
    sleep 0.1
done
check "another ri3 runs" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo yes)" yes
# ri3-session waits a second for the size, which comes after one and a half; the bar draws every second.
sleep 3
check "the bar is still there" "$(bars)" 1
check "and so is the locker" "$(kill -0 $LOCKER 2>/dev/null && echo yes)" yes
check "no app was ended for what it drew" "$(grep -c 'disconnected: protocol error' $LOG)" 0

touch $UNLOCK
$T power on >/dev/null
sleep 1
check "unlocked" "$(tail -n 1 $E/restart-bar-locker.txt)" unlocked
check "the bar reserves its space" "$(ws_rect)" "0,23 1280x697"
check "and shows the workspaces" "$(button after)" "1,2 16x19"

echo "== $fails failures"
rm -f $UNLOCK
$M exit >/dev/null
