#!/bin/sh
# The frames that answer a command come at once, but after the first one only with what windows told something by it
# draw in answer (crates/ri3/src/backend/tearing.rs): a window that commits again, with nothing new, at every frame
# callback keeps the pace of a monitor also right after a command, instead of getting them as fast as it can.
M=/src/target/debug/ri3-msg
LOG=/src/target/e2e/answers-spin.log
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
frames() { grep -c '^frame$' "$LOG"; }
# Frame callbacks in 0.3 s after the command, at most about 18 at 60 Hz.
after() { # command
    before=$(frames)
    [ -n "$1" ] && $M "$1" >/dev/null
    sleep 0.3
    n=$(( $(frames) - before ))
    if [ "$n" -ge 4 ] && [ "$n" -le 30 ]; then echo "about 60 Hz"; else echo "$n in 0.3 s"; fi
}

/src/target/debug/examples/test_client spin spinning >"$LOG" &
CLIENT=$!
sleep 1
check "a window that commits at every frame callback gets them at the monitor's pace" "$(after '')" "about 60 Hz"
check "also right after a command" "$(after nop)" "about 60 Hz"
check "and after a command that tells it a new size" "$(after 'layout tabbed')" "about 60 Hz"
check "and after a change back" "$(after 'layout splith')" "about 60 Hz"
kill $CLIENT

echo "== $fails failures"
$M exit >/dev/null
