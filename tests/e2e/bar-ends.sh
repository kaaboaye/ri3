#!/bin/sh
# A bar that ends by itself is started again (tests/e2e/bar.config): not more often than every 5 seconds, not after it
# ended three times within a minute (then the user is told), and not when it was asked to end.
M=/src/target/debug/ri3-msg
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
RI3=$PPID
# This ri3's bars: other scenarios run side by side.
bar() { pgrep -x -P $RI3 i3bar; }
bars() { pgrep -c -x -P $RI3 i3bar; }
ws_y() { $M -t get_workspaces | python3 -c 'import json, sys; print(json.load(sys.stdin)[0]["rect"]["y"])'; }
# Waits until there is a bar other than $1, at most $2 tenths of a second.
new_bar() {
    for _ in $(seq "$2"); do
        now=$(bar)
        [ -n "$now" ] && [ "$now" != "$1" ] && break
        sleep 0.1
    done
    echo "$now"
}

sleep 2
first=$(bar)
check "a bar" "$(bars)" 1
kill -KILL "$first"
second=$(new_bar "$first" 70)
check "a killed bar is started again" "$([ -n "$second" ] && [ "$second" != "$first" ] && echo yes)" yes
sleep 1
check "and takes its space" "$(ws_y)" 23

kill -ABRT "$second"
sleep 2
check "not again at once" "$(bars)" 0
third=$(new_bar "$second" 50)
check "but 5 seconds after it started" "$([ -n "$third" ] && [ "$third" != "$second" ] && echo yes)" yes

kill -KILL "$third"
sleep 6
check "the third end within a minute is the last" "$(bars)" 0
check "the user is told" "$(pgrep -c -x -P $RI3 ri3-nagbar)" 1
pkill -x -P $RI3 ri3-nagbar

$M reload >/dev/null
sleep 1.5
check "a reload starts it" "$(bars)" 1
kill -TERM "$(bar)"
sleep 6
check "a bar asked to end stays ended" "$(bars)" 0

echo "== $fails failures"
$M exit >/dev/null
