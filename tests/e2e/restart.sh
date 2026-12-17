#!/bin/sh
# ri3 is restarted, replaced, and killed while apps are open: they keep running and find their places again.
# Runs under ri3-session.
M=/src/target/debug/ri3-msg
E=/src/target/e2e
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
ri3_pid() { pgrep -x ri3 -P "$PPID_SESSION"; }
# ri3-session is the parent of the ri3 this script was started by.
PPID_SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$PPID_SESSION/comm")" = ri3-session ] || PPID_SESSION=$(pgrep -o -x ri3-session)
shot() { /src/target/debug/ri3-agent user-screenshot -o "$E/restart-$1.png" >/dev/null; }
# The whole tree without what may change: the layout as i3 clients see it.
tree() { $M -t get_tree | python3 -c "
import json, sys
def show(n, d=0):
    w = n.get('window_properties') or {}
    r = n['rect']
    print('  ' * d + ' '.join(str(x) for x in (n['id'], n['type'], n['name'], n['layout'], n['floating'], n['marks'],
          'focused' if n['focused'] else '', r['x'], r['y'], r['width'], r['height'])))
    for c in n['nodes'] + n['floating_nodes']: show(c, d + 1)
show(json.load(sys.stdin))"; }
wait_restart() { # old pid
    for _ in $(seq 100); do
        new=$(ri3_pid)
        [ -n "$new" ] && [ "$new" != "$1" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    sleep 0.5
}

foot -T counter sh -c "i=0; while :; do i=\$((i + 1)); echo \$i >$E/restart-counter; sleep 0.1; done" &
COUNTER=$!
sleep 1
foot -T two sh -c "cat >$E/restart-typed" &
sleep 0.7
$M 'split v; layout tabbed; mark here' >/dev/null
foot -T three -o colors-dark.background=22aa22 sh -c 'sleep 100' &
sleep 0.7
$M 'workspace 4' >/dev/null
foot -T hidden sh -c 'sleep 100' &
sleep 0.7
foot -T floating sh -c 'sleep 100' &
sleep 0.7
$M 'floating enable; move position 100 100; workspace 1; mode resize' >/dev/null
weston-simple-shm >/dev/null 2>&1 & # draws whenever it may
echo copied | wl-copy
sleep 0.5
tree >"$E/restart-tree-1"
$M 'workspace 4' >/dev/null; sleep 0.5; shot 1 # without the animation
$M 'workspace 1' >/dev/null
old=$(ri3_pid)

$M restart >/dev/null
wait_restart "$old"
check "another ri3 runs" "$([ -n "$(ri3_pid)" ] && [ "$(ri3_pid)" != "$old" ] && echo yes)" yes
tree >"$E/restart-tree-2"
check "the same tree" "$(diff "$E/restart-tree-1" "$E/restart-tree-2" && echo same)" same
$M 'workspace 4' >/dev/null; sleep 0.5; shot 2; $M 'workspace 1' >/dev/null; sleep 0.3
check "the same picture" "$(cmp "$E/restart-1.png" "$E/restart-2.png" && echo same)" same
shot 3; sleep 0.1; shot 4
check "animations go on" "$(cmp -s "$E/restart-3.png" "$E/restart-4.png" || echo yes)" yes
check "the same binding mode" "$($M -t get_binding_state | python3 -c 'import json, sys; print(json.load(sys.stdin)["name"])')" resize
a=$(cat "$E/restart-counter"); sleep 0.5; b=$(cat "$E/restart-counter")
check "apps went on" "$([ "$b" -gt "$a" ] && echo yes)" yes
check "the clipboard is still there" "$(timeout 2 wl-paste 2>/dev/null)" copied

# Windows react: a new size, a closed window, a new one.
$M 'mode default; layout splitv; workspace 4; [title="^floating$"] kill; workspace 1' >/dev/null
foot -T new sh -c 'sleep 100' &
sleep 1
check "windows open and close" "$(tree | grep -oE ' (counter|two|three|hidden|floating|new) ' | tr -d ' \n')" countertwothreenewhidden

# A crash.
sleep 1
tree >"$E/restart-tree-3"
old=$(ri3_pid)
kill -ABRT "$old"
wait_restart "$old"
check "ri3 runs again after a crash" "$([ -n "$(ri3_pid)" ] && [ "$(ri3_pid)" != "$old" ] && echo yes)" yes
tree >"$E/restart-tree-4"
check "the same tree after a crash" "$(diff "$E/restart-tree-3" "$E/restart-tree-4" && echo same)" same
check "the app did not notice" "$(kill -0 $COUNTER && echo running)" running

echo "== $fails failures"
$M exit >/dev/null
