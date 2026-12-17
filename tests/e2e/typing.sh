#!/bin/sh
# Programs that type (zwp_virtual_keyboard_v1): text with characters of no layout through wtype, pasting like
# dictation tools do, and key bindings.
M=/src/target/debug/ri3-msg
E=/src/target/e2e
export LANG=C.UTF-8
wait_for() { i=0; while [ $i -lt 50 ]; do eval "$1" && return 0; sleep 0.1; i=$((i + 1)); done; echo "FAIL: waited in vain for: $1"; }
windows() { $M -t get_tree | grep -o '"class":"[^"]*"' | wc -l; }
rm -f $E/typing.txt

foot sh -c "cat > $E/typing.txt" & wait_for '[ "$(windows)" = 1 ]'; sleep 0.5
wtype 'Zażółć gęślą jaźń, 10 €!'; wtype -k Return
wl-copy 'pasted text'; wtype -M ctrl -M shift v -m shift -m ctrl -k Return
wtype 'after that'; wtype -k Return
sleep 0.3; echo "into foot: $(tr '\n' '|' <$E/typing.txt)"

wtype -M logo -k Return -m logo
wait_for '[ "$(windows)" = 2 ]' && echo "Super+Return opened a terminal"
wtype -M logo -M shift -k q -m shift -m logo
wait_for '[ "$(windows)" = 1 ]' && echo "Super+Shift+q closed it"

$M exit >/dev/null
