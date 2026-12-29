#!/bin/sh
# What X11 pagers, wmctrl and xdotool get from the window manager (EWMH, ICCCM), from ri3 and from the real i3 on Xvfb
# with the same two outputs (i3's fake-outputs): the same steps have to give the same answers.
#   ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720,1024x768 \
#       -c /src/tests/e2e/ewmh.config --exec /src/tests/e2e/ewmh.sh'
M=/src/target/debug/ri3-msg
W="python3 /src/tests/e2e/x11_window.py"
DIR=$(mktemp -d /tmp/ri3-ewmh.XXXXXX)
fails=0

msg() { $M -s "$SOCK" "$@"; }
win() { xdotool search --name "^$1\$" 2>/dev/null | head -1; }
# Until the window manager took the window (it has a desktop), not only until it exists: a window manager that is
# slow to take it puts it on whichever workspace is current by then. Generous: a busy machine may take seconds to start
# an xterm, and a workspace left empty is gone.
managed() { id=$(win "$1") && [ -n "$id" ] && xprop -id "$id" _NET_WM_DESKTOP 2>/dev/null | grep -q =; }
wait_win() { for _ in $(seq 200); do managed "$1" && return; sleep 0.1; done; }
# Until the window manager handled what came before (i3's I3_SYNC, which ri3 answers too), and its changes are written.
settle() { $W --sync >/dev/null; sleep 0.2; }
# Where a window is, as the tree says: workspace, output, floating, sticky, fullscreen, urgent.
where() {
    msg -t get_tree | python3 -c '
import json, sys
def walk(n, ws=None, out=None):
    if n["type"] == "output": out = n["name"]
    if n["type"] == "workspace": ws = n["name"]
    if n.get("name") == sys.argv[1] and n.get("window"):
        output = {"HEADLESS-1": "first", "fake-0": "first", "HEADLESS-2": "second", "fake-1": "second"}.get(out, out)
        print(ws, output,
              n["floating"], "sticky" if n["sticky"] else "-", "fullscreen" if n["fullscreen_mode"] else "-",
              "urgent" if n["urgent"] else "-")
        return True
    return any(walk(c, ws, out) for c in n["nodes"] + n["floating_nodes"])
walk(json.load(sys.stdin)) or print("gone")' "$1"
}
focused_ws() { msg -t get_workspaces | python3 -c 'import json,sys; print([w["name"] for w in json.load(sys.stdin) if w["focused"]])'; }
active() { xprop -root _NET_ACTIVE_WINDOW | awk '{print $NF}' | xargs printf '%d\n' 2>/dev/null; }
# All dock clients in get_tree (output, dockarea, name, window_type, focused, rect) plus workspace 1's rect.
docks() {
    msg -t get_tree | python3 -c '
import json, sys
out_map = {"HEADLESS-1": "first", "fake-0": "first", "HEADLESS-2": "second", "fake-1": "second"}
docks, ws1 = [], None
def walk(n, out=None, dock=None):
    global ws1
    if n["type"] == "output": out = out_map.get(n["name"], n["name"])
    if n["type"] == "dockarea": dock = n["name"]
    if n["type"] == "workspace" and n["name"] == "1":
        r = n["rect"]
        ws1 = "ws1=%d,%d,%dx%d" % (r["x"], r["y"], r["width"], r["height"])
    if dock and n.get("window"):
        r = n["rect"]
        docks.append("%s/%s:%s:%s:focused=%s:%d,%d,%dx%d" % (
            out, dock, n.get("name"), n.get("window_type"), n["focused"], r["x"], r["y"], r["width"], r["height"]))
    for c in n["nodes"] + n["floating_nodes"]: walk(c, out, dock)
walk(json.load(sys.stdin))
print(" ".join(docks) if docks else "none", ws1)'
}
wait_dock() { for _ in $(seq 100); do docks | grep -q "$1" && return; sleep 0.1; done; }
# Moves the pointer to X,Y of the two outputs (2304x768 together): xdotool on i3's X server, a Wayland virtual pointer
# on ri3 (Xwayland does not move the compositor's pointer).
point() {
    if [ "$DISPLAY" = "$ri3_display" ]; then
        /src/target/debug/examples/protocols_client vpointer abs "$(awk "BEGIN { print $1 * 1000 / 2304 }")" \
            "$(awk "BEGIN { print $2 * 1000 / 768 }")" >/dev/null
    else
        xdotool mousemove "$1" "$2"
    fi
}

# The same for both window managers; prints one line per answer.
steps() {
    echo "I3_SYNC: $($W --sync)"
    msg 'workspace 1' >/dev/null
    xterm -T ewmh-a -e sleep 600 &
    wait_win ewmh-a
    msg 'workspace 3' >/dev/null
    xterm -T ewmh-b -e sleep 600 &
    wait_win ewmh-b
    a=$(win ewmh-a) b=$(win ewmh-b)
    settle
    xprop -root _NET_NUMBER_OF_DESKTOPS _NET_CURRENT_DESKTOP _NET_DESKTOP_NAMES _NET_DESKTOP_VIEWPORT _NET_WORKAREA
    echo "the active window is b: $([ "$(active)" = "$b" ] && echo yes || echo no)"
    wmctrl -d | sed 's/  */ /g'
    wmctrl -l | awk '{print "wmctrl -l:", $2, $4}'
    echo "a: $(xprop -id "$a" _NET_WM_DESKTOP)"
    wmctrl -s 0 && settle
    echo "wmctrl -s 0: $(focused_ws), xdotool get_desktop: $(xdotool get_desktop)"
    xdotool set_desktop 2 && settle
    echo "xdotool set_desktop 2: $(focused_ws)"
    xdotool set_desktop_for_window "$a" 1 && settle
    echo "a to desktop 1: $(where ewmh-a), $(xprop -id "$a" _NET_WM_DESKTOP)"
    wmctrl -i -r "$a" -b add,sticky && settle
    echo "a sticky: $(where ewmh-a), $(xprop -id "$a" _NET_WM_STATE | grep -o STICKY)"
    wmctrl -i -r "$a" -b remove,sticky && settle
    echo "a not sticky: $(where ewmh-a), $(xprop -id "$a" _NET_WM_STATE | grep -c STICKY)"
    wmctrl -i -r "$a" -t -1 && settle
    echo "a on all desktops: $(where ewmh-a), $(xprop -id "$a" _NET_WM_DESKTOP)"
    wmctrl -s 0 && settle
    echo "a follows to desktop 0: $(where ewmh-a)"
    xdotool windowactivate "$b" && settle
    echo "a pager activates b: $(focused_ws), active is b: $([ "$(active)" = "$b" ] && echo yes || echo no)"
    msg '[title="^ewmh-a$"] sticky disable, move scratchpad' >/dev/null && settle
    echo "a in the scratchpad: $(xprop -id "$a" _NET_WM_DESKTOP)"
    $W --send _NET_ACTIVE_WINDOW "$a" 1 && settle
    echo "the app activates a in the scratchpad: $(where ewmh-a)"
    $W --send _NET_ACTIVE_WINDOW "$a" 2 && settle
    echo "a pager activates a in the scratchpad: $(where ewmh-a)"
    # Without a border of its own, which i3 keeps and ri3 does not.
    $W ewmh-c >/dev/null &
    helpers="$helpers $!"
    wait_win ewmh-c
    msg '[title="^ewmh-c$"] floating enable' >/dev/null && settle
    wmctrl -r ewmh-c -e 0,100,120,400,300 && settle
    echo "c moves and resizes: $(xdotool getwindowgeometry "$(win ewmh-c)" | sed 1d | xargs)"
    msg '[title="^ewmh-c$"] kill' >/dev/null
    $W --send _NET_WM_DESKTOP "$a" 0xFFFFFFFF && settle
    echo "a asks for all desktops: $(where ewmh-a), $(xprop -id "$a" _NET_WM_DESKTOP)"
    wmctrl -s 2 && settle
    echo "a follows to desktop 2: $(where ewmh-a)"
    msg 'workspace 4' >/dev/null && settle
    $W --send _NET_ACTIVE_WINDOW "$b" 1 && settle
    echo "the app activates b elsewhere: $(where ewmh-b), $(focused_ws)"
    xdotool windowminimize "$b" && settle
    echo "b asks to be iconic: $(xprop -id "$b" WM_STATE | grep state)"
    $W --send _NET_WM_DESKTOP "$b" 0xFFFFFFFF && settle
    echo "b asks for all desktops: $(where ewmh-b), $(xprop -id "$b" _NET_WM_DESKTOP)"
    wmctrl -i -c "$b" && settle
    echo "wmctrl -c b: $(where ewmh-b)"
    echo "frame extents: $($W --frame-extents)"
    $W ewmh-fs --geometry 1024x768+1280+0 --state FULLSCREEN >/dev/null &
    helpers="$helpers $!"
    wait_win ewmh-fs && settle
    echo "opens fullscreen on the second monitor: $(where ewmh-fs)"
    msg '[title="^ewmh-fs$"] kill' >/dev/null
    $W ewmh-d --desktop 2 >/dev/null &
    helpers="$helpers $!"
    wait_win ewmh-d && settle
    echo "opens on desktop 2: $(where ewmh-d)"
    $W ewmh-modal --state MODAL STICKY >/dev/null &
    helpers="$helpers $!"
    wait_win ewmh-modal && settle
    echo "opens modal and sticky: $(where ewmh-modal)"
    $W ewmh-all --desktop -1 >/dev/null &
    helpers="$helpers $!"
    wait_win ewmh-all && settle
    echo "opens on all desktops: $(where ewmh-all)"

    # _NET_WM_VISIBLE_NAME follows title_format and is removed on %title.
    d=$(win ewmh-d)
    echo "visible name initially: $(xprop -id "$d" _NET_WM_VISIBLE_NAME)"
    msg '[title="^ewmh-d$"] title_format custom' >/dev/null && settle
    echo "visible name custom: $(xprop -id "$d" _NET_WM_VISIBLE_NAME)"
    msg '[title="^ewmh-d$"] title_format "<s>%title</s>"' >/dev/null && settle
    echo "visible name markup: $(xprop -id "$d" _NET_WM_VISIBLE_NAME)"
    msg '[title="^ewmh-d$"] title_format %title' >/dev/null && settle
    echo "visible name cleared: $(xprop -id "$d" _NET_WM_VISIBLE_NAME)"

    # X11 dock windows: dockarea placement, space reservation, no focus, criteria exclusion,
    # reconfigure height/output, and dynamic _NET_WM_STRUT_PARTIAL movement.
    msg 'workspace 1' >/dev/null && settle
    before_active=$(active)
    $W ewmh-dock-1 --geometry 30x30+0+0 --type DOCK --class ewmh-dock,ewmh-dock >"$DIR/dock1.id" &
    dock1_pid=$!
    helpers="$helpers $dock1_pid"
    wait_dock ewmh-dock-1 && settle
    dock1=$(cat "$DIR/dock1.id")
    echo "top dock: $(docks), focus unchanged: $([ "$(active)" = "$before_active" ] && echo yes || echo no)"
    msg '[class="^ewmh-dock$"] focus' >/dev/null
    msg '[class="^ewmh-dock$"] move workspace current' >/dev/null
    msg '[class="^ewmh-dock$"] fullscreen' >/dev/null
    msg '[class="^ewmh-dock$"] kill' >/dev/null
    settle
    echo "dock ignores criteria: $(docks)"
    $W --configure "$dock1" 50x40+0+0 && settle
    echo "dock resized height: $(docks)"
    $W --configure "$dock1" 1024x40+1280+0 && settle
    echo "dock moved to second output: $(docks)"
    $W ewmh-dock-2 --geometry 30x30+0+1000 --type DOCK --strut 0,0,16,0 >"$DIR/dock2.id" &
    dock2_pid=$!
    helpers="$helpers $dock2_pid"
    wait_dock ewmh-dock-2 && settle
    dock2=$(cat "$DIR/dock2.id")
    echo "dock placed by top strut: $(docks)"
    $W --set-strut "$dock2" 0,0,0,16 && settle
    echo "dock moved to bottom by strut: $(docks)"
    msg '[title="^ewmh-d$"] focus, fullscreen enable' >/dev/null && settle
    echo "dock under fullscreen hidden state: $(xprop -id "$dock1" _NET_WM_STATE | grep -c HIDDEN)"
    msg '[title="^ewmh-d$"] fullscreen disable' >/dev/null && settle
    msg 'workspace 1' >/dev/null && settle
    wmctrl -i -c "$dock2" && settle
    echo "dock2 closed via _NET_CLOSE_WINDOW: $(docks)"
    kill "$dock1_pid" "$dock2_pid" 2>/dev/null
    wait "$dock1_pid" "$dock2_pid" 2>/dev/null
    settle
    echo "docks closed: $(docks)"

    # The focus follows the pointer onto a window on the other monitor, and the current desktop with it.
    msg 'workspace 5' >/dev/null
    xterm -T ewmh-p -e sleep 600 &
    wait_win ewmh-p
    msg 'focus output right, workspace 6' >/dev/null
    xterm -T ewmh-q -e sleep 600 &
    wait_win ewmh-q
    title() { xprop -id "$(active)" WM_NAME | cut -d'"' -f2; }
    point 1380 700 && settle
    point 100 600 && settle
    echo "the pointer onto the first monitor: $(focused_ws), $(xprop -root _NET_CURRENT_DESKTOP), active: $(title)"
    point 1380 700 && settle
    echo "the pointer onto the second monitor: $(focused_ws), $(xprop -root _NET_CURRENT_DESKTOP), active: $(title)"
}

# The real i3, on a virtual X server of its own. Far from the displays the Xwaylands of other scenarios take.
for n in $(seq 90 120); do
    [ -e "/tmp/.X$n-lock" ] && continue
    # Its monitor's size again: Xvfb 26.1 keeps the pointer within 1280 pixels otherwise.
    Xvfb ":$n" -screen 0 2304x768x24 -crtcs 1@2304x768 >/dev/null 2>&1 &
    xvfb=$!
    # A busy machine may need seconds; the display counts only once its socket is there.
    for _ in $(seq 100); do [ -e "/tmp/.X11-unix/X$n" ] && break; kill -0 $xvfb 2>/dev/null || break; sleep 0.1; done
    [ -e "/tmp/.X11-unix/X$n" ] && kill -0 $xvfb 2>/dev/null && echo "$n" >"$DIR/display" && break
    kill $xvfb 2>/dev/null
done
cp /src/tests/e2e/ewmh.config "$DIR/i3.config"
echo "fake-outputs 1280x720+0+0,1024x768+1280+0" >>"$DIR/i3.config"
ri3_display=$DISPLAY ri3_socket=$I3SOCK
export DISPLAY=":$(cat "$DIR/display")"
env -u I3SOCK i3 -c "$DIR/i3.config" >/src/target/e2e/ewmh-i3.log 2>&1 &
i3=$!
for _ in $(seq 100); do SOCK=$(env -u I3SOCK i3 --get-socketpath 2>/dev/null) && [ -S "$SOCK" ] && break; sleep 0.1; done
[ -S "$SOCK" ] || echo "FAIL i3 did not start on $DISPLAY, see target/e2e/ewmh-i3.log"
xprop -root _NET_SUPPORTED | tr -d ',' | tr ' ' '\n' | grep '^_' | sort >"$DIR/supported.i3"
steps >"$DIR/i3" 2>&1
# Only this scenario's: others run at the same time.
kill $helpers 2>/dev/null
helpers=""
pkill -f "xterm -T ewmh-" 2>/dev/null
kill $i3 $xvfb 2>/dev/null

export DISPLAY=$ri3_display SOCK=$ri3_socket
xprop -root _NET_SUPPORTED | tr -d ',' | tr ' ' '\n' | grep '^_' | sort >"$DIR/supported.ri3"
steps >"$DIR/ri3" 2>&1

only_i3=$(comm -23 "$DIR/supported.i3" "$DIR/supported.ri3" | xargs)
echo "only i3 supports: $only_i3"
[ -z "$only_i3" ] || echo "FAIL missing from _NET_SUPPORTED: $only_i3"
echo "only ri3 supports: $(comm -13 "$DIR/supported.i3" "$DIR/supported.ri3" | xargs)"
# Line by line: ri3's answer, and i3's where it differs.
python3 - "$DIR/i3" "$DIR/ri3" <<'PY'
import sys
i3, ri3 = (open(p).read().splitlines() for p in sys.argv[1:])
fails = 0
for n in range(max(len(i3), len(ri3))):
    want, got = (i3[n] if n < len(i3) else "<nothing>"), (ri3[n] if n < len(ri3) else "<nothing>")
    if want == got:
        print("ok  ", got)
    else:
        print("FAIL", got, "\n     i3:", want)
        fails += 1
print(f"{fails} difference(s) from i3")
PY
kill $helpers 2>/dev/null
pkill -f "xterm -T ewmh-" 2>/dev/null
rm -rf "$DIR"
$M -s "$ri3_socket" exit >/dev/null
