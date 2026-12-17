#!/bin/sh
# What input methods and text fields make of a restart of ri3: both go on, with nothing left over from before. Runs
# under ri3-session.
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

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
