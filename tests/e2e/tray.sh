#!/bin/sh
# The bar's tray with small fake items (crates/ri3-bar/examples/tray_item.rs): icons, their changes, clicks, the
# menu with pointer and keyboard, fractional scale, items that go away, a reload. Runs as an agent session with a
# private session bus (see run-all.sh). Screenshots: target/e2e/tray-*.png.
A="/src/target/debug/ri3-agent --session tray"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
ITEM=/src/target/debug/examples/tray_item
D=$E/tray
fails=0
check() {
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
shot() { $A screenshot -o "$E/tray-$1.png" >/dev/null; }
pixel() { shot now; python3 /src/tests/e2e/png.py $E/tray-now.png "$1" "$2"; }
# The colors of the last icon, or the last two: 19 px icons 2 px apart on a 23 px bar, from 1238 and 1259. Near
# their top, where neither an overlay nor the text of the status line is.
icons() {
    shot now
    for x in "$@"; do python3 /src/tests/e2e/png.py $E/tray-now.png "$x" 701; done | tr '\n' ' '
}
# The last lines of an item's log.
last() { tail -n "${2:-1}" "$D/$1.log" | tr '\n' ' '; }
tell() { echo "$2" >"$D/$1.in"; sleep 0.4; }
item() { # NAME COLOR
    mkfifo "$D/$1.in"
    # Open for reading and writing, so that it does not end with the first writer.
    $ITEM "$1" "$2" <>"$D/$1.in" >"$D/$1.log" &
    echo $! >"$D/$1.pid"
}

rm -rf $D; mkdir -p $D
gdbus wait --session --timeout 10 org.kde.StatusNotifierWatcher
foot -T term sh -c "cat > $D/typed.txt" 2>/dev/null &
sleep 1

echo "== icons"
background=$(pixel 1268 702)
item two ff0000; sleep 0.7
check "an item's icon is at the right end" "$(icons 1242 1263)" "$background ff0000 "
item One 00ff00; sleep 0.7
check "items are sorted by name" "$(icons 1242 1263)" "00ff00 ff0000 "
shot icons
tell two "icon 0000ff"
check "a new icon" "$(icons 1242 1263)" "00ff00 0000ff "
tell two "overlay ffff00"
check "an overlay icon in the corner" "$(icons 1263) $(pixel 1274 714)" "0000ff  ffff00"
tell two "attention ff00ff"; tell two "status NeedsAttention"
check "the attention icon" "$(icons 1263)" "ff00ff "
tell two "status Passive"
check "a passive item is hidden" "$(icons 1242 1263)" "$background 00ff00 "
tell two "status Active"
mkdir -p $D/icons
echo '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><path d="M0 0h8v8h-8z" fill="#00ffff"/></svg>' >$D/icons/own.svg
tell two "name own $D/icons"
check "an icon by name from IconThemePath" "$(icons 1263)" "00ffff "
tell two "icon ff0000"

echo "== clicks"
$A left_click 1268 708 >/dev/null; sleep 0.3
check "left click" "$(last two)" "activate 1268,708 "
$A middle_click 1247 708 >/dev/null; sleep 0.3
check "middle click on the other one" "$(last One)" "secondary-activate 1247,708 "
$A scroll 1268 708 down 1 >/dev/null; sleep 0.3
check "scroll down" "$(last two)" "scroll 1 vertical "
$A scroll 1268 708 up 2 >/dev/null; sleep 0.3
check "scroll up twice" "$(last two 2)" "scroll -1 vertical scroll -1 vertical "

echo "== menu"
# 216 px high above the bar at the right edge: entries every 25 px from 482, separators 7 px.
terminal=$(pixel 1180 483)
$A right_click 1268 708 >/dev/null; sleep 0.5
check "the menu opens" "$(pixel 1170 483) $(last two)" "$background opened 0 "
$A mouse_move 1200 494 >/dev/null; sleep 0.3
check "the entry under the pointer is selected" "$(pixel 1170 483)" 285577
shot menu
$A left_click 1200 494 >/dev/null; sleep 0.5
check "choosing it" "$(last two 2)" "clicked 1 closed 0 "
check "closes the menu" "$(pixel 1170 483)" "$terminal"

$A right_click 1268 708 >/dev/null; sleep 0.5
$A left_click 1200 601 >/dev/null; sleep 0.3
check "a disabled entry cannot be chosen" "$(last two)" "opened 0 "
tell two "label A much longer label"
check "the open menu follows the application" "$(pixel 1090 490)" "$background"
shot updated
$A left_click 400 300 >/dev/null; sleep 0.5
check "a click outside closes it" "$(pixel 1090 490) $(last two)" "$terminal closed 0 "
tell two "label _Open"

$A right_click 1268 708 >/dev/null; sleep 0.5
$A key Down >/dev/null; $A key Down >/dev/null; $A key Return >/dev/null; sleep 0.3
check "keyboard: down skips the separator" "$(last two 2)" "clicked 3 closed 0 "
$A right_click 1268 708 >/dev/null; sleep 0.5
$A key Up >/dev/null; $A key Right >/dev/null; sleep 0.5
shot submenu
$A key Return >/dev/null; sleep 0.3
check "keyboard: a submenu filled when it is opened" "$(last two 3)" "opened 11 clicked 12 closed 0 "
$A right_click 1268 708 >/dev/null; sleep 0.5
$A mouse_move 1200 658 >/dev/null; sleep 0.6
shot submenu-pointer
$A left_click 1100 658 >/dev/null; sleep 0.3
check "pointer: a submenu opens by itself" "$(last two 3)" "opened 9 clicked 10 closed 0 "
$A right_click 1268 708 >/dev/null; sleep 0.5
$A key Escape >/dev/null; sleep 0.3
check "Escape closes the menu" "$(last two)" "closed 0 "
$A right_click 1268 708 >/dev/null; sleep 0.5
$A right_click 1268 708 >/dev/null; sleep 0.5
check "another click on the icon too" "$(last two) $(pixel 1170 483)" "closed 0  $terminal"
$A type back >/dev/null; $A key Return >/dev/null; sleep 0.3
check "the keyboard is back at the terminal" "$(cat $D/typed.txt)" back

echo "== fractional scale"
wlr-randr --output HEADLESS-1 --scale 1.5; sleep 1
$A right_click 840 468 >/dev/null; sleep 0.7
grim $E/tray-scaled.png
# The bar is 853x23 at 0,457: the icon is 28.5 pixels wide from 1248 on, whole pixels without blurred edges.
check "sharp icons at the monitor's resolution" \
    "$(for x in 1246 1249 1275 1278; do python3 /src/tests/e2e/png.py $E/tray-scaled.png $x 692; done | tr '\n' ' ')" \
    "$background ff0000 ff0000 $background "
$A key Escape >/dev/null
wlr-randr --output HEADLESS-1 --scale 1; sleep 1

echo "== items that go away"
kill "$(cat $D/One.pid)"; sleep 0.5
check "the icon goes with its process" "$(icons 1242 1263)" "$background ff0000 "
$A right_click 1268 708 >/dev/null; sleep 0.5
kill -9 "$(cat $D/two.pid)"; sleep 0.5
check "and so does its open menu" "$(icons 1263) $(pixel 1170 483)" "$background  $terminal"

echo "== another bar"
item three 123456; sleep 0.5
$M reload >/dev/null; sleep 1.5
check "icons are back after a reload" "$(icons 1263) $(last three 2)" "123456  registered registered "
check "one bar" "$(pgrep -c -x i3bar)" 1

if command -v nm-applet >/dev/null; then
    echo "== nm-applet"
    # It needs a system bus to look for NetworkManager on. Without NetworkManager it is there but passive.
    dbus-daemon --session --address="unix:path=$D/system-bus" --nofork --nopidfile 2>/dev/null &
    sleep 0.3
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$D/system-bus" nm-applet --indicator >$D/nm-applet.log 2>&1 &
    registered() {
        gdbus call --session -d org.kde.StatusNotifierWatcher -o /StatusNotifierWatcher \
            -m org.freedesktop.DBus.Properties.Get org.kde.StatusNotifierWatcher RegisteredStatusNotifierItems |
            grep -c nm_applet
    }
    for _ in $(seq 50); do [ "$(registered)" = 1 ] && break; sleep 0.2; done
    check "nm-applet registers" "$(registered)" 1
    check "and is hidden without NetworkManager" "$(icons 1242 1263)" "$background 123456 "
fi
echo "== $fails failures"
$M exit >/dev/null
# Or they keep the output open.
kill $(jobs -p) 2>/dev/null
