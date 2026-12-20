#!/bin/sh
# X11 apps through Xwayland: properties in GET_TREE, criteria, floating (incl. self-resize), kill, rendering,
# keyboard focus, override-redirect menus and the clipboard in both directions. Run it like the other scripts:
#   ./dev sh -c 'target/debug/ri3 --backend headless --headless-outputs 1280x720 \
#       -c /src/tests/e2e/test.config --exec /src/tests/e2e/xwayland.sh'
# Prints "ok:"/"FAIL:" lines and a summary; screenshots go to target/e2e/.
M=/src/target/debug/ri3-msg
A=/src/target/debug/ri3-agent
OUT=/src/target/e2e
mkdir -p "$OUT"
failures=0
check() {
    if [ "$2" = "$3" ]; then echo "ok: $1 ($2)"; else echo "FAIL: $1: got '$2', want '$3'"; failures=$((failures + 1)); fi
}
# The xterm window's node in GET_TREE, as JSON (or nothing).
xterm_node() {
    $M -t get_tree | python3 -c '
import json, sys
def find(n):
    if (n.get("window_properties") or {}).get("class") == "XTerm":
        return n
    for c in n["nodes"] + n["floating_nodes"]:
        r = find(c)
        if r:
            return r
r = find(json.load(sys.stdin))
print(json.dumps(r) if r else "")'
}
field() { python3 -c "import json,sys; n=json.load(sys.stdin); print($1)"; }
wait_for() { i=0; while [ $i -lt 50 ]; do eval "$1" && return 0; sleep 0.2; i=$((i + 1)); done; return 1; }
# Sets a string property on an X11 window through libX11 (the image has no xprop): set_prop WINDOW NAME VALUE
set_prop() {
    python3 - "$@" <<'PY'
import ctypes, sys
x = ctypes.cdll.LoadLibrary("libX11.so.6")
x.XOpenDisplay.restype = ctypes.c_void_p
x.XInternAtom.restype = ctypes.c_ulong
x.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
x.XChangeProperty.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_int,
                              ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
x.XCloseDisplay.argtypes = [ctypes.c_void_p]
d = x.XOpenDisplay(None)
value = sys.argv[3].encode()
x.XChangeProperty(d, int(sys.argv[1]), x.XInternAtom(d, sys.argv[2].encode(), 0), 31, 8, 0, value, len(value))
x.XCloseDisplay(d)
PY
}

# An override-redirect window may disappear before its first Wayland commit.
# Reuse its XID immediately. Only the replacement's surface may remain.
reused=$(PYTHONPATH=/src/tests/fuzz python3 -B - <<'PYTHON'
import itertools
import os
import subprocess
import time
from PIL import Image
from x11 import X11

x = X11(os.environ["DISPLAY"])
x.ids = itertools.repeat(1)
old = x.create(override=True, color=0xff0000)
x.map(old)
x.sync()
x.destroy(old)
new = x.create(override=True, color=0x123456)
x.map(new)
x.sync()
for _ in range(30):
    time.sleep(0.1)
    shot = "/src/target/e2e/xwayland-reused.png"
    subprocess.run(["grim", "-o", "HEADLESS-1", shot], check=True)
    if Image.open(shot).getpixel((50, 50))[:3] == (18, 52, 86):
        print("drawn")
        break
x.close()
PYTHON
)
check "a new X11 window with the same ID draws" "$reused" drawn
check "no late X11 association warning" "$(grep -c 'Unknown X11 window associated' "$OUT/xwayland.log")" 0

echo "DISPLAY=$DISPLAY"
check "DISPLAY is set" "$(echo "$DISPLAY" | grep -c '^:[0-9]')" 1
foot -T wayland-test sh -c 'echo hello from Wayland; sleep 60' &
sleep 1
# Once $OUT/.x11-resize exists, xterm resizes itself (CSI 8 ; rows ; cols t, which needs allowWindowOps) and
# changes its title (OSC 2).
rm -f "$OUT/.x11-resize"
xterm -title x11-test -xrm 'XTerm*allowWindowOps: true' -e sh -c "echo hello from X11; \
    while [ ! -e $OUT/.x11-resize ]; do sleep 0.1; done; printf '\033[8;10;40t\033]2;x11-renamed\007'; sleep 60" &
wait_for '[ -n "$(xterm_node)" ]' || echo "FAIL: xterm never showed up"
sleep 1

node=$(xterm_node)
echo "xterm node: $(echo "$node" | field '{k: n[k] for k in ("window", "name", "window_type", "shell", "floating", "focused")}')"
echo "window_properties: $(echo "$node" | field 'n["window_properties"]')"
check "class" "$(echo "$node" | field 'n["window_properties"]["class"]')" XTerm
check "instance" "$(echo "$node" | field 'n["window_properties"]["instance"]')" xterm
check "title" "$(echo "$node" | field 'n["window_properties"]["title"]')" x11-test
check "window is a numeric X11 id" "$(echo "$node" | field 'type(n["window"]).__name__')" int
check "shell" "$(echo "$node" | field 'n["shell"]')" xwayland
check "focused" "$(echo "$node" | field 'n["focused"]')" True
xid=$(echo "$node" | field 'n["window"]')

$M "[id=$xid] mark x11-mark" >/dev/null
check "criteria id= matches the X11 id" "$($M -t get_marks)" '["x11-mark"]'
set_prop "$xid" WM_WINDOW_ROLE x11-role
wait_for '[ "$(xterm_node | field "n[\"window_properties\"].get(\"window_role\")")" = x11-role ]'
check "window_role follows WM_WINDOW_ROLE" "$(xterm_node | field 'n["window_properties"].get("window_role")')" x11-role
check "criteria window_role= matches" "$($M '[window_role="^x11-role$"] mark --add x11-role-mark')" '[{"success":true}]'
check "marks" "$($M -t get_marks)" '["x11-mark","x11-role-mark"]'
check "criteria class= matches" "$($M '[class="XTerm"] floating enable')" '[{"success":true}]'
sleep 0.5
node=$(xterm_node)
check "floating" "$(echo "$node" | field 'n["floating"]')" user_on
before=$(echo "$node" | field 'n["window_rect"]["width"]')

# A floating X11 window may resize itself (ConfigureRequest), like in i3; title changes are window events.
$A user-screenshot -o "$OUT/xwayland.png" >/dev/null && echo "screenshot: $OUT/xwayland.png"
$M -t subscribe -m '["window"]' > "$OUT/.x11-events" &
events=$!
sleep 0.3
touch "$OUT/.x11-resize"
wait_for '[ "$(xterm_node | field n[\"window_rect\"][\"width\"])" != "$before" ]'
echo "window_rect after the resize request: $(xterm_node | field 'n["window_rect"]')"
check "floating window resized itself" "$(xterm_node | field 'n["window_rect"]["width"] < '"$before")" True
wait_for 'grep -q x11-renamed "$OUT/.x11-events"'
kill $events
check "title change is a window::title event" \
    "$(grep x11-renamed "$OUT/.x11-events" | head -1 | field 'n["change"] + " " + n["container"]["name"]')" "title x11-renamed"
rm -f "$OUT/.x11-events"

$M '[class="XTerm"] kill' >/dev/null
wait_for '[ -z "$(xterm_node)" ]'
check "kill closed the X11 window" "$(xterm_node)" ""
rm -f "$OUT/.x11-resize"

# X11 window icons from _NET_WM_ICON render in titlebars and update on property change.
$M 'workspace 2' >/dev/null
python3 /src/tests/e2e/x11_window.py icon-test --icon ff00ff >"$OUT/.x11-icon.id" &
icon_pid=$!
wait_for '[ -s "$OUT/.x11-icon.id" ]'
icon_xid=$(cat "$OUT/.x11-icon.id")
wait_for '$M -t get_tree | grep -q icon-test'
$M '[title="^icon-test$"] title_window_icon yes' >/dev/null
sleep 0.5
$A user-screenshot -o "$OUT/xwayland-icon-1.png" >/dev/null
box1=$(python3 /src/tests/e2e/png.py "$OUT/xwayland-icon-1.png" box ff00ff)
check "_NET_WM_ICON draws in titlebar (magenta box)" "$(echo "$box1" | grep -c '^[0-9]*,[0-9]* [1-9][0-9]*x[1-9][0-9]*$')" 1
python3 /src/tests/e2e/x11_window.py --set-icon "$icon_xid" 00ff00
sleep 0.5
$A user-screenshot -o "$OUT/xwayland-icon-2.png" >/dev/null
box2=$(python3 /src/tests/e2e/png.py "$OUT/xwayland-icon-2.png" box 00ff00)
check "_NET_WM_ICON updates dynamically (green box)" "$(echo "$box2" | grep -c '^[0-9]*,[0-9]* [1-9][0-9]*x[1-9][0-9]*$')" 1
# A withdrawn X11 window goes back where its frame was, as in i3 (i3/src/tree.c:231): mapped again (GTK shows a
# hidden dialog again), it asks for that place, not one moved by the border and titlebar.
icon_place() { # rect|geometry
    $M -t get_tree | python3 -c '
import json, sys
def find(n):
    if n["name"] == "icon-test":
        return n
    return next(filter(None, map(find, n["nodes"] + n["floating_nodes"])), None)
r = find(json.load(sys.stdin))[sys.argv[1]]
print(r["x"], r["y"])' "$1"
}
frame=$(icon_place rect)
python3 /src/tests/e2e/x11_window.py --withdraw "$icon_xid"
wait_for '! $M -t get_tree | grep -q icon-test'
python3 /src/tests/e2e/x11_window.py --map "$icon_xid"
wait_for '$M -t get_tree | grep -q icon-test'
check "a withdrawn X11 window asks for its frame's place when mapped again" "$(icon_place geometry)" "$frame"
kill "$icon_pid" 2>/dev/null
wait "$icon_pid" 2>/dev/null
rm -f "$OUT/.x11-icon.id"
$M 'workspace 1' >/dev/null

# Keyboard focus: type into an xterm in an agent session (its own Xwayland).
rm -f "$OUT/xwayland-typed.txt"
$A session start x11 >/dev/null
$A --session x11 launch "xterm -title agent-xterm" >/dev/null
sleep 3
$A --session x11 windows
$A --session x11 type "echo typed-into-x11 > $OUT/xwayland-typed.txt" >/dev/null
$A --session x11 key Return >/dev/null
sleep 1
check "keys reach a focused X11 window" "$(cat "$OUT/xwayland-typed.txt" 2>/dev/null)" typed-into-x11
$A --session x11 screenshot -o "$OUT/xwayland-agent.png" >/dev/null

# Override-redirect windows (xterm's ctrl+click menu) are drawn on top, at their own position.
$A --session x11 zoom 250 150 450 450 -o "$OUT/.menu-before.png" >/dev/null
$A --session x11 hold_key ctrl 3 >/dev/null &
hold=$!
sleep 0.5
$A --session x11 left_mouse_down 300 200 >/dev/null
sleep 1
$A --session x11 screenshot -o "$OUT/xwayland-menu.png" >/dev/null
$A --session x11 zoom 250 150 450 450 -o "$OUT/.menu-after.png" >/dev/null
$A --session x11 left_mouse_up 1000 600 >/dev/null
wait $hold
check "override-redirect menu is drawn" "$(cmp -s "$OUT/.menu-before.png" "$OUT/.menu-after.png" && echo same || echo changed)" changed
rm -f "$OUT/.menu-before.png" "$OUT/.menu-after.png"

# Clipboard both ways. Both terminals set it through OSC 52 and paste into `cat > FILE`. A Wayland client can
# only set the selection while it has keyboard focus, hence the sleep before foot's OSC 52; pasting is
# asynchronous, hence the sleep before Return.
rm -f "$OUT/.clip-wayland.txt" "$OUT/.clip-x11.txt"
$A --session x11 launch "xterm -xrm 'XTerm*allowWindowOps: true' -e sh -c \"printf '\\033]52;c;$(printf from-x11 | base64)\\a'; sleep 60\"" >/dev/null
sleep 2
$A --session x11 launch "foot sh -c 'cat > $OUT/.clip-wayland.txt'" >/dev/null
sleep 1.5
$A --session x11 key ctrl+shift+v >/dev/null
sleep 1
$A --session x11 key Return >/dev/null
sleep 0.5
check "X11 clipboard pastes into a Wayland app" "$(cat "$OUT/.clip-wayland.txt" 2>/dev/null)" from-x11
$A --session x11 launch "foot sh -c \"sleep 1; printf '\\033]52;c;$(printf from-wayland | base64)\\a'; sleep 60\"" >/dev/null
sleep 2.5
$A --session x11 launch "xterm -xrm 'XTerm*VT100.translations: #override Shift <Key>Insert: insert-selection(CLIPBOARD)' \
    -e sh -c 'cat > $OUT/.clip-x11.txt'" >/dev/null
sleep 2
$A --session x11 key shift+Insert >/dev/null
sleep 1
$A --session x11 key Return >/dev/null
sleep 0.5
check "Wayland clipboard pastes into an X11 app" "$(cat "$OUT/.clip-x11.txt" 2>/dev/null)" from-wayland
rm -f "$OUT/.clip-wayland.txt" "$OUT/.clip-x11.txt"
$A session stop x11 >/dev/null

echo "xwayland e2e: $failures failure(s)"
$M exit >/dev/null
