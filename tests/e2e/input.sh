#!/bin/sh
# Keyboard layout from `input type:keyboard { xkb_layout pl }` (AltGr+a types ą only with the Polish layout),
# and xdg-activation with focus_on_window_activation smart (focus on a visible workspace, urgent otherwise).
# Runs as an agent session (`--agent input`) so keys can be injected.
A="/src/target/debug/ri3-agent --session input"
M=/src/target/debug/ri3-msg
T=/src/target/debug/examples/test_client
E=/src/target/e2e
rm -f $E/input-typed.txt
foot -T typing sh -c "cat > $E/input-typed.txt" &
sleep 1.5
$A key altgr+a >/dev/null; $A key altgr+l >/dev/null; $A key Return >/dev/null
# Waits until COMMAND succeeds, at most 5 s: the apps act on their own time (on a busy machine after fixed pauses).
until_ok() { i=0; while ! eval "$1" >/dev/null 2>&1 && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done; }
until_ok "[ -s $E/input-typed.txt ]"
echo "AltGr+a AltGr+l typed: $(cat $E/input-typed.txt)"

tree() { $M -t get_tree | python3 -c "
import json,sys
def walk(n):
    if n['type']=='con' and not n['nodes'] and n['name'] in ('typing','activate-me','other'):
        print('%s%s%s' % (n['name'], '*' if n['focused'] else '', ' urgent' if n['urgent'] else ''), end='  ')
    for c in n['nodes']+n['floating_nodes']: walk(c)
walk(json.load(sys.stdin)); print()"; }
$M 'workspace 2' >/dev/null
# The client asks to be activated a second after it started.
$T activate activate-me >/dev/null &
FIRST=$!
until_ok "tree | grep -q activate-me"
$M 'workspace 1' >/dev/null
until_ok "tree | grep -q 'activate-me urgent'"
echo "activation from a hidden workspace: $(tree)"
kill $FIRST
until_ok "! tree | grep -q activate-me"
$T activate activate-me >/dev/null &
until_ok "tree | grep -q activate-me"
$M '[title="typing"] focus' >/dev/null
until_ok "tree | grep -q 'activate-me\*'"
echo "activation on the visible workspace: $(tree)"
$M exit >/dev/null
