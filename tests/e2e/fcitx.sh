#!/bin/sh
# A real input method: fcitx5 with its Hangul engine, in foot and GTK. Needs a session bus and ri3 not to be an agent
# session; keys come from a virtual keyboard with the seat's layout.
M=/src/target/debug/ri3-msg
E=/src/target/e2e
C=/src/target/debug/examples
export LANG=C.UTF-8
work=$(mktemp -d /dev/shm/ri3-fcitx.XXXXXX)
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
last() { tail -n 1 "$work/$1"; }
keys() { $C/input_method_client keys "$@"; }
windows() { $M -t get_tree | grep -o '"name":"[^"]*-win"' | wc -l; }
shot() { grim "$E/fcitx-$1.png"; }
differ() { shot "$2"; cmp -s "$E/fcitx-$1.png" "$E/fcitx-$2.png" || echo yes; }

mkdir -p "$work/config/fcitx5"
cat >"$work/config/fcitx5/profile" <<'END'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=hangul

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=hangul
Layout=

[GroupOrder]
0=Default
END
printf '[Behavior]\nActiveByDefault=True\nShareInputState=All\nShowInputMethodInformation=False\n' >"$work/config/fcitx5/config"

foot -T foot-win sh -c "cat >$work/foot" &
check "a terminal" 1 windows
XDG_CONFIG_HOME=$work/config XDG_DATA_HOME=$work/data fcitx5 --disable=kimpanel,notificationitem >"$work/fcitx.log" 2>&1 &
# Asking fcitx5 itself would start another one.
on_bus() { dbus-send --session --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.NameHasOwner string:org.fcitx.Fcitx5; }
for _ in $(seq 150); do on_bus | grep -q true && break; sleep 0.1; done
check "fcitx5 runs with Hangul" hangul sh -c 'fcitx5-remote -o 2>/dev/null; fcitx5-remote -n 2>/dev/null'
# It answers on the bus before it holds the keyboard on Wayland (it starts the desktop portal first, slow on a busy
# machine), and keys go to foot as they are until then: a busy full run got "g나글". g and Return on a line of their own
# give ㅎ once it takes them. Not all at once: foot drops what is written at the very moment it says that its cursor
# moved.
takes() { keys 34; sleep 0.05; keys 28; sleep 0.1; [ "$(last foot)" = "ㅎ" ]; }
for _ in $(seq 50); do takes && break; done
check "fcitx5 takes the keys" "ㅎ" last foot
# gksrmf, space, Return.
for key in 34 37 31 19 50 33 57 28; do keys $key; sleep 0.05; done
check "Hangul in foot" "한글 " last foot
/src/tests/e2e/entry_gtk.py gtk-win >"$work/gtk" 2>/dev/null &
check "a GTK window" 2 windows
sleep 0.5
keys 34 37 31 19 50 33 57
check "Hangul in GTK" "'한글 '" last gtk
keys 14 14
check "keys it does not want arrive" "'한'" last gtk
# A syllable in progress, then its Chinese characters.
keys 34 37 31; sleep 0.5; shot without
keys 67
check "F9 shows candidates" yes differ without with
shot with
keys 2; sleep 0.3
check "and takes one" 2 sh -c "tail -n 1 $work/gtk | tr -d \"'\" | tr -d '\n' | wc -m"
# A menu of the app, while fcitx5 is there.
keys 127; sleep 0.5; keys 30; sleep 0.5; keys 34 37 31 57
check "after a menu it goes on" "'한 '" last gtk
$C/test_client lock "$work/unlock" >"$work/lock" &
sleep 1; keys 34
check "not on the lock screen" "focus locked key g" sh -c "tr '\n' ' ' <$work/lock | sed 's/ $//'"
touch "$work/unlock"; sleep 0.7
keys 34 37 31 57
check "and after it" "'한 한 '" last gtk
echo "== $fails failures"
[ $fails = 0 ] || tail -5 "$work/fcitx.log"
rm -rf "$work"
$M exit >/dev/null
