#!/bin/sh
# X11 windows show no black where they grow or open. On i3 the X server paints a window's background there at once;
# through Xwayland:
# - ri3 resizes an X11 window's frame and then the window in it, and Xwayland must not show the frame in between (the
#   part the window does not cover yet has nothing in it);
# - apps that say when they have drawn a new size (_NET_WM_SYNC_REQUEST; here GTK 3, whose windows have no background
#   of their own) are shown only then;
# - layouts wait for X11 windows like for Wayland ones, also for a new one.
# run-all.sh has ri3 record every frame (RI3_HEADLESS_RECORD) on a 3840x2160 output. No window here has black in it, so
# a black square is a place where nothing was drawn. The output is large so that the first point fails nearly every
# time without it: Xwayland's scheduler interrupts ri3's requests after 5 ms, and a large pixmap takes about that long.
M=/src/target/debug/ri3-msg
F="python3 /src/tests/e2e/frames.py"
REC="$RI3_HEADLESS_RECORD/HEADLESS-1.rec"
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
windows() {
    $M -t get_tree | python3 -c '
import json, sys
def count(n):
    own = n.get("window") or n.get("app_id")
    return bool(own) + sum(map(count, n["nodes"] + n["floating_nodes"]))
print(count(json.load(sys.stdin)))'
}
wait_windows() { # count
    i=0
    while [ "$(windows)" != "$1" ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
    check "$1 windows" "$(windows)" "$1"
}
text="seq -s ' ' 3000; exec sleep 120"

foot sh -c "$text" &
wait_windows 1
GDK_BACKEND=x11 python3 -c '
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk
window = Gtk.Window(title="gtk-x11")
window.add(Gtk.Label(label="X11 " * 2000, wrap=True))
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()' &
wait_windows 2
xterm -title xterm-x11 -bg 'rgb:3a/2a/1d' -fg 'rgb:dd/dd/dd' -e sh -c "$text" &
wait_windows 3
sleep 1.5
if [ ! -s "$REC" ]; then
    echo "ok   nothing to look at: only a ri3 that draws with the CPU records its frames"
    $M exit >/dev/null
    exit
fi
# Each command is looked at alone, and its frames are dropped: at this size they take gigabytes.
look() { # description command…
    description=$1
    shift
    : >"$REC"
    since=$($F now)
    "$@" >/dev/null
    sleep 0.4
    looked=$((looked + 1))
    check "no black: $description" "$($F black "$REC" "$since" "/src/target/e2e/x11-frames-$looked")" none
}
looked=0
rm -f /src/target/e2e/x11-frames-*.png
for window in xterm-x11 gtk-x11; do
    $M "[title=$window] focus" >/dev/null
    sleep 0.3
    for command in 'resize set width 60 ppt' 'layout tabbed' 'layout splith' 'layout toggle split' 'layout toggle split' \
        'floating enable' 'floating disable' 'resize set width 30 ppt'; do
        look "$window $command" $M "$command"
    done
done
# A new window next to them.
open_xterm() {
    xterm -title xterm-new -bg 'rgb:3a/2a/1d' -fg 'rgb:dd/dd/dd' -e sh -c "$text" &
    i=0
    while [ "$(windows)" != 4 ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
}
look "a new xterm" open_xterm
check "4 windows" "$(windows)" 4
rm -f "$REC"

echo "== $fails failures"
$M exit >/dev/null
