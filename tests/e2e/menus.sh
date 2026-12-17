#!/bin/sh
# Popup menus that grab the input (xdg_popup.grab), with GTK's: the keyboard goes to the menu, a click outside of
# the client closes it and does nothing else, and switching away closes it too. Runs as an agent session.
A="/src/target/debug/ri3-agent --session menus"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
fails=0
check() {
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
focused() {
    $M -t get_tree | python3 -c '
import json, sys
def visit(n):
    if n["focused"]: print(n["name"])
    for c in n["nodes"] + n["floating_nodes"]: visit(c)
visit(json.load(sys.stdin))'
}
# The color at X Y, to see whether a menu covers the terminal there.
pixel() { $A screenshot -o $E/menus.png >/dev/null; python3 /src/tests/e2e/png.py $E/menus.png "$1" "$2"; }

rm -f $E/menus-typed.txt
foot -T term sh -c "cat > $E/menus-typed.txt" &
sleep 1
gtk3-demo --run=menus 2>/dev/null &
for _ in $(seq 50); do [ "$(focused)" = Menus ] && break; sleep 0.2; done
# The menu bar of the 133x168 window is in its top left corner; the terminal is behind its right side.
$M '[title="Application Class"] move container to workspace 2; [title="Menus"] focus' >/dev/null; sleep 0.5
$M '[title="Menus"] move position 300 200' >/dev/null; sleep 0.5
background=$(pixel 450 300)
$A left_click 372 245 >/dev/null; sleep 0.7
menu=$(pixel 450 300)
check "a click opens the menu" "$([ "$menu" != "$background" ] && echo open)" open
$A key Escape >/dev/null; sleep 0.5
check "Escape reaches it" "$(pixel 450 300)" "$background"

$A left_click 372 245 >/dev/null; sleep 0.7
$A left_click 900 400 >/dev/null; sleep 0.5
check "a click outside closes it" "$(pixel 450 300)" "$background"
check "and does nothing else" "$(focused)" Menus
$A left_click 900 400 >/dev/null; sleep 0.3
check "the next click focuses the terminal" "$(focused)" term
$A type one >/dev/null; $A key Return >/dev/null

$A left_click 372 245 >/dev/null; sleep 0.7
$M '[title="term"] focus' >/dev/null; sleep 0.5
check "another window getting the focus closes it" "$(pixel 450 300)" "$background"
$A type two >/dev/null; $A key Return >/dev/null; sleep 0.5
check "the keyboard is back at the terminal" "$(tr '\n' ' ' <$E/menus-typed.txt)" "one two "
echo "== $fails failures"
$M exit >/dev/null
