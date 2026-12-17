#!/bin/sh
# Under ri3-session: ri3 crashes right after it started its bar. The next one takes the bar over instead of starting
# a second one.
M=/src/target/debug/ri3-msg
RI3=$PPID
SESSION=$(ps -o ppid= -p $RI3 | tr -d ' ')
kill -9 $RI3
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
for _ in $(seq 50); do new=$(pgrep -x -P $SESSION ri3); [ -n "$new" ] && [ "$new" != $RI3 ] && break; sleep 0.2; done
sleep 2
check "the next ri3 runs" "$($M -t get_version >/dev/null && echo yes)" yes
# Bars of this ri3 only: other scenarios run side by side.
check "one bar" "$(pgrep -c -f -- "ri3-bar .*--socket=$I3SOCK")" 1
echo "== $fails failures"
$M exit >/dev/null
