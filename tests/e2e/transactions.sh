#!/bin/sh
# Layout changes are atomic: while a window has not drawn its new size, the old layout stays on screen. Not for long,
# though, and a window that was slow once is not waited for again until it is quick.
# Needs RI3_LAYOUT_TIMEOUT_MS=2000, so the script can look at the screen while a layout waits.
M=/src/target/debug/ri3-msg
SHOT=/src/target/e2e/transactions.png
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# Where the focused (right) window's titlebar starts on screen, by its background color.
split() {
    /src/target/debug/ri3-agent user-screenshot -o $SHOT >/dev/null
    python3 /src/tests/e2e/png.py $SHOT row 18 285577
}

pixel() { # X Y, after `split`
    python3 /src/tests/e2e/png.py $SHOT "$1" "$2"
}

foot -T left sh -c 'exec sleep 60' &
LEFT=$!
sleep 1
foot -T right sh -c 'exec sleep 60' &
sleep 1
check "two windows side by side" "$(split)" 641

# The left window hangs: the layout must not change, not even for the right one, which could draw at once.
kill -STOP $LEFT
$M 'resize set width 75 ppt' >/dev/null
sleep 0.7
check "the old layout stays while a window hangs" "$(split)" 641
kill -CONT $LEFT
sleep 0.5
check "then both windows change together" "$(split)" 321

kill -STOP $LEFT
$M 'resize set width 50 ppt' >/dev/null
sleep 2.5
check "a hung window only delays the layout until the timeout" "$(split)" 641
kill -CONT $LEFT
sleep 0.5

# It is not waited for the next time. What it has drawn is cut off at its place…
kill -STOP $LEFT
$M 'resize set width 75 ppt' >/dev/null
sleep 0.4
check "a window that was slow is not waited for" "$(split)" 321
check "its old contents do not reach over the borders" "$(pixel 317 400) $(pixel 319 400) $(pixel 321 400)" "242424 222222 285577"
# … or continued where it has become larger.
$M 'resize set width 25 ppt' >/dev/null
sleep 0.4
check "nor does it when it grows" "$(split)" 961
check "its edge fills the rest of its place" "$(pixel 800 400) $(pixel 957 715)" "242424 242424"
kill -CONT $LEFT
sleep 0.5

# It draws this quickly, so it is waited for again.
$M 'resize set width 50 ppt' >/dev/null
sleep 0.5

# A window closes while the one that takes its place hangs: its last contents stay until the layout changes.
kill -STOP $LEFT
$M '[title="right"] kill' >/dev/null
sleep 0.7
split >/dev/null
check "a closed window stays visible until its place is taken" "$(pixel 960 400)" 242424
kill -CONT $LEFT
sleep 0.5
check "then the other window has the whole screen" "$(split)" 1

foot -T third sh -c 'exec sleep 60' &
sleep 1
kill -STOP $LEFT
$M 'resize set width 75 ppt' >/dev/null
kill -KILL $LEFT
sleep 0.7
check "a window that is gone is not waited for" "$(split)" 1

# A new window's first picture waits for a hung window, but not its turn to draw the next one (its frame callback), so
# what it draws meanwhile is shown with the layout.
foot -T hung sh -c 'exec sleep 60' &
HUNG=$!
sleep 1
kill -STOP $HUNG
AHEAD_LOG=/src/target/e2e/transactions-ahead.log
WAYLAND_DEBUG=client foot -T ahead sh -c 'exec sleep 60' 2>$AHEAD_LOG &
sleep 0.7
check "a new window waits for a hung one" "$(split)" 641
# Whether a frame callback the window asked for was answered, by the ids in its protocol log.
answered=$(awk '/wl_surface#[0-9]+\.frame\(new id wl_callback#/ { match($0, /wl_callback#[0-9]+/); asked[substr($0, RSTART, RLENGTH)] = 1 }
    /wl_callback#[0-9]+\.done/ { match($0, /wl_callback#[0-9]+/); if (substr($0, RSTART, RLENGTH) in asked) { print "yes"; exit } }' $AHEAD_LOG)
check "but may draw ahead meanwhile" "${answered:-no}" yes
kill -CONT $HUNG
sleep 0.5
check "then it is shown" "$(split)" 854

# A new window that takes longer with its first picture than the layout waits: its place shows client.background
# (transactions.config), not nothing, until the picture comes; the next window of the same app what that one showed.
slow_window() { # waits until the window is managed, and until the layout stopped waiting for its first picture
    python3 /src/tests/perf/slow_client.py 3000 &
    SLOW=$!
    for _ in $(seq 100); do $M -t get_tree | grep -q '"name":"slow"' && break; sleep 0.1; done
    sleep 2.5
    split >/dev/null
}
slow_window
check "a new window that has not drawn yet shows client.background" "$(pixel 1100 400)" 123456
sleep 2
split >/dev/null
check "until it has drawn" "$([ "$(pixel 1100 400)" != 123456 ] && echo drawn)" drawn
kill $SLOW
sleep 0.5
slow_window
check "the next window of that app shows what the last one did" "$(pixel 1100 400)" 223860
kill $SLOW
sleep 0.5

# A new window that draws ahead while its layout waits for a hung one gets the shared memory buffer of its first
# picture back before that turn, and draws the next picture into the same buffer instead of taking new memory for it
# (GTK 3 a new pool, foot a second buffer).
kill -STOP $HUNG
check "draws ahead into the buffer of its first picture" "$(timeout 10 /src/target/debug/examples/protocols_client reuse reuse 1 | xargs)" reused
kill -CONT $HUNG

# A floating window that rounds the size it is given to whole characters (foot) is laid out once for `floating enable`
# and told its size once: its container takes the size it drew, which it is not told again.
configures() { grep -c 'xdg_toplevel#[0-9]*\.configure(' $AHEAD_LOG; }
told() { grep -o 'xdg_toplevel#[0-9]*\.configure([0-9]*, [0-9]*' $AHEAD_LOG | tail -1 | sed 's/.*(//; s/, /x/'; }
drew() { grep -o 'set_window_geometry(0, 0, [0-9]*, [0-9]*' $AHEAD_LOG | tail -1 | sed 's/.*0, 0, //; s/, /x/'; }
# The size of its window in the tree, or with an argument (WxH) what `resize set` gives its window that size.
placed() {
    $M -t get_tree | python3 -c '
import json, sys
def find(n, parent=None):
    if n.get("name") == "ahead": return n, parent
    for c in n.get("nodes", []) + n.get("floating_nodes", []):
        found = find(c, n)
        if found: return found
w, fc = find(json.load(sys.stdin))
r = w["window_rect"]
if len(sys.argv) < 2:
    print("%dx%d" % (r["width"], r["height"]))
else:
    width, height = map(int, sys.argv[1].split("x"))
    print("%d px %d px" % (width + fc["rect"]["width"] - r["width"], height + fc["rect"]["height"] - r["height"]))
' "$@"
}
$M '[title="^ahead$"] focus' >/dev/null
sleep 0.2
before=$(configures)
$M -t timings clear >/dev/null
$M 'floating enable' >/dev/null
sleep 0.3
check "floating enable is one change of the layout" "$($M -t timings | python3 -c 'import json, sys; print([c["cause"] for c in json.load(sys.stdin)])')" "['floating enable']"
check "a terminal is told its floating size once" "$(($(configures) - before))" 1
asked=$(told)
check "and rounds it" "$([ "$(drew)" != "$asked" ] && echo rounded)" rounded
check "its container takes the size it drew" "$(placed)" "$(drew)"
# Given the size it was told before again, which it does not have, it is told that again, and its container follows what
# it draws as before.
before=$(configures)
$M "resize set $(placed "$asked")" >/dev/null
sleep 0.3
check "the size it was told before is told again" "$(($(configures) - before)) $(told)" "1 $asked"
check "and its container follows what it drew" "$(placed)" "$(drew)"

# A window made floating without the focus is told only that. Once nobody sees it (another workspace), a layout that
# changes nothing for the windows nobody sees tells them nothing: debug builds check that it has nothing to tell them.
foot -T unfocused sh -c 'exec sleep 60' &
sleep 1
$M '[title="^hung$"] focus' >/dev/null
$M '[title="^unfocused$"] floating enable' >/dev/null
sleep 0.3
$M 'workspace 5' >/dev/null
sleep 0.3
foot -T elsewhere sh -c 'exec sleep 60' &
sleep 1
check "a floating window nobody sees has nothing more to be told" "$($M -t get_version >/dev/null 2>&1 && echo nothing)" nothing

# A window may destroy a buffer as soon as it has it back. Where the GPU draws, a window's new size that its layout
# holds back is copied while the layout waits for a hung window, and its buffer goes back at once; where the processor
# draws, when the layout is shown (`Backend::copies_new_sizes_early`). It is not on the screen before the layout, but
# with it, also from a buffer destroyed meanwhile, and the window keeps its place in the tree. The window draws its
# first size in 336699, every later one in 993366.
[ "${RI3_E2E_BACKEND:-headless}" = headless-gpu ] && early=back || early=held
con_of() { # the id of the container of the window with this title
    $M -t get_tree | python3 -c 'import json, sys
def find(node):
    if node.get("name") == sys.argv[1]:
        print(node["id"]); sys.exit()
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        find(child)
find(json.load(sys.stdin))' "$1"
}
$M 'workspace 9' >/dev/null
foot -T hung2 sh -c 'exec sleep 60' &
HUNG2=$!
sleep 1
DESTROYING_LOG=/src/target/e2e/transactions-destroying.log
python3 /src/tests/e2e/destroying_client.py destroying 336699 993366 >$DESTROYING_LOG &
sleep 1
con=$(con_of destroying)
split >/dev/null
check "a window that destroys its buffers as they go back" "$(pixel 1000 400)" 336699
kill -STOP $HUNG2
$M 'resize set width 75 ppt' >/dev/null
sleep 0.5
new_size=$(grep drew $DESTROYING_LOG | tail -1 | cut -d' ' -f2)
check "its new size goes back while the layout waits, if the GPU draws" "$(grep -qx "destroyed $new_size" $DESTROYING_LOG && echo back || echo held)" $early
check "but what it shows stays until the layout is shown" "$(split) $(pixel 1000 400)" "641 336699"
kill -CONT $HUNG2
sleep 0.5
check "then it shows the new size" "$(split) $(pixel 500 400) $(con_of destroying)" "321 993366 $con"

echo "== $fails failures"
$M exit >/dev/null
