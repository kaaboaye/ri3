#!/bin/sh
# A window that draws a margin around its geometry for its shadow, as Chromium does (10 px, also when tiled), on the
# monitor right of another one. It is on the monitor its place is on, and only there: that is what it is told
# (wl_surface.enter and leave), and nothing of it is drawn on the monitor next to it. Also not for the frames where a
# layout that stopped waiting for it shows its buffer from before in its new place, which reaches 10 px over the edge
# of the monitor when it goes fullscreen. ri3 records every frame (see run-all.sh).
M=/src/target/debug/ri3-msg
T=/src/target/debug/examples/test_client
REC="$RI3_HEADLESS_RECORD/HEADLESS-1.rec"
DIR=$(mktemp -d /dev/shm/ri3-shadow.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
tree() { $M -t get_tree | python3 /src/tests/e2e/places.py; }
run() { $M "$1" >/dev/null; }
# What the window said since the last look, in one line: the sizes it was given (`<w>x<h>`, ` fullscreen` if it is told
# so) and the outputs it entered and left.
news() { # [seconds to wait first]
    sleep "${1:-0.6}"
    seen=$(cat "$DIR/seen")
    all=$(wc -l <"$DIR/said")
    echo "$all" >"$DIR/seen"
    head -n "$all" "$DIR/said" | tail -n +$((seen + 1)) | tr '\n' ','
}
# Only the outputs it entered and left since the last look, sorted: one refresh goes through the outputs in its order.
outputs() { news "$@" | tr ',' '\n' | grep -E '^(enter|leave) ' | sort | tr '\n' ','; }
# The frames HEADLESS-1 showed that have pixels of the window's margin (opaque magenta) in them.
magenta() {
    python3 - "$REC" <<'EOF'
import sys
sys.path.insert(0, "/src/tests/visual")
from analyze import Recording, mask_of
recording = Recording(sys.argv[1])
found = [i for i in range(len(recording.times)) if mask_of(recording.image(i), (255, 0, 255)).getbbox()]
print(f"{len(found)} of {len(recording.times)}")
EOF
}

run 'workspace 3'
foot -T left sh -c 'exec sleep 120' &
for _ in $(seq 50); do tree | grep -q left && break; sleep 0.1; done
mkfifo "$DIR/orders"
echo 0 >"$DIR/seen"
: >"$DIR/said"
# It is later with its first picture than its layout waits, as Chromium is as it starts: the layout shows it without one.
$T shadow client 300 <"$DIR/orders" >>"$DIR/said" &
exec 3>"$DIR/orders"
for _ in $(seq 50); do tree | grep -q client && break; sleep 0.1; done
check "a window right of another one on the right monitor" "$(tree)" "3: left client*"
# It is told its monitor before its first picture, so that it draws that at the monitor's scale, and keeps it.
check "is on the right monitor from the start, and only there" "$(outputs 1)" "enter HEADLESS-2,"
echo "slow 0" >&3

# Going fullscreen, the window answers later than the layout waits (Chromium on a busy desktop): its buffer from before,
# with the margin, is shown at the left edge of the monitor until then.
echo "slow 300" >&3
echo enter >&3
check "going fullscreen late" "$(news 1)" "1280x720 fullscreen,"
check "covers the right monitor" "$(tree)" "3: left client*(1280x720+1280+0)"
echo leave >&3
check "and back, as late" "$(outputs 1)" ""
echo "slow 0" >&3

# The `fullscreen` command leaves the window tiled, and Chromium keeps its margin then.
tile=$(grep -v ' ' "$DIR/said" | tail -n 1)
run '[title="^client$"] fullscreen toggle'
check "the command's fullscreen keeps the margin and the monitor" "$(news)" "1280x720,"
run '[title="^client$"] fullscreen toggle'
check "and back" "$(news)" "$tile,"

# At the left edge of the monitor, in a tile.
run '[title="^left$"] kill'
check "alone at the left edge of the right monitor" "$(outputs)" ""
check "where it is" "$(tree)" "3: client*"
if [ -s "$REC" ]; then
    check "nothing of it was drawn on the left monitor" "$(magenta | cut -d' ' -f1)" 0
else
    echo "ok   nothing to look at: only a ri3 that draws with the CPU records its frames"
fi

# At the right edge of the left monitor.
run '[title="^client$"] move container to output HEADLESS-1'
check "moved to the left monitor, it enters that and leaves the right one" "$(outputs)" "enter HEADLESS-1,leave HEADLESS-2,"
check "now alone on the left monitor" "$(tree | grep -o '1: client')" "1: client"
run '[title="^client$"] move container to output HEADLESS-2'
check "and back" "$(outputs)" "enter HEADLESS-2,leave HEADLESS-1,"

# A floating window is on every monitor it reaches over to.
run '[title="^client$"] floating enable, resize set 600 400, move absolute position 1000 100'
check "floating across both monitors, it is on both" "$(outputs)" "enter HEADLESS-1,"
run '[title="^client$"] move absolute position 1400 100'
check "and only on the right one once it is all there" "$(outputs)" "leave HEADLESS-1,"
# Its own pictures can take it off a monitor too: one that fits itself to its contents, smaller than its place.
run '[title="^client$"] move absolute position 1000 100'
check "across both again" "$(outputs)" "enter HEADLESS-1,"
echo "draw 600x400" >&3
check "a picture of the same size changes nothing" "$(outputs)" ""
echo "draw 200x400" >&3
check "a smaller one that ends on the left monitor leaves the right one" "$(outputs)" "leave HEADLESS-2,"

# Another window, later with its first picture, moved to the other monitor before it has one: it goes there at once,
# and its picture comes there.
$T shadow late 2000 </dev/null >"$DIR/late" &
for _ in $(seq 50); do tree | grep -q late && break; sleep 0.1; done
sleep 0.3
late() { grep -E '^(enter|leave) ' "$DIR/late" | tr '\n' ','; }
check "a late window opens on the right monitor" "$(late)" "enter HEADLESS-2,"
run '[title="^late$"] move container to output HEADLESS-1'
sleep 0.3
check "and goes to the left one before its picture" "$(late)" "enter HEADLESS-2,leave HEADLESS-2,enter HEADLESS-1,"
sleep 2
check "where its picture comes" "$(late)" "enter HEADLESS-2,leave HEADLESS-2,enter HEADLESS-1,"

exec 3>&-
run '[title="^late$"] kill'
run '[title="^client$"] kill'
run '[title="^left$"] kill'
sleep 0.5
echo "== $fails failures"
rm -rf "$DIR"
$M exit >/dev/null
