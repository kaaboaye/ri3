#!/bin/sh
# The window list of launchers and taskbars (wlr-foreign-toplevel-management, ext-foreign-toplevel-list): what
# clients see of Wayland and X11 windows, hidden workspaces and the scratchpad, and focusing, closing and
# fullscreening through it (agent.sh has the list with an agent session). Then rofi as the window switcher and launcher, driven with the keyboard.
# Runs as an agent session (`--agent window-list`) so keys can be injected.
A="/src/target/debug/ri3-agent --session window-list"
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

command -v rofi >/dev/null || { echo "SKIP: rofi is not installed"; $M exit >/dev/null; exit; }
foot -T three sh -c 'sleep 60' & sleep 0.7
echo "before rofi: $(focused)"
rofi -show window 2>/dev/null & sleep 1.5
$A type one >/dev/null; sleep 0.5
/src/target/debug/ri3-agent user-screenshot -o $E/window-list-rofi.png >/dev/null
$A key Return >/dev/null; sleep 0.7
echo "picked one in rofi -show window: $(focused)"
rofi -show run 2>/dev/null & sleep 1.5
$A type "foot -T started-by-rofi sleep 60" >/dev/null; $A key Return >/dev/null; sleep 1.5
echo "started in rofi -show run: $(focused)"
rofi -show window 2>/dev/null & sleep 1; $A key Escape >/dev/null; sleep 0.5
$A type typed >/dev/null; sleep 0.2
echo "after Escape the keyboard is back with $(focused)"
$M exit >/dev/null
