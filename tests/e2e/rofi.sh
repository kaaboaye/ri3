#!/bin/sh
# rofi as the window switcher and the run prompt, the way i3 configs bind them, driven with the keyboard. Runs as
# an agent session (`--agent rofi`) so keys can be injected.
A="/src/target/debug/ri3-agent --session rofi"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
wait_for() { i=0; while [ $i -lt 50 ]; do eval "$1" && return 0; sleep 0.1; i=$((i + 1)); done; echo "FAIL: waited in vain for: $1"; }
# What the screen shows, as a fingerprint: rofi is up once it changes.
screen() { /src/target/debug/ri3-agent user-screenshot -o $E/rofi-now.png >/dev/null && md5sum <$E/rofi-now.png; }
# Starts rofi with these arguments and waits until it is on the screen; a busy machine needs more than a second.
rofi_up() { before=$(screen); rofi "$@" 2>/dev/null & wait_for '[ "$(screen)" != "$before" ]'; sleep 0.3; }
focused() { $M -t get_tree | python3 -c '
import json, sys
def find(n):
    return n["name"] if n["focused"] else next(filter(None, map(find, n["nodes"] + n["floating_nodes"])), None)
print(find(json.load(sys.stdin)))'; }
foot -T one sh -c 'sleep 60' & sleep 0.7
$M 'workspace 2' >/dev/null
foot -T two sh -c 'sleep 60' & sleep 0.7
echo "before rofi: $(focused)"
rofi_up -show window
$A type one >/dev/null; sleep 0.5
/src/target/debug/ri3-agent user-screenshot -o $E/rofi.png >/dev/null
$A key Return >/dev/null; wait_for '[ "$(focused)" = one ]'
echo "picked one in rofi -show window: $(focused)"
rofi_up -show run
$A type "foot -T started-by-rofi sleep 60" >/dev/null; $A key Return >/dev/null
wait_for '[ "$(focused)" = started-by-rofi ]'
echo "started in rofi -show run: $(focused)"
rofi_up -show window; $A key Escape >/dev/null; sleep 0.5
$A type typed >/dev/null; sleep 0.2
echo "after Escape the keyboard is back with $(focused)"
$M exit >/dev/null
