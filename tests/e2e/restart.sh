#!/bin/sh
# ri3 is restarted and killed while apps are open, Wayland and X11 ones: they keep running and find their places
# again. Runs under ri3-session.
M=/src/target/debug/ri3-msg
E=/src/target/e2e
fails=0
work=$(mktemp -d /dev/shm/ri3-restart.XXXXXX)
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# ri3-session is the parent of the ri3 this script was started by; other scenarios run theirs next to it.
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$SESSION/comm")" = ri3-session ] || SESSION=$(pgrep -o -x ri3-session)
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
shot() { /src/target/debug/ri3-agent user-screenshot -o "$E/restart-$1.png" >/dev/null; }
# The whole tree without what may change: the layout as i3 clients see it, from get_tree.
layout() { python3 -c "
import json, sys
def show(n, d=0):
    r = n['rect']
    print('  ' * d + ' '.join(str(x) for x in (n['id'], n['type'], n['name'], n['layout'], n['floating'], n['marks'],
          'focused' if n['focused'] else '', r['x'], r['y'], r['width'], r['height'])))
    for c in n['nodes'] + n['floating_nodes']: show(c, d + 1)
show(json.load(sys.stdin))"; }
tree() { $M -t get_tree | layout; }
focused() { $M -t get_tree | python3 -c "
import json, sys
def find(n):
    return n['name'] if n['focused'] else next(filter(None, map(find, n['nodes'] + n['floating_nodes'])), None)
print(find(json.load(sys.stdin)))"; }
wait_restart() { # old pid
    for _ in $(seq 100); do
        new=$(ri3_pid)
        [ -n "$new" ] && [ "$new" != "$1" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    check "another ri3 runs" "$([ -n "$new" ] && [ "$new" != "$1" ] && echo yes)" yes
    sleep 1
}
open() { # title command: a terminal window
    foot -T "$1" -o colors-dark.background="$3" sh -c "$2" &
    sleep 0.6
}
goes_on() { # description file: whether a counter counts
    cp "$2" "$2.before"; sleep 0.5 # it may be just being written
    check "$1" "$(cmp -s "$2" "$2.before" || echo yes)" yes
}
same_picture() { # description workspace file file
    $M "workspace $2" >/dev/null; sleep 0.4; shot "$4"
    check "$1" "$(cmp "$E/restart-$3.png" "$E/restart-$4.png" && echo same)" same
}
changes() { # description workspace
    $M "workspace $2" >/dev/null; sleep 0.3; shot a; sleep 0.4; shot b
    check "$1" "$(cmp -s "$E/restart-a.png" "$E/restart-b.png" || echo yes)" yes
}
count="i=0; while :; do i=\$((i + 1)); echo \$i; echo \$i >"

open counter "$count$work/counter; sleep 0.1; done" 242424
open two "sleep 100" 802020
$M 'split v; layout tabbed; mark here' >/dev/null
open three "sleep 100" 208020
$M 'workspace 4' >/dev/null
open hidden "sleep 100" 202080
open floating "sleep 100" 808020
$M 'floating enable; move position 100 100' >/dev/null
check "no X11 app, no Xwayland" "$(pgrep -c -x Xwayland -P "$SESSION")" 0
$M 'workspace 6' >/dev/null
xterm -T x11 -e sh -c "$count$work/xcounter; sleep 0.1; done" &
XTERM=$!
sleep 1.5
defunct_xwayland() { ps -o state= -o comm= --ppid "$(ri3_pid)" 2>/dev/null | grep -c '^Z.*Xwayland'; }
check "no defunct Xwayland child" "$(defunct_xwayland)" 0
# An XSETTINGS manager, which many i3 setups start for the theme and fonts of their X11 apps: it keeps its selection
# while ri3 restarts, as under i3, which never takes it (xsettingsd ends when it loses it). It started after Xwayland,
# so after each restart it was there before the new ri3 became the X11 window manager.
wm_started() { grep -c "Xwayland is ready" "$E/restart.log"; }
if command -v xsettingsd >/dev/null; then
    echo 'Net/ThemeName "ri3-restart"' >"$work/xsettingsd.conf"
    xsettingsd -c "$work/xsettingsd.conf" 2>"$E/restart-xsettingsd.log" &
    XSETTINGSD=$!
else
    echo "skip xsettingsd is not installed (./dev build-image)"
fi
xsettings() { # description [how often the window manager started before]: whether X11 apps get xsettingsd's settings
    [ -n "${XSETTINGSD:-}" ] || return 0
    # Waits until the new ri3 has become the window manager, and until xsettingsd's settings are there.
    for _ in $(seq 100); do
        [ "$(wm_started)" -gt "${2:-0}" ] && python3 /src/tests/e2e/xsettings.py | grep -q ri3-restart && break
        sleep 0.1
    done
    sleep 0.3 # what would take the selection from xsettingsd now has
    check "$1" "$(python3 /src/tests/e2e/xsettings.py | cut -d' ' -f3-); $(kill -0 "$XSETTINGSD" 2>/dev/null && echo runs)" \
        "Net/ThemeName=ri3-restart; runs"
}
xsettings "xsettingsd manages XSETTINGS"
A=/src/target/debug/ri3-agent
$A session start keep >/dev/null; sleep 1.5
$A --session keep launch "foot -T inside sh -c 'cat >$work/agent'" >/dev/null; sleep 1
$M 'workspace 4' >/dev/null; sleep 0.3; shot 1
$M 'workspace 1; mode resize' >/dev/null
weston-simple-shm >/dev/null 2>&1 &
echo copied | wl-copy
sleep 0.5
tree >"$E/restart-tree-1"
old=$(ri3_pid)

started=$(wm_started)
$M restart >/dev/null
wait_restart "$old"
xsettings "and keeps it over a restart" "$started"
tree >"$E/restart-tree-2"
check "the same tree" "$(diff "$E/restart-tree-1" "$E/restart-tree-2" && echo same)" same
check "the same binding mode" "$($M -t get_binding_state | python3 -c 'import json, sys; print(json.load(sys.stdin)["name"])')" resize
check "the clipboard is still there" "$(timeout 2 wl-paste -n 2>/dev/null; echo "exit status $?")" "copied
exit status 0"
changes "animations go on" 1
same_picture "still windows look the same" 4 1 2
goes_on "apps went on" "$work/counter"
goes_on "X11 apps went on" "$work/xcounter"
changes "X11 apps still draw" 6
check "no defunct Xwayland child after restart" "$(defunct_xwayland)" 0

check "agent sessions are known" "$($A session list | python3 -c 'import json, sys; print(*[v for s in json.load(sys.stdin)["sessions"] for v in (s["name"], s["workspace"])])')" "keep 6"
$A --session keep type hello >/dev/null; $A --session keep key Return >/dev/null; sleep 0.3
check "and their agents can go on" "$(cat "$work/agent")" hello

# Windows react: a new size, a closed window, a new one.
$M 'mode default; [title="^floating$"] kill; workspace 1' >/dev/null
open new "sleep 100" 208080
check "windows open and close" "$(tree | grep -oE ' (counter|two|three|hidden|floating|x11|new|keep \(agent\)) ' | tr -d '\n')" \
    " counter  two  three  new  hidden  x11  keep (agent) "

# The pointer moves the focus and ri3 restarts at once: that is saved without waiting (see save_focus_later).
$M 'workspace 7' >/dev/null
open west "sleep 100" 204040
open east "sleep 100" 404020
/src/target/debug/examples/protocols_client vpointer abs 250 500 >/dev/null
check "the pointer focused a window" "$(focused)" west
old=$(ri3_pid)
started=$(wm_started)
$M restart >/dev/null
wait_restart "$old"
check "which is focused after a restart right away" "$(focused)" west
xsettings "xsettingsd keeps XSETTINGS over a second restart" "$started"

# A crash right after a layout change (no delay waiting for a save timer), also when it came right after another one:
# what a command did is saved at once, not after the 100 ms between saves of what keeps changing (a drag).
$M 'mark --add before' >/dev/null
$M 'mark --add instant' >/dev/null
$M -t get_tree >"$work/tree-3"
old=$(ri3_pid)
started=$(wm_started)
kill -ABRT "$old"
layout <"$work/tree-3" >"$E/restart-tree-3"
wait_restart "$old"
xsettings "xsettingsd keeps XSETTINGS over a crash" "$started"
check "the user is told" "$(pkill -x ri3-nagbar -P "$(ri3_pid)" && echo yes)" yes
sleep 0.5 # the bar takes some space until it is closed
tree >"$E/restart-tree-4"
check "the same tree after a crash" "$(diff "$E/restart-tree-3" "$E/restart-tree-4" && echo same)" same
changes "X11 apps still draw after a crash" 6
$M 'kill' >/dev/null; sleep 0.5
check "and can be closed" "$(kill -0 $XTERM 2>/dev/null || echo closed)" closed

$A session stop keep >/dev/null
check "sessions can be stopped" "$(tree | grep -c 'keep (')$(ls "$XDG_RUNTIME_DIR/ri3" | grep -c keep)" 00

[ -n "${XSETTINGSD:-}" ] && kill "$XSETTINGSD" 2>/dev/null
echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
