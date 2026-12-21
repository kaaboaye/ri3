#!/bin/sh
# The smaller protocols, each with crates/ri3-bar/examples/protocols_client.rs: dialogs float, the bell makes a window
# urgent, a window drawn half transparent, a virtual pointer moves, clicks and scrolls (and a program of an agent
# session gets none in the user's ri3), a client moves the pointer in its window, a window gets its buffers back at
# once, wl_fixes, gestures are offered.
M=/src/target/debug/ri3-msg
A=/src/target/debug/ri3-agent
P=/src/target/debug/examples/protocols_client
DIR=$(mktemp -d /tmp/ri3-protocols.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
node() { # title expression: the expression for the window's node in the tree, `n`
    $M -t get_tree | python3 -c '
import json, sys
def walk(n):
    if n.get("name") == sys.argv[1] and n["type"] == "con" and not n["nodes"]:
        print(eval(sys.argv[2]))
        return True
    return any(walk(c) for c in n["nodes"] + n["floating_nodes"])
walk(json.load(sys.stdin)) or print("gone")' "$1" "$2"
}
wait_for() { for _ in $(seq 50); do [ "$(node "$1" 1)" = 1 ] && return; sleep 0.1; done; }
eventually() { # description want command…
    what=$1 want=$2
    shift 2
    for _ in $(seq 30); do [ "$("$@")" = "$want" ] && break; sleep 0.1; done
    check "$what" "$("$@")" "$want"
}

# xdg-dialog: a toplevel that says it is a dialog floats, modal or not.
$P dialog plain-dialog dialog &
wait_for plain-dialog
check "a dialog floats" "$(node plain-dialog 'n["floating"], n["window_type"]')" "('auto_on', 'dialog')"
$P dialog modal-dialog modal &
wait_for modal-dialog
check "a modal dialog floats" "$(node modal-dialog 'n["floating"]')" auto_on
$M '[app_id="protocols_client"] kill' >/dev/null

# xdg-system-bell: urgent unless it has the focus.
$P bell ringing 1.5 >"$DIR/bell" &
wait_for ringing
$P pointer other >/dev/null &
wait_for other
eventually "the bell rang" rang cat "$DIR/bell"
check "the bell makes a window in the background urgent" "$(node ringing 'n["urgent"]')" True
$M '[app_id="protocols_client"] kill' >/dev/null
$P bell focused 1 >"$DIR/bell" &
wait_for focused
eventually "the bell rang" rang cat "$DIR/bell"
check "not the window with the focus" "$(node focused 'n["urgent"]')" False
$M '[app_id="protocols_client"] kill' >/dev/null

# alpha-modifier: pure red at 50% over the black background.
$M 'workspace alpha' >/dev/null
$P alpha half 50 &
wait_for half
sleep 0.5
grim "$DIR/alpha.png"
check "drawn half transparent" "$(python3 /src/tests/e2e/png.py "$DIR/alpha.png" 640 400 | sed 's/^80/7f/')" 7f0000
$M '[app_id="protocols_client"] kill' >/dev/null

# wl_buffer.release: a window gets its shared memory buffer back before it draws the next picture, so it can draw into
# the same buffer instead of taking new memory each time (GTK 3 does that, foot for every second picture).
check "a window draws each picture into the same buffer" "$(timeout 10 $P reuse reuse 4 | xargs)" "reused reused reused reused"

# Damage at twice the scale and through a viewport: each picture a new buffer, black where it is not damaged, so a copy
# of more than the damage shows black and one of less the last color.
F=/src/target/debug/examples/foreign_toplevels
for mode in scale viewport; do
    $M "workspace damage-$mode" >/dev/null
    $P damage "damage-$mode" "$mode" >"$DIR/damage-$mode" &
    wait_for "damage-$mode"
    eventually "a window with $mode draws three pictures" drawn cat "$DIR/damage-$mode"
    # grim gets no picture now and then while the other scenarios run (on main as well): it tries again.
    for _ in $(seq 20); do
        grim -T "$($F identifier "damage-$mode")" "$DIR/damage-$mode.png" 2>/dev/null && [ -s "$DIR/damage-$mode.png" ] && break
        sleep 0.2
    done
    size=$(python3 /src/tests/e2e/png.py "$DIR/damage-$mode.png" | cut -d' ' -f1)
    w=${size%x*} h=${size#*x}
    at() { python3 /src/tests/e2e/png.py "$DIR/damage-$mode.png" $((w * $1 / 8)) $((h * $2 / 8)); }
    check "only the damage is new ($mode): left, top right, bottom right" "$(at 2 4) $(at 6 2) $(at 6 6)" "00ff00 ff0000 0000ff"
    $M '[app_id="protocols_client"] kill' >/dev/null
done

# content-type is taken (what it changes is the pace of real monitors).
$P content film video >/dev/null 2>"$DIR/content" &
wait_for film
check "a window that shows video" "$(node film 'n["window_type"]') $(cat "$DIR/content")" "normal "
$M '[app_id="protocols_client"] kill' >/dev/null

# wlr-virtual-pointer, onto a window that prints what its pointer does.
$M 'workspace pointer' >/dev/null
$P pointer pointed >"$DIR/pointer" &
wait_for pointed
set -- $(node pointed 'n["rect"]["x"] + n["window_rect"]["x"], n["rect"]["y"] + n["window_rect"]["y"]' | tr -d '(),')
check "the virtual pointer moved, clicked and scrolled" "$($P vpointer abs 500 500 rel 10 0 click scroll 1)" done
sleep 0.3
check "it came in at the middle of the layout" "$(grep -m1 enter "$DIR/pointer")" "enter $((640 - $1)) $((360 - $2))"
check "relative motion" "$(grep -m1 motion "$DIR/pointer")" "motion $((650 - $1)) $((360 - $2))"
check "a click" "$(grep button "$DIR/pointer" | xargs)" "button 272 pressed button 272 released"
check "a wheel click" "$(grep -m1 axis "$DIR/pointer")" "axis vertical 15"
$P vpointer abs-on HEADLESS-1 0 0 >/dev/null
sleep 0.3
check "on an output" "$(grep leave "$DIR/pointer")" leave
$M '[app_id="protocols_client"] kill' >/dev/null

# The pointer that comes onto another window gives it the focus and is told to it once: an `enter`, not also a `motion`
# at the same place when the new focus is shown.
$M 'workspace crossing' >/dev/null
$P pointer cross-left >>"$DIR/cross-left" &
wait_for cross-left
$P pointer cross-right >>"$DIR/cross-right" &
wait_for cross-right
$P vpointer abs 750 500 >/dev/null
before=$(wc -l <"$DIR/cross-left")
check "the pointer goes onto the window on the left" "$($P vpointer abs 250 500 rel 1 0)" done
sleep 0.3
check "it has the focus" "$(node cross-left 'n["focused"]')" True
check "it was told of the pointer once, then of its motion" "$(tail -n +$((before + 1)) "$DIR/cross-left" | cut -d' ' -f1 | xargs)" \
    "enter motion"
# Out of the way of the windows of what follows.
$P vpointer abs-on HEADLESS-1 0 0 >/dev/null
$M '[app_id="protocols_client"] kill' >/dev/null

# wayvnc, as remote controls use it: a pointer for the output it shares.
if command -v wayvnc >/dev/null; then
    $M 'workspace vnc' >/dev/null
    $P pointer remote >"$DIR/vnc" &
    wait_for remote
    set -- $(node remote 'n["rect"]["x"] + n["window_rect"]["x"], n["rect"]["y"] + n["window_rect"]["y"]' | tr -d '(),')
    wayvnc -o HEADLESS-1 127.0.0.1 5959 >"$DIR/wayvnc.log" 2>&1 &
    vnc=$!
    for _ in $(seq 50); do python3 -c 'import socket; socket.create_connection(("127.0.0.1", 5959))' 2>/dev/null && break; sleep 0.1; done
    check "a VNC viewer moves and clicks through wayvnc" "$(python3 /src/tests/e2e/vnc_pointer.py 5959 click 300 200 | xargs)" "screen 1280x720 done"
    sleep 0.3
    check "the click arrived where it was made" "$(grep -m1 enter "$DIR/vnc") $(grep -c 'button 272' "$DIR/vnc")" "enter $((300 - $1)) $((200 - $2)) 2"
    kill $vnc
    $M '[app_id="protocols_client"] kill' >/dev/null
fi

# A program of an agent session that reaches the user's ri3 gets no virtual pointer there, and none in the session.
$A session start protocols >/dev/null
$A --session protocols launch "sh -c '$P vpointer abs 1 1 >$DIR/from-session; WAYLAND_DISPLAY=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY $P vpointer abs 1 1 >>$DIR/from-session'" >/dev/null
eventually "an agent session's programs move no pointer" "refused refused" sh -c "xargs <$DIR/from-session"
$A session stop protocols >/dev/null

# pointer-warp: the window moves the pointer once it comes in.
$M 'workspace warp' >/dev/null
$P warp warped 10 20 >"$DIR/warp" &
wait_for warped
$P vpointer abs 500 500 >/dev/null
eventually "the window put the pointer at 10,20" "motion 10 20" sh -c "grep -A1 'warp asked' $DIR/warp | tail -1"
$M '[app_id="protocols_client"] kill' >/dev/null

# Capture of single windows (ext-foreign-toplevel-image-capture-source): grim -T and a recorder of several frames.
F=/src/target/debug/examples/foreign_toplevels
$M 'workspace capture' >/dev/null
$P alpha captured 100 >/dev/null &
wait_for captured
size=$(node captured 'str(n["window_rect"]["width"]) + "x" + str(n["window_rect"]["height"])')
window=$($F identifier captured)
grim -T "$window" "$DIR/window.png"
check "grim -T takes the window without ri3's border" "$(python3 /src/tests/e2e/png.py "$DIR/window.png")" "$size ff0000:100%"
$M 'workspace elsewhere' >/dev/null
grim -T "$window" "$DIR/hidden.png"
check "also when it is not shown" "$(python3 /src/tests/e2e/png.py "$DIR/hidden.png")" "$size ff0000:100%"
$P record captured 5 >"$DIR/record" &
sleep 1
check "a recorder gets a frame, and waits for the next one" "$(sed 's/ after .*//' "$DIR/record" | xargs)" "frame $size ff0000"
$M '[title="^captured$"] floating enable, resize set 400 300' >/dev/null
size=$(node captured 'str(n["window_rect"]["width"]) + "x" + str(n["window_rect"]["height"])')
eventually "the window's new size, once it drew" "frame $size ff0000" sh -c "grep -v failed $DIR/record | tail -1 | sed 's/ after .*//'"
$M '[title="^captured$"] kill' >/dev/null
eventually "the recording ends with the window" stopped sh -c "tail -1 $DIR/record"

check "wl_fixes" "$($P fixes)" fixed
# Real monitors only; tests/vm has those (gamma).
check "no gamma ramps without a monitor" "$(timeout 5 $P gamma HEADLESS-1 warm)" failed
$P gestures touchpad >"$DIR/gestures" 2>&1 &
wait_for touchpad
check "touchpad gestures are offered" "$(node touchpad 1) $(cat "$DIR/gestures" | grep -c 'Error')" "1 0"
$M '[app_id="protocols_client"] kill' >/dev/null
$P tablet canvas >"$DIR/tablet" 2>&1 &
wait_for canvas
check "tablet-v2 is offered" "$(node canvas 1) $(cat "$DIR/tablet" | grep -c 'Error')" "1 0"
$M '[app_id="protocols_client"] kill' >/dev/null

rm -rf "$DIR"
[ $fails = 0 ] && echo "all checks passed"
$M exit >/dev/null
