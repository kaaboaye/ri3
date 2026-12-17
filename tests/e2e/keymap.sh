#!/bin/sh
# The user's keyboard layout (`input type:keyboard { xkb_layout pl }`) reaches agent sessions, also when a
# reload changes it: AltGr+a is ą only in the Polish layout, AltGr+q is @ only in the German one.
A="/src/target/debug/ri3-agent"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
rm -f $E/keymap-*
$A session start keymap >/dev/null
sleep 1
$A --session keymap launch "foot sh -c 'cat > $E/keymap-typed.txt'" >/dev/null
sleep 2
$A --session keymap key altgr+a >/dev/null; $A --session keymap key altgr+l >/dev/null
$A --session keymap key Return >/dev/null; sleep 0.3
echo "agent session, layout pl: $(cat $E/keymap-typed.txt)"
echo "input type:keyboard xkb_layout de" > $E/input-extra.config
$M reload >/dev/null; sleep 0.5
$A --session keymap key altgr+q >/dev/null; $A --session keymap key Return >/dev/null; sleep 0.3
echo "after a reload with layout de: $(tail -1 $E/keymap-typed.txt)"
: > $E/input-extra.config
$A session stop keymap >/dev/null
$M exit >/dev/null
