#!/bin/sh
# An Xwayland that stops answering must not stop ri3: the watchdog ends it, and the user is told.
M=/src/target/debug/ri3-msg
RI3=$PPID
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
windows() { $M -t get_tree | python3 -c '
import json, sys
def count(n): return (n.get("window_type") is not None) + sum(count(c) for c in n["nodes"] + n["floating_nodes"])
print(count(json.load(sys.stdin)))'; }
for title in one two three; do xterm -T $title -e sleep 100 & done
for _ in $(seq 50); do [ "$(windows)" = 3 ] && break; sleep 0.2; done
check "three X11 windows" "$(windows)" 3
xwayland=$(pgrep -x -P $RI3 Xwayland)
kill -STOP $xwayland
start=$(date +%s)
# ri3 gets stuck once the requests it sends fill the socket to Xwayland, after a varying number of commands: layouts that
# wait for windows replace each other, and only the last one is sent.
sent=0 answered=0
while [ $sent -lt 40 ] && [ "$(ps -o stat= -p $xwayland | grep -cv Z)" != 0 ]; do
    sent=$((sent + 1))
    timeout 15 $M 'fullscreen toggle; focus left' >/dev/null && answered=$((answered + 1))
done
check "ri3 answers all commands" "$answered" $sent
check "within 20 seconds" "$(( $(date +%s) - start <= 20 ))" 1
check "Xwayland is gone" "$(ps -o stat= -p $xwayland | grep -cv Z)" 0
check "the log says why" "$(grep -c 'Xwayland does not answer' /src/target/e2e/xwayland-stuck.log)" 1
for _ in $(seq 50); do [ "$(pgrep -c -x -P $RI3 ri3-nagbar)" = 1 ] && break; sleep 0.2; done
check "the user is told" "$(pgrep -c -x -P $RI3 ri3-nagbar)" 1
foot -T wayland sleep 100 &
for _ in $(seq 50); do $M -t get_tree | grep -q '"wayland"' && break; sleep 0.2; done
check "Wayland apps go on" "$($M -t get_tree | grep -c '"name":"wayland"')" 1
echo "== $fails failures"
$M exit >/dev/null
