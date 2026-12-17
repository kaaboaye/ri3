#!/bin/sh
# Apps that want all keys (keyboard-shortcuts-inhibit, and X11's keyboard grabs): which bindings still work, who decides,
# and the ways out: Super+Escape, a binding with --inhibited, a command, the mouse, the lock screen. Runs as an agent
# session.
A="/src/target/debug/ri3-agent --session shortcuts"
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples
work=$(mktemp -d /dev/shm/ri3-shortcuts.XXXXXX)
fails=0
check() { # NAME WANTED COMMAND…: waits until the command prints that
    name=$1 want=$2
    shift 2
    for _ in $(seq 50); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $(echo "$got" | tr '\n' ' ')" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}
said() { tail -n +"$(($(cat "$work/$1.seen" 2>/dev/null || echo 0) + 1))" "$work/$1" | grep -E "${2:-.}" | tr '\n' ' ' | sed 's/ $//'; }
heard() { for f in "$@"; do wc -l <"$work/$f" >"$work/$f.seen"; done; }
windows() { $M -t get_tree | grep -o '"name":"[^"]*-win"' | wc -l; }
focused() { $M -t get_tree | python3 -c '
import json, sys
def visit(n):
    if n["focused"]: print(n["name"])
    for c in n["nodes"] + n["floating_nodes"]: visit(c)
visit(json.load(sys.stdin))'; }
# The bindings that ran since the last time, as the marks they set.
ran() { $M -t get_marks | tr -d '[]",' | grep -o . | sort | tr -d '\n'; }
key() { $A key "$@" >/dev/null; }
focus() { $M "[title=\"^$1-win\"] focus" >/dev/null; sleep 0.3; }
again() { $M unmark >/dev/null; heard "$@"; }

foot -T foot-win sh -c 'sleep 600' &
check "a window" 1 windows
$C/test_client shortcuts all-win >"$work/all" &
check "one that wants all keys" 2 windows
check "it gets them" active said all active
again all
key super+a; key super+b; key super+c
check "only a binding with --inhibited runs" b ran
check "the app gets the others" "key a key c" said all '^key [abc]'
again all
key super+Escape
check "Super+Escape gives them back to ri3" inactive said all active
key super+a; key super+c; sleep 0.2
check "bindings work" ac ran
check "the app does not see them" "" said all '^key [ac]'
again all
key super+Escape
check "once more, and the app has them" active said all active
key super+a; sleep 0.2
check "again" "" ran
again all
$M shortcuts_inhibitor disable >/dev/null
check "a command takes them" inactive said all active
again all
key super+shift+i
check "a binding with --inhibited gives them" active said all active
check "commands are for windows" '"error":"Only windows can have a shortcuts inhibitor"' sh -c "$M 'workspace 5; shortcuts_inhibitor enable; workspace 1' | grep -o '\"error\":\"[^\"]*\"'"

# Only with the focus.
again all
focus foot; key super+a; sleep 0.2
check "another window leaves ri3 its keys" a ran
$M '[title="all-win"] focus' >/dev/null; sleep 0.2
$A left_click 100 300 >/dev/null
check "a click gets the user out" foot-win focused
$C/test_client shortcuts never-win >"$work/never" &
check "a window with a rule" 3 windows
again never
key super+a; sleep 0.2
check "does not get them" a ran
check "and knows" "" said never active

# GTK's keyboard grab, on both.
/src/tests/e2e/grab_gtk.py gtk-win >"$work/gtk" 2>/dev/null &
check "a GTK window" 4 windows
check "grabs the keyboard" "grab success" said gtk
again gtk
key super+a; key super+b
check "that counts" b ran
check "it gets the key" "key a" said gtk 'key a'
GDK_BACKEND=x11 /src/tests/e2e/grab_gtk.py x11-win >"$work/x11" 2>/dev/null &
check "one on X11" 5 windows
check "grabs it as well" "grab success" said x11
sleep 0.3; again x11
key super+a; key super+b
check "that counts too" b ran
check "and gets the key" "key a" said x11 'key a'
key super+Escape; key super+a
check "until Super+Escape" ab ran
key super+Escape; again x11
focus foot; key super+a
check "or another window" a ran
focus x11; again x11
key super+2; sleep 0.3
check "a grab does not outlive the focus" x11-win focused
$M 'workspace 2' >/dev/null; sleep 0.2; key super+a; sleep 0.2
$M 'workspace 1' >/dev/null

# The lock screen, over both kinds.
for window in all x11; do
    focus $window; again
    rm -f "$work/unlock"
    $C/test_client lock "$work/unlock" >"$work/lock" &
    check "locked over $window-win" "focus locked" said lock '^(focus|locked)'
    key super+a; key x
    check "its keys are the lock screen's" "key x" said lock '^key x'
    touch "$work/unlock"; sleep 0.5
    check "no binding ran" "" ran
done

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
