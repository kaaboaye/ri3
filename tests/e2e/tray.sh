#!/bin/sh
# The bar's tray with small fake items (crates/ri3-bar/examples/tray_item.rs): icons, their changes, clicks, the
# menu with pointer and keyboard, fractional scale, items that go away, a reload. Runs as an agent session with a
# private session bus (see run-all.sh). Screenshots: target/e2e/tray-*.png.
A="/src/target/debug/ri3-agent --session tray"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
ITEM=/src/target/debug/examples/tray_item
D=$E/tray
RI3=$PPID
fails=0
# Waits until a command prints what it should (icons and menus come from other processes, on a busy machine
# after a while).
check() { # NAME WANTED COMMAND…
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
shot() { $A screenshot -o "$E/tray-$1.png" >/dev/null; }
pixel() { shot now; python3 /src/tests/e2e/png.py $E/tray-now.png "$1" "$2"; }
# The colors of the last two icons: 19 px icons 2 px apart on a 23 px bar, from 1238 and 1259. Near their top,
# where neither an overlay nor the text of the status line is.
icons() {
    shot now
    echo "$(python3 /src/tests/e2e/png.py $E/tray-now.png 1242 701)" \
        "$(python3 /src/tests/e2e/png.py $E/tray-now.png 1263 701)"
}
# The last lines of an item's log.
last() { tail -n "${2:-1}" "$D/$1.log" | tr '\n' ' ' | sed 's/ $//'; }
tell() { echo "$2" >"$D/$1.in"; }
item() { # NAME COLOR
    mkfifo "$D/$1.in"
    # Open for reading and writing, so that it does not end with the first writer.
    $ITEM "$1" "$2" <>"$D/$1.in" >"$D/$1.log" &
    echo $! >"$D/$1.pid"
}
# The menu is 216 px high above the bar at the right edge: entries every 25 px from 482, separators 7 px. What is
# at its top left corner tells whether it is there and whether the first entry is selected.
corner() { pixel 1170 483; }
open_menu() {
    $A right_click 1268 708 >/dev/null
    check "menu" "$background" corner
}

rm -rf $D; mkdir -p $D
gdbus wait --session --timeout 20 org.kde.StatusNotifierWatcher
foot -T term sh -c "cat > $D/typed.txt" 2>/dev/null &
terminal=242424 background=000000
check "a terminal" $terminal pixel 640 400

echo "== icons"
item two ff0000
check "an item's icon is at the right end" "$background ff0000" icons
item One 00ff00
check "items are sorted by name" "00ff00 ff0000" icons
shot icons
tell two "icon 0000ff"
check "a new icon" "00ff00 0000ff" icons
tell two "overlay ffff00"
check "an overlay icon in the corner" ffff00 pixel 1274 714
check "and the icon around it" "00ff00 0000ff" icons
tell two "attention ff00ff"; tell two "status NeedsAttention"
check "the attention icon" "00ff00 ff00ff" icons
tell two "status Passive"
check "a passive item is hidden" "$background 00ff00" icons
tell two "status Active"
mkdir -p $D/icons
echo '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><path d="M0 0h8v8h-8z" fill="#00ffff"/></svg>' >$D/icons/own.svg
tell two "name own $D/icons"
check "an icon by name from IconThemePath" "00ff00 00ffff" icons
tell two "icon ff0000"
check "a pixmap again" "00ff00 ff0000" icons

echo "== clicks"
$A left_click 1268 708 >/dev/null
check "left click" "activate 1268,708" last two
$A middle_click 1247 708 >/dev/null
check "middle click on the other one" "secondary-activate 1247,708" last One
$A scroll 1268 708 down 1 >/dev/null
check "scroll down" "scroll 1 vertical" last two
$A scroll 1268 708 up 2 >/dev/null
check "scroll up twice" "scroll -1 vertical scroll -1 vertical" last two 2

echo "== menu"
$A right_click 1268 708 >/dev/null
check "the menu opens" "$background" corner
check "the application knows" "opened 0" last two
$A mouse_move 1200 494 >/dev/null
check "the entry under the pointer is selected" 285577 corner
shot menu
$A left_click 1200 494 >/dev/null
check "choosing it" "clicked 1 closed 0" last two 2
check "closes the menu" "$terminal" corner

open_menu
$A left_click 1200 601 >/dev/null; sleep 0.3
check "a disabled entry cannot be chosen" "opened 0" last two
tell two "label A much longer label"
check "the open menu follows the application" "$background" pixel 1090 490
shot updated
$A left_click 400 300 >/dev/null
check "a click outside closes it" "$terminal" pixel 1090 490
check "and the application knows" "closed 0" last two
tell two "label _Open"

open_menu
$A key Down >/dev/null; $A key Down >/dev/null; $A key Return >/dev/null
check "keyboard: down skips the separator" "clicked 3 closed 0" last two 2
check "menu closed" "$terminal" corner
open_menu
$A key Up >/dev/null; $A key Right >/dev/null
# It is 90 px wide, left of the menu: its first entry is selected.
check "keyboard: a submenu filled when it is opened" 285577 pixel 1130 675
shot submenu
$A key Return >/dev/null
check "keyboard: its entry" "opened 11 clicked 12 closed 0" last two 3
check "menu closed" "$terminal" corner
open_menu
$A mouse_move 1200 658 >/dev/null
check "pointer: a submenu opens by itself" "$background" pixel 1130 648
shot submenu-pointer
$A left_click 1100 658 >/dev/null
check "pointer: its entry" "opened 9 clicked 10 closed 0" last two 3
check "menu closed" "$terminal" corner
open_menu
$A key Escape >/dev/null
check "Escape closes the menu" "$terminal" corner
open_menu
$A right_click 1268 708 >/dev/null
check "another click on the icon too" "$terminal" corner
sleep 0.5
check "and does not open it again" "closed 0" last two
$A type back >/dev/null; $A key Return >/dev/null
check "the keyboard is back at the terminal" back cat $D/typed.txt

echo "== fractional scale"
wlr-randr --output HEADLESS-1 --scale 1.5
# The bar is 853x23 at 0,457: the icon is 28.5 pixels wide from 1248 on, whole pixels without blurred edges.
scaled() {
    grim $E/tray-scaled.png
    for x in 1246 1249 1275 1278; do python3 /src/tests/e2e/png.py $E/tray-scaled.png $x 692; done | tr '\n' ' '
}
check "sharp icons at the monitor's resolution" "$background ff0000 ff0000 $background " scaled
$A right_click 840 468 >/dev/null
check "menu" "opened 0" last two
sleep 0.5; grim $E/tray-scaled-menu.png
$A key Escape >/dev/null
check "menu closed" "closed 0" last two
wlr-randr --output HEADLESS-1 --scale 1
check "back at 1" "00ff00 ff0000" icons

echo "== items that go away"
kill "$(cat $D/One.pid)"
check "the icon goes with its process" "$background ff0000" icons
open_menu
kill -9 "$(cat $D/two.pid)"
check "and so does its open menu" "$terminal" corner
check "with the icon" "$background $background" icons

echo "== another bar"
item three 123456
check "another item" "$background 123456" icons
$M reload >/dev/null
check "it registers with the new bar" "registered registered" last three 2
check "and is shown again" "$background 123456" icons
check "bars" 1 pgrep -c -x -P $RI3 i3bar

if command -v nm-applet >/dev/null; then
    echo "== nm-applet"
    # It needs a system bus to look for NetworkManager on. Without NetworkManager it is there but passive.
    dbus-daemon --session --address="unix:path=$D/system-bus" --nofork --nopidfile 2>/dev/null &
    for _ in $(seq 50); do [ -S $D/system-bus ] && break; sleep 0.1; done
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$D/system-bus" nm-applet --indicator >$D/nm-applet.log 2>&1 &
    registered() {
        gdbus call --session -d org.kde.StatusNotifierWatcher -o /StatusNotifierWatcher \
            -m org.freedesktop.DBus.Properties.Get org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems |
            grep -c nm_applet
    }
    check "nm-applet registers" 1 registered
    sleep 0.5
    check "and is hidden without NetworkManager" "$background 123456" icons
fi
echo "== $fails failures"
$M exit >/dev/null
# Or they keep the output open.
kill $(jobs -p) 2>/dev/null
