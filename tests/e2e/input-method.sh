#!/bin/sh
# Input methods (input-method-v2) and text fields (text-input-v3): committed text with characters of no keyboard layout
# in foot, GTK and Chromium, preedit, surrounding text, the popup at the text cursor, the keyboard grab, two fields in
# one client, a second input method, and the lock screen. Keys come from wtype.
M=/src/target/debug/ri3-msg
E=/src/target/e2e
P="python3 /src/tests/e2e/png.py"
C=/src/target/debug/examples
export LANG=C.UTF-8
work=$(mktemp -d /dev/shm/ri3-im.XXXXXX)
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
# What a client said since the last `heard`, all of it or the lines that match.
said() { tail -n +"$(($(cat "$work/$1.seen" 2>/dev/null || echo 0) + 1))" "$work/$1" | grep -E "${2:-.}" | tr '\n' ' ' | sed 's/ $//'; }
last() { tail -n 1 "$work/$1"; }
heard() { for f in "$@"; do wc -l <"$work/$f" >"$work/$f.seen"; done; }
keys() { $C/input_method_client keys "$@"; }
windows() { $M -t get_tree | grep -o '"name":"[^"]*-win"' | wc -l; }
focus() { $M "[title=\"^$1-win\"] focus" >/dev/null; }
box() { grim "$E/input-method.png" && $P "$E/input-method.png" box "$1"; }
# The input method: `im COMMAND`, what it says lands in $work/im.
mkfifo "$work/im.in"
im() { echo "$*" >&3; }
start_im() {
    $C/input_method_client serve <"$work/im.in" >>"$work/im" &
    exec 3>"$work/im.in"
}

foot -T foot-win sh -c "cat >$work/foot" &
check "a terminal" 1 windows
/src/tests/e2e/entry_gtk.py gtk-win >"$work/gtk" 2>/dev/null &
check "a GTK window" 2 windows
mkfifo "$work/fields.in"
$C/text_field_client fields-win <"$work/fields.in" >"$work/fields" &
exec 4>"$work/fields.in"
check "a window with two fields" 3 windows
sleep 0.5
check "without an input method nobody is asked for text" "" said fields

# An input method arrives while a text field has the focus.
start_im
check "the focused app hears of it" "1 enter 2 enter" said fields
check "it hears of the field" "activate surrounding 'field 1' 7 7 content 2 0" said im '^(activate|surr|content)'
heard im fields
im preedit 汉
im commit 汉字 ąę
im delete 2 1
check "what it says arrives" "1 preedit '汉' 1 text '汉字 ąę' 1 delete 2 1" said fields
# One field at a time: the second one waits for the first to be switched off.
heard im fields
echo "off 1" >&4; echo "on 2" >&4
check "the other field" "deactivate activate surrounding 'field 2' 7 7" said im '^(de)?activate|surr'
im commit drugie
check "gets the text now" "2 text 'drugie'" said fields
echo "off 2" >&4; echo "on 1" >&4; sleep 0.2
heard im fields

# Real apps.
focus foot
check "leaving the window ends it" "1 leave 2 leave" said fields
im commit 'zażółć 漢字 😀'; sleep 0.2
wtype -k Return
check "text in foot" "zażółć 漢字 😀" last foot
focus gtk; sleep 0.3
im commit 'Привет, 世界'
check "in GTK" "'Привет, 世界'" last gtk
heard im
im commit '!'
check "the app tells what is around the cursor" "surrounding 'Привет, 世界!' 21 21" said im '^surr'
im delete 7 0
check "and deletes it when told" "'Привет, '" last gtk
wtype -k Delete; wtype abc
check "typing works as always" "'Привет, abc'" last gtk

# The popup: below the cursor of field 1 at 100,100, which is 20 high.
focus fields; sleep 0.3
x=$($M -t get_tree | python3 -c "
import json, sys
def find(n):
    if n['name'] == 'fields-win': return n['rect']['x']
    return next((x for x in map(find, n['nodes'] + n['floating_nodes']) if x is not None), None)
print(find(json.load(sys.stdin)))")
heard im
im popup 60 40 ff00ff
check "a popup below the text cursor" "$((x + 100)),120 60x40" box ff00ff
check "it knows where the cursor is" "cursor 0,-20 2x20" said im '^cursor.*-'
heard im
echo "cursor 300 690" >&4
check "above it at the bottom" "$((x + 300)),650 60x40" box ff00ff
check "and knows" "cursor 0,40 2x20" said im '^cursor 0,'
echo "cursor 420 100" >&4
check "not off the screen at the side" "1220,120 60x40" box ff00ff
im popup 300 40 ff00ff
check "also when it grows, over another window" "980,120 300x40" box ff00ff
$M '[title="fields-win"] focus, move left' >/dev/null; sleep 0.3
echo "cursor 300 100" >&4
check "in front of the windows next to it" "726,120 300x40" box ff00ff
$M 'move right' >/dev/null
focus foot; sleep 0.2
echo "cursor 100 100" >&4
check "foot's cursor" yes sh -c "[ \"\$(grim $E/input-method.png; $P $E/input-method.png box ff00ff | cut -d, -f1)\" = 0 ] && echo yes"
$M 'workspace 2' >/dev/null
check "no popup without a text field" none box ff00ff
$M 'workspace 1' >/dev/null
im popup

# The keyboard: x becomes 漢, the rest is passed on.
focus foot; sleep 0.3
heard im
im grab; sleep 0.2
keys 30 45 +42 48 -42
check "it sees the keys" "key 30 down key 30 up key 45 down key 45 up key 42 down key 48 down key 48 up key 42 up" said im '^key'
keys 28
check "and passes them on" "a漢B" last foot
heard im
keys +125 45 -125
check "but bindings come first" yes sh -c "[ -e $XDG_RUNTIME_DIR/bound ] && echo yes"
check "so it does not see them" "key 125 down key 125 up" said im '^key (45 down|125)'
rm -f "$XDG_RUNTIME_DIR/bound"
focus gtk; sleep 0.3
keys 45
check "it keeps the keyboard in the next window" "'Привет, abc漢'" last gtk

# GTK's menu takes the keyboard meanwhile: `a` selects all there.
keys 127; sleep 0.5; keys 30; sleep 0.3; keys 48
check "a menu gets the keys" "'b'" last gtk
keys 45
check "then the input method again" "'b漢'" last gtk

# The lock screen is none of its business.
heard im fields
$C/test_client lock "$work/unlock" >"$work/lock" &
check "locked" "focus locked" said lock
keys 45 21; sleep 0.3
check "the lock screen gets the keys" "focus locked key x key y" said lock
check "the input method does not" "" said im '^(key|activate)'
touch "$work/unlock"
check "unlocked" "focus locked key x key y unlocked" said lock
sleep 0.3; keys 45
check "and has the keyboard again" "'b漢漢'" last gtk
im release; sleep 0.2
keys 45
check "until it lets go" "'b漢漢x'" last gtk

# Only one at a time.
check "a second input method is told" "unavailable" $C/input_method_client type nope
exec 3>&-; sleep 0.3
check "the way of dictation tools, in GTK" "typed" $C/input_method_client type ' słowa'
check "it arrives" "'b漢漢x słowa'" last gtk
$C/input_method_client type "$(python3 -c "print('ż' * 5000, end='')")" >/dev/null
check "also if it is long" 5000 sh -c "tail -n 1 $work/gtk | grep -o ż | wc -l"
focus foot; sleep 0.2
check "in foot" "typed" $C/input_method_client type 'ostatni wiersz'
keys 28
check "there too" "ostatni wiersz" last foot
$M 'workspace 3' >/dev/null
check "without a text field" "no text field" $C/input_method_client type nothing
$M 'workspace 1' >/dev/null

# Chromium.
cat >"$work/page.html" <<'END'
<title>page-win</title><input autofocus style="font-size:30px" oninput="document.title = 'page-win ' + this.value">
END
chromium --no-sandbox --user-data-dir="$work/chromium" --no-first-run --ozone-platform=wayland \
    --app="file://$work/page.html" >/dev/null 2>&1 &
page() { $M -t get_tree | grep -o '"name":"page-win[^"]*"' | tail -1; }
check "Chromium" '"name":"page-win"' page
sleep 1
# It does not switch the field on as it starts, only when its window gets the focus or the field is clicked.
$M 'workspace 3' >/dev/null; sleep 0.3; $M 'workspace 1' >/dev/null; sleep 0.5
$C/input_method_client type 'żółw 亀' >/dev/null
check "text in Chromium" '"name":"page-win żółw 亀"' page

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
