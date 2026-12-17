#!/bin/sh
# Popup menus that grab the input (xdg_popup.grab), with GTK's: the keyboard goes to the menu, a click outside of
# the client closes it and does nothing else, and switching away closes it too. Runs as an agent session.
A="/src/target/debug/ri3-agent --session menus"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
fails=0
check() { # NAME WANTED COMMAND…: waits until the command prints that
    name=$1 want=$2
    shift 2
    for _ in $(seq 60); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $got" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}
# `name x,y` of the focused window, or with an argument the names of all of them.
focused() {
    $M -t get_tree | python3 -c '
import json, sys
names = []
def visit(n):
    if n["type"] == "con" and not n["nodes"]: names.append(n["name"])
    if n["focused"] and len(sys.argv) == 1: print(n["name"], "%(x)d,%(y)d" % n["rect"])
    for c in n["nodes"] + n["floating_nodes"]: visit(c)
visit(json.load(sys.stdin))
if len(sys.argv) > 1: print(", ".join(sorted(names)))' "$@"
}
pixel() { $A screenshot -o $E/menus.png >/dev/null; python3 /src/tests/e2e/png.py $E/menus.png "$1" "$2"; }
# The menu covers the terminal at 450,300.
menu() { [ "$(pixel 450 300)" = $terminal ] && echo closed || echo open; }
terminal=242424

rm -f $E/menus-typed.txt
foot -T term sh -c "cat > $E/menus-typed.txt" &
check "a terminal" "term 0,0" focused
gtk3-demo --run=menus 2>/dev/null &
check "GTK's demo" "Application Class, Menus, term" focused all
sleep 1
$M '[title="Application Class"] move container to workspace 2' >/dev/null
$M '[title="Menus"] focus, move position 300 200' >/dev/null
check "its window with menus" "Menus 300,200" focused
check "no menu yet" closed menu

# Its 133x168 window has the menu bar in the top left corner, the terminal is all around it.
$A left_click 372 245 >/dev/null
check "a click opens the menu" open menu
$A key Escape >/dev/null
check "Escape reaches it" closed menu

$A left_click 372 245 >/dev/null
check "the menu again" open menu
$A left_click 900 400 >/dev/null
check "a click outside closes it" closed menu
check "and does nothing else" "Menus 300,200" focused
$A left_click 900 400 >/dev/null
check "the next click focuses the terminal" "term 0,0" focused
$A type one >/dev/null; $A key Return >/dev/null
check "which gets the keyboard" one cat $E/menus-typed.txt

$A left_click 372 245 >/dev/null
check "the menu again" open menu
$M '[title="term"] focus' >/dev/null
check "another window getting the focus closes it" closed menu
$A type two >/dev/null; $A key Return >/dev/null
check "the keyboard is back at the terminal" two tail -n 1 $E/menus-typed.txt
echo "== $fails failures"
$M exit >/dev/null
