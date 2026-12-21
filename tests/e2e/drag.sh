#!/bin/sh
# Drag and drop between apps: the picture under the pointer (its offset, two outputs with different scales), between
# Wayland and X11 apps in every direction, cancelled by Escape, over a workspace switch and by locking. Runs as an
# agent session.
A="/src/target/debug/ri3-agent --session drag"
M=/src/target/debug/ri3-msg
E=/src/target/e2e
P="python3 /src/tests/e2e/png.py"
C=/src/target/debug/examples
work=$(mktemp -d /dev/shm/ri3-drag.XXXXXX)
fails=0
check() { # NAME WANTED COMMAND…: waits until the command prints that
    name=$1 want=$2
    shift 2
    for _ in $(seq 40); do
        got=$("$@")
        [ "$got" = "$want" ] && echo "ok   $name: $(echo "$got" | tr '\n' ' ')" && return
        sleep 0.1
    done
    echo "FAIL $name: got '$got', want '$want'"
    # What every client said since it was last asked, and what its toolkit complained about.
    for client in a b c d e gtk x11 x22; do
        [ -f "$work/$client" ] && echo "     $client said: $(said "$client")"
        [ -s "$work/$client.err" ] && echo "     $client stderr: $(tail -n 5 "$work/$client.err" | tr '\n' ' ')"
    done
    fails=$((fails + 1))
}
icon() { grim -o "$1" "$E/drag.png" && $P "$E/drag.png" box ff0000; }
# Whether the picture is there, give or take the blurred edge it has when it is scaled.
icon_near() { icon "$1" | python3 -c "
import re, sys
(got, want) = (list(map(int, re.findall(r'\d+', t))) for t in (sys.stdin.read(), '$2'))
print('yes' if len(got) == 4 and all(abs(a - b) <= 3 for a, b in zip(got, want)) else got)"; }
# What a client said since the last time it was asked. They are sources and targets at once: \`as_source\` and
# \`as_target\` are one side of it.
said() { tail -n +"$(($(cat "$work/$1.seen" 2>/dev/null || echo 0) + 1))" "$work/$1" | grep -E "${2:-.}" | tr '\n' ' ' | sed 's/ $//'; }
as_source() { said "$1" '^(drag|icon (on|off|scale)|cancelled|finished|failed|end)'; }
as_target() { said "$1" '^(enter|over|leave|drop|got)'; }
heard() { wc -l <"$work/$1" >"$work/$1.seen"; }
windows() { $M -t get_tree | grep -o '"name":"[^"]*-win"' | wc -l; }
ri3_pid=$(awk '/^PPid:/ { print $2 }' /proc/$$/status)
resources() {
    rss=$(awk '/^VmRSS:/ { print $2 }' "/proc/${ri3_pid}/status")
    fds=$(ls "/proc/${ri3_pid}/fd" | wc -l)
pipes_and_handles=$(python3 -c '
import os, sys
path = "/proc/" + sys.argv[1] + "/fd"
pipes = handles = 0
for fd in os.listdir(path):
    try:
        target = os.readlink(path + "/" + fd)
        pipes += target.startswith("pipe:[")
        # Buffers come and go with what is drawn: memfds of shm pools, and with a GPU dmabufs and sync files.
        handles += not target.startswith(("/memfd:", "/dmabuf:", "anon_inode:dmabuf", "anon_inode:sync_file"))
    except FileNotFoundError: pass
print(pipes, handles)' "${ri3_pid}")
    echo "${rss} ${fds} ${pipes_and_handles}"
}
center() { $M -t get_tree | python3 -c '
import json, sys
def find(node):
    if node.get("name") == sys.argv[1]:
        rect = node["rect"]
        return rect["x"] + rect["width"] // 2
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        found = find(child)
        if found is not None:
            return found
print(find(json.load(sys.stdin)))' "$1"; }
down() { $A left_mouse_down "$1" "$2" >/dev/null; }
move() { $A mouse_move "$1" "$2" >/dev/null; }
up() { $A left_mouse_up >/dev/null; }

$C/drag_client a-win 206020 >"$work/a" &
check "a window" 1 windows
$C/drag_client b-win 202060 >"$work/b" &
check "another one" 2 windows
$M 'workspace 9' >/dev/null
$C/drag_client c-win 602020 >"$work/c" &
check "one on the other output" 3 windows
$M 'workspace 1' >/dev/null; sleep 0.3

# The picture.
check "no picture yet" none icon HEADLESS-1
down 300 300
check "the picture is at its offset" "280,290 40x30" icon HEADLESS-1
move 400 350
check "and follows the pointer" "380,340 40x30" icon HEADLESS-1
check "its app is told where it is" "drag icon on HEADLESS-1" as_source a
check "and when to draw" "icon drew 10 frames" said a '^icon drew'
heard a
move 1285 300
check "between two outputs, on the first" "1265,290 15x30" icon HEADLESS-1
check "and on the second, at its scale" yes icon_near HEADLESS-2 "0,435 38x45"
move 1480 100
check "wholly on the second" yes icon_near HEADLESS-2 "270,135 60x45"
check "and not on the first" none icon HEADLESS-1
check "its app knows" "icon scale 2 icon on HEADLESS-2 icon off HEADLESS-1" as_source a
check "the window there is told" "enter 5,300" as_target c
heard c
up
check "no picture after the drop" none icon HEADLESS-2
check "the text arrives" "drop leave got 'from a-win'" as_target c

# Escape, with the button still down.
heard a; heard b
move 300 300; down 300 300; move 900 300
check "over the other window" "enter 260,300" said b
heard b
$A key Escape >/dev/null
check "Escape ends it" none icon HEADLESS-1
check "for the source" "drag icon on HEADLESS-1 cancelled" as_source a
check "and the target" "leave" as_target b
heard a; heard b
up; sleep 0.2
check "the release goes to nobody" "" said a
check "also not to what is under it" "" said b
down 900 300
check "the next press works, in place" "drag icon on HEADLESS-1" as_source b
heard b
move 300 300; up; sleep 0.2

# A key binding switches the workspace on the way.
$M 'workspace 2' >/dev/null
$C/drag_client d-win 604020 >"$work/d" &
check "a window on another workspace" 4 windows
$M 'workspace 1' >/dev/null; sleep 0.3
heard a
down 300 300; move 320 320; sleep 0.2
$A key super+2 >/dev/null
check "dragged to another workspace" "300,310 40x30" icon HEADLESS-1
check "the window there is told" "enter 320,320" said d
move 330 330; up
check "and gets it" "enter 320,320 drop leave got 'from a-win'" said d
$A key super+1 >/dev/null

# The source goes away.
heard a; heard b
down 900 300; move 300 300
check "a drag from the other window" "drag icon on HEADLESS-1" as_source b
check "over the first" "enter 300,300" as_target a
heard a
pkill -f 'drag_client b-win'
check "a source that ends takes the picture along" none icon HEADLESS-1
check "and the target hears of it" leave said a
up
$M '[class="drag_client"] kill' >/dev/null
check "all closed" 0 windows

# Wayland and X11 apps, with GTK's drag and drop.
DRAG_GTK_SLOW="$work/slow" /src/tests/e2e/drag_gtk.py gtk-win >"$work/gtk" 2>"$work/gtk.err" &
check "a GTK window" 1 windows
GDK_BACKEND=x11 /src/tests/e2e/drag_gtk.py x11-win >"$work/x11" 2>"$work/x11.err" &
check "one on X11" 2 windows
GDK_BACKEND=x11 /src/tests/e2e/drag_gtk.py x22-win >"$work/x22" 2>"$work/x22.err" &
check "another one on X11" 3 windows
sleep 0.5
check "the resource check sees ri3" ri3 cat "/proc/${ri3_pid}/comm"
python3 /src/tests/e2e/xdnd_bad.py --idle
$M -t get_version >/dev/null
set -- $(resources)
base_rss=${1} base_pipes=${3} base_handles=${4}
touch "$work/nobody"
drag() { # FROM x TO x: each window is a third of the screen
    heard "$1"; heard "$3"
    move "$2" 300; down "$2" 300
    for step in 10 20 40; do move $(($2 + step)) 300; sleep 0.05; done
    sleep 0.2
    move $((($2 + $4) / 2)) 320; move "$4" 320; sleep 0.1; move $(($4 + 5)) 325; sleep 0.3
}
drag gtk 200 x11 640; up
check "Wayland to X11" "over leave got 'from gtk-win'" as_target x11
check "the source knows" "drag end" as_source gtk
drag x11 640 gtk 200; up
check "X11 to Wayland" "over leave got 'from x11-win'" as_target gtk
check "the source knows" "drag end" as_source x11
# A Wayland app that takes its time to take what is dragged over it, as a busy one does: the X11 app learns of it
# without moving the pointer again, and drops there (it had been told only in answer to its last motion, which came
# before the Wayland app answered, so it gave up at the release, and the Wayland app got nothing).
touch "$work/slow"
heard gtk; heard x11
move 640 300; down 640 300; move 660 300; move 680 300
check "an X11 drag starts" "drag" as_source x11
move 420 320; move 200 320; sleep 1; up
check "X11 to a Wayland app that answers late" "over leave got 'from x11-win'" as_target gtk
check "the source knows" "drag end" as_source x11
rm "$work/slow"
heard gtk; heard x11
move 640 300; down 640 300; move 660 300; move 680 300; sleep 0.2
check "an X11 drag starts" "drag" as_source x11
python3 /src/tests/e2e/xdnd_bad.py
move 420 320; move 200 320; sleep 0.1; move 220 335; sleep 0.3; up
check "wrong-window XDND leave preserves the drag" "over leave got 'from x11-win'" as_target gtk
heard gtk; heard x11
move 640 300; down 640 300; move 660 300; move 680 300; sleep 0.2
check "another X11 drag starts" "drag" as_source x11
python3 /src/tests/e2e/xdnd_bad.py --large-types
move 420 320; move 200 320; sleep 0.1; move 220 335; sleep 0.3; up
check "oversized XDND type list preserves the drop" "over leave got 'from x11-win'" as_target gtk
drag x11 640 gtk 200
python3 /src/tests/e2e/xdnd_bad.py
sleep 0.2
move 220 335; sleep 0.2
up
check "a foreign XDND drop does not cancel the real drag" "over leave got 'from x11-win'" as_target gtk
set -- $(resources)
check "forged messages leave no transfer descriptors" yes sh -c "[ '${3}' -le '${base_pipes}' ] && echo yes || echo no"
check "forged messages leave no other handles" yes sh -c "[ '${4}' -le '$((base_handles + 1))' ] && echo yes || echo no"
check "forged messages keep ri3 memory bounded" yes sh -c "[ '${1}' -le '$((base_rss + 8192))' ] && echo yes || echo no"
heard gtk; heard x11
drag x11 640 x22 1060; up
check "X11 to X11" "over leave got 'from x11-win'" as_target x22
check "the source knows" "drag end" as_source x11
drag x11 640 gtk 200
$A key Escape >/dev/null; sleep 0.3
check "Escape ends an X11 app's drag" "drag failed end" as_source x11
check "also for a Wayland app it is over" "over leave" as_target gtk
up; sleep 0.2
drag gtk 200 x22 1060
$A key Escape >/dev/null
check "and a Wayland app's over an X11 one" "over leave" as_target x22
up; sleep 0.2
drag gtk 200 x11 640; up
check "afterwards it works as before" "over leave got 'from gtk-win'" said x11

# A target disappears while the pointer is over it, in each cross-protocol direction.
heard gtk; heard x11
drag gtk 200 x11 640
pkill -f 'drag_gtk.py x11-win'
$A key Escape >/dev/null; up
check "vanished X11 target cancels Wayland source" "drag failed end" as_source gtk
GDK_BACKEND=x11 /src/tests/e2e/drag_gtk.py x11-win >>"$work/x11" 2>>"$work/x11.err" &
check "X11 target restarts" 3 windows
$M '[title="x11-win"] move left' >/dev/null
heard gtk; heard x11
drag x11 "$(center x11-win)" gtk "$(center gtk-win)"
check "X11 source starts before Wayland target vanishes" "drag" as_source x11
pkill -f 'drag_gtk.py gtk-win'
$A key Escape >/dev/null; up
check "vanished Wayland target cancels X11 source" "drag failed end" as_source x11
DRAG_GTK_SLOW="$work/slow" /src/tests/e2e/drag_gtk.py gtk-win >>"$work/gtk" 2>>"$work/gtk.err" &
check "Wayland target restarts" 3 windows
$M '[title="gtk-win"] move left, move left' >/dev/null
drag gtk "$(center gtk-win)" x11 "$(center x11-win)"; up
check "restarted Wayland source starts a drag" "drag end" as_source gtk
check "a drag works after both targets vanished" "over leave got 'from gtk-win'" as_target x11
set -- $(resources)
check "vanishing targets leave no transfer descriptors" yes sh -c "[ '${3}' -le '${base_pipes}' ] && echo yes || echo no"
check "vanishing targets leave no other handles" yes sh -c "[ '${4}' -le '$((base_handles + 1))' ] && echo yes || echo no"
check "vanishing targets keep ri3 memory bounded" yes sh -c "[ '${1}' -le '$((base_rss + 16384))' ] && echo yes || echo no"

# ri3's own drags: gtk's window goes to the right edge.
$M '[title="gtk-win"] focus, border normal' >/dev/null; sleep 0.3
heard gtk
$A left_click_drag 100 8 1275 360 >/dev/null
check "a titlebar is ri3's to drag" "gtk-win" sh -c "$M -t get_tree | grep -o '\"name\":\"[^\"]*-win\"' | tail -1 | cut -d'\"' -f4"
check "the app does not notice" "" said gtk

# Locking takes the pointer away.
$C/drag_client e-win 206020 >"$work/e" &
check "a window" 4 windows
$M '[title="e-win"] focus, floating enable, resize set 400 300, move position 400 200' >/dev/null; sleep 0.5
down 600 300; move 610 310
check "a drag" "590,300 40x30" icon HEADLESS-1
heard e
$C/test_client lock "$work/unlock" >/dev/null &
check "locking ends it" "cancelled" as_source e
check "nothing of it shows" none icon HEADLESS-1
touch "$work/unlock"; sleep 0.5; up

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
