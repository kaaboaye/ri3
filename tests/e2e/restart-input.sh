#!/bin/sh
# What input methods, text fields and apps that want all keys make of a restart of ri3: they go on, with nothing left
# over from before. Runs under ri3-session.
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples
export LANG=C.UTF-8
work=$(mktemp -d /dev/shm/ri3-restart-input.XXXXXX)
fails=0
check() { # NAME WANTED COMMAND…: waits until the command prints that
    name=$1 want=$2
    shift 2
    for _ in $(seq 60); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $(echo "$got" | tr '\n' ' ')" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    fails=$((fails + 1))
}
said() { tail -n +"$(($(cat "$work/$1.seen" 2>/dev/null || echo 0) + 1))" "$work/$1" | grep -E "${2:-.}" | tr '\n' ' ' | sed 's/ $//'; }
last() { tail -n 1 "$work/$1"; }
heard() { for f in "$@"; do wc -l <"$work/$f" >"$work/$f.seen"; done; }
keys() { $C/input_method_client keys "$@"; }
windows() { $M -t get_tree 2>/dev/null | grep -o '"name":"[^"]*-win"' | wc -l; }
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
[ "$(cat "/proc/$SESSION/comm")" = ri3-session ] || SESSION=$(pgrep -o -x ri3-session)
restart() {
    old=$(pgrep -x ri3 -P "$SESSION")
    "$@"
    for _ in $(seq 100); do
        new=$(pgrep -x ri3 -P "$SESSION")
        [ -n "$new" ] && [ "$new" != "$old" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    sleep 1
}

mkfifo "$work/im.in" "$work/fields.in"
/src/tests/e2e/entry_gtk.py gtk-win >"$work/gtk" 2>/dev/null &
check "a GTK window" 1 windows
$C/text_field_client fields-win <"$work/fields.in" >"$work/fields" &
exec 4>"$work/fields.in"
$C/input_method_client serve <"$work/im.in" >"$work/im" &
exec 3>"$work/im.in"
check "a window with two fields" 2 windows
check "has the input method" "1 enter 2 enter" said fields
echo grab >&3; sleep 0.3
echo "commit przed" >&3
check "which writes" "1 text 'przed'" said fields text
heard im fields

restart $M restart >/dev/null
check "after a restart the fields start over" "1 leave 1 enter" said fields '^1'
check "both" "2 leave 2 enter" said fields '^2'
check "and so does the input method" "deactivate activate surrounding 'field 1' 7 7" said im '^(de)?activate|^surr'
heard im fields
echo "commit po" >&3
check "it writes, and both count the same" "1 text 'po'" said fields
keys 45 30
check "it still has the keyboard" "1 text 'po' 1 text '漢'" said fields
check "and sees keys" "key 45 down key 45 up key 30 down key 30 up" said im '^key'
$M '[title="gtk-win"] focus' >/dev/null; sleep 0.4
# One by one: GTK handles text at once but keys a little later.
for key in 30 45 48; do keys $key; sleep 0.1; done
check "in GTK too" "'a漢b'" last gtk

sleep 0.7 # ri3 saves where the focus is a moment later
restart kill -ABRT "$(pgrep -x ri3 -P "$SESSION")"
pkill -x ri3-nagbar -P "$(pgrep -x ri3 -P "$SESSION")"; sleep 0.3
keys 45
check "also after a crash" "'a漢b漢'" last gtk
exec 3>&-; sleep 0.3
check "another input method can follow" typed $C/input_method_client type ' koniec'
check "and write" "'a漢b漢 koniec'" last gtk

# Who wants all keys asks the next ri3 as well, and what the user decided about it stays. Keys: Super+x sets a mark.
$C/test_client shortcuts all-win >"$work/all" &
$C/test_client shortcuts not-win >"$work/not" &
GDK_BACKEND=x11 /src/tests/e2e/grab_gtk.py x11-win >"$work/x11" 2>/dev/null &
check "windows that want all keys" 5 windows
check "both get them" "active active" sh -c "cat $work/all $work/not | grep active | tr '\n' ' ' | sed 's/ $//'"
$M '[title="not-win"] shortcuts_inhibitor disable, [title="all-win"] focus' >/dev/null
$M '[title="all-win"] focus' >/dev/null
check "one is not allowed to" "active inactive" said not active
heard all not; sleep 0.7
restart $M restart >/dev/null
check "after a restart one asks again" "inactive active" said all active
check "the other one still does not get them" "" said not active
bound="$XDG_RUNTIME_DIR/bound"; rm -f "$bound"
keys +125 45 -125; sleep 0.3
check "its keys are its own" "no" sh -c "[ -e $bound ] && echo yes || echo no"
$M '[title="not-win"] focus' >/dev/null; sleep 0.3
keys +125 45 -125
check "the others' are ri3's" "yes" sh -c "[ -e $bound ] && echo yes || echo no"
rm -f "$bound"
# It grabs the keyboard 100 ms after it got the focus, later on a busy machine: the keys go after it said so.
grabs=$(grep -c 'grab success' "$work/x11")
$M '[title="x11-win"] focus' >/dev/null
for _ in $(seq 50); do [ "$(grep -c 'grab success' "$work/x11")" -gt "$grabs" ] && break; sleep 0.1; done
sleep 0.1
keys +125 45 -125; sleep 0.3
check "an X11 app's keyboard grab counts as well" "no" sh -c "[ -e $bound ] && echo yes || echo no"

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
