#!/bin/sh
# rofi as the window switcher and the run prompt, the way i3 configs bind them, driven with the keyboard. Runs as
# an agent session (`--agent rofi`) so keys can be injected.
A="/src/target/debug/ri3-agent --session rofi"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
focused() { $M -t get_tree | python3 -c '
import json, sys
def find(n):
    return n["name"] if n["focused"] else next(filter(None, map(find, n["nodes"] + n["floating_nodes"])), None)
print(find(json.load(sys.stdin)))'; }
foot -T one sh -c 'sleep 60' & sleep 0.7
$M 'workspace 2' >/dev/null
foot -T two sh -c 'sleep 60' & sleep 0.7
echo "before rofi: $(focused)"
rofi -show window 2>/dev/null & sleep 1.5
$A type one >/dev/null; sleep 0.5
/src/target/debug/ri3-agent user-screenshot -o $E/rofi.png >/dev/null
$A key Return >/dev/null; sleep 0.7
echo "picked one in rofi -show window: $(focused)"
rofi -show run 2>/dev/null & sleep 1.5
$A type "foot -T started-by-rofi sleep 60" >/dev/null; $A key Return >/dev/null; sleep 1.5
echo "started in rofi -show run: $(focused)"
rofi -show window 2>/dev/null & sleep 1; $A key Escape >/dev/null; sleep 0.5
$A type typed >/dev/null; sleep 0.2
echo "after Escape the keyboard is back with $(focused)"
$M exit >/dev/null
