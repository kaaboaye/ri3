#!/bin/sh
# Under ri3-session: a ri3 that stops answering is replaced, with the apps kept; an Xwayland that does not answer either
# is ended, and the next X11 app gets a new one.
M=/src/target/debug/ri3-msg
LOG=/src/target/e2e/hung.log
RI3=$PPID
SESSION=$(ps -o ppid= -p $RI3 | tr -d ' ')
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
has() { $M -t get_tree 2>/dev/null | grep -c "\"name\":\"$1\""; }
wait_for() { for _ in $(seq 100); do eval "$1" && return 0; sleep 0.2; done; return 1; }
foot -T kept sleep 300 &
xterm -T x11 -e sleep 300 &
wait_for '[ "$(has kept)" = 1 ] && [ "$(has x11)" = 1 ]'
check "a Wayland and an X11 window" "$(has kept)$(has x11)" 11
xwayland=$(pgrep -x -P $SESSION Xwayland)
kill -STOP $RI3 $xwayland
start=$(date +%s)
wait_for '[ -n "$(pgrep -x -P $SESSION ri3)" ] && [ "$(pgrep -x -P $SESSION ri3)" != $RI3 ]' || sleep 10
check "a new ri3 within 25 seconds" "$(pgrep -x -P $SESSION ri3 | grep -cv "^$RI3\$")" 1
check "after not less than 10" "$(( $(date +%s) - start >= 10 ))" 1
wait_for '[ "$(has kept)" = 1 ]'
check "the Wayland window is back" "$(has kept)" 1
check "ri3-session says why" "$(grep -c 'has not answered for 10 seconds' $LOG)" 1
check "and that Xwayland did not answer either" "$(grep -c 'Xwayland does not answer either' $LOG)" 1
check "the old Xwayland is gone" "$(ps -o stat= -p $xwayland | grep -cv Z)" 0
xterm -T again -e sleep 300 &
wait_for '[ "$(has again)" = 1 ]'
check "the next X11 app gets a new Xwayland" "$(has again)" 1
check "the user is told" "$(pgrep -c -x -P "$(pgrep -x -P $SESSION ri3)" ri3-nagbar)" 1
echo "== $fails failures"
$M exit >/dev/null
