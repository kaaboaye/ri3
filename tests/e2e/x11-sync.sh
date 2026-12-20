#!/bin/sh
# An X11 app that supports _NET_WM_SYNC_REQUEST is shown at a new size once it said it has drawn it, at most half a
# second later. One that does not say so in time is not waited for any more, like a slow Wayland window: it would stay
# at its old size for half a second at every resize. Once it answers again (late, or a later request), it is waited
# for again.
M=/src/target/debug/ri3-msg
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
windows() {
    $M -t get_tree | python3 -c '
import json, sys
def count(n):
    own = n.get("window") or n.get("app_id")
    return bool(own) + sum(map(count, n["nodes"] + n["floating_nodes"]))
print(count(json.load(sys.stdin)))'
}
wait_windows() { # count
    i=0
    while [ "$(windows)" != "$1" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
    check "$1 windows" "$(windows)" "$1"
}
# Runs a resize and says how long the X11 window took to be shown at its new size, in ms after the command.
resize() { # command
    $M "$1" >/dev/null
    sleep 1.2
    $M -t timings | python3 -c '
import json, sys
change = [c for c in json.load(sys.stdin) if c["cause"] == sys.argv[1]][-1]
drew = [w["drew"] for w in change.get("windows", []) if w["window"].startswith("X11sync#")]
print(drew[0] if drew else "not asked")' "$1"
}
at_most() { python3 -c 'import sys; t = sys.argv[1]; print("yes" if t[0].isdigit() and float(t) <= float(sys.argv[2]) else t)' "$@"; }
at_least() { python3 -c 'import sys; t = sys.argv[1]; print("yes" if t[0].isdigit() and float(t) >= float(sys.argv[2]) else t)' "$@"; }

work=$(mktemp -d)
mkfifo "$work/cmd"
foot -T left sh -c 'exec sleep 60' &
wait_windows 1
python3 /src/tests/e2e/x11_sync.py sync never <"$work/cmd" >"$work/out" &
exec 3>"$work/cmd"
wait_windows 2
sleep 0.5

took=$(resize 'resize set width 60 ppt')
check "a window that does not answer is waited for until its first answer is late ($took ms)" "$(at_least "$took" 450)" yes
took=$(resize 'resize set width 40 ppt')
check "then it is not waited for ($took ms)" "$(at_most "$took" 300)" yes
took=$(resize 'resize set width 55 ppt')
check "also the next time ($took ms)" "$(at_most "$took" 300)" yes
check "but it is still asked" "$(grep -c '^request' "$work/out")" 3

echo answer >&3
echo "delay 200" >&3
sleep 0.3
took=$(resize 'resize set width 45 ppt')
check "once it answers again, it is waited for again ($took ms)" "$(at_least "$took" 150)" yes
took=$(resize 'resize set width 50 ppt')
check "every time it answers in time ($took ms)" "$(at_least "$took" 150)" yes

echo "== $fails failures"
exec 3>&-
rm -rf "$work"
$M exit >/dev/null
