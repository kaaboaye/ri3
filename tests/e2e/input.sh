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
sleep 0.3
echo "AltGr+a AltGr+l typed: $(cat $E/input-typed.txt)"

tree() { $M -t get_tree | python3 -c "
import json,sys
def walk(n):
    if n['type']=='con' and not n['nodes'] and n['name'] in ('typing','activate-me','other'):
        print('%s%s%s' % (n['name'], '*' if n['focused'] else '', ' urgent' if n['urgent'] else ''), end='  ')
    for c in n['nodes']+n['floating_nodes']: walk(c)
walk(json.load(sys.stdin)); print()"; }
$M 'workspace 2' >/dev/null
$T activate activate-me >/dev/null &
FIRST=$!
sleep 0.5
$M 'workspace 1' >/dev/null
sleep 1.5
echo "activation from a hidden workspace: $(tree)"
kill $FIRST
$T activate activate-me >/dev/null &
sleep 0.5
$M '[title="typing"] focus' >/dev/null
sleep 1.5
echo "activation on the visible workspace: $(tree)"
$M exit >/dev/null
