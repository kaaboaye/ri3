#!/bin/sh
# Under ri3-session: ri3 crashes right after it started its bar. The next one takes the bar over instead of starting
# a second one, and starts it again when it is killed.
M=/src/target/debug/ri3-msg
RI3=$PPID
SESSION=$(ps -o ppid= -p $RI3 | tr -d ' ')
# ri3 starts this script before it tells ri3-session that it is ready (right before its event loop runs, which answers
# IPC), and ri3-session ends the session when ri3 ends before that: it did not start. On a busy machine the kill came
# that early now and then, and there was no next ri3.
for _ in $(seq 100); do $M -t get_version >/dev/null 2>&1 && break; sleep 0.05; done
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
# The bar it took over is not its child, and is started again too when it is killed.
old=$(pgrep -f -- "ri3-bar .*--socket=$I3SOCK")
kill -KILL "$old"
for _ in $(seq 70); do new=$(pgrep -f -- "ri3-bar .*--socket=$I3SOCK"); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.1; done
check "a bar taken over is started again when it is killed" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo yes)" yes
echo "== $fails failures"
$M exit >/dev/null
