#!/bin/sh
# The window list of launchers and taskbars (wlr-foreign-toplevel-management, ext-foreign-toplevel-list): what
# clients see of Wayland and X11 windows, hidden workspaces and the scratchpad, and focusing, closing and
# fullscreening through it (agent.sh has the list with an agent session). rofi.sh uses it for real.
M=/src/target/debug/ri3-msg
F=/src/target/debug/examples/foreign_toplevels
E=/src/target/e2e
focused() { $M -t get_tree | python3 -c '
import json, sys
def find(n):
    return n["name"] if n["focused"] else next(filter(None, map(find, n["nodes"] + n["floating_nodes"])), None)
print(find(json.load(sys.stdin)))'; }
show() { sleep 0.3; echo "$1:"; $F list | sed 's/^/  /'; }

foot -a editor -T one sh -c 'sleep 60' & sleep 0.7
foot -a browser -T two sh -c 'sleep 60' & sleep 0.7
# The pointer moves the focus while no taskbar listens: one that starts then sees that.
/src/target/debug/examples/protocols_client vpointer abs 250 500 >/dev/null
echo "a taskbar started after the pointer focused one sees as active: $($F list | sed -n 's/ (.*, activated.*//p')"
$M 'workspace 2' >/dev/null
xterm -T x11 -e sleep 60 & sleep 1.5
show "windows, most recently used first"

$F watch >$E/window-list-events.txt & WATCH=$!
sleep 0.3
$F activate one; sleep 0.3; echo "activated one: $(focused) has the focus"
$F fullscreen two; show "fullscreen two"
$F unfullscreen two
$F minimize two; show "two in the scratchpad"
$F activate two; sleep 0.3; echo "activated two: $(focused) has the focus"
$F close x11; sleep 0.5
$M '[title="two"] kill' >/dev/null; sleep 0.5
kill $WATCH
echo "events:"; sed 's/^/  /' $E/window-list-events.txt

$M exit >/dev/null
