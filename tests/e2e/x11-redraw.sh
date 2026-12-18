#!/bin/sh
# An X11 app without _NET_WM_SYNC_REQUEST (xterm) draws a new size only after the X server showed the window at that
# size with its background in the new part, and often in more than one picture (it clears its window, then draws its
# text). ri3 holds back Xwayland's commits of it meanwhile (_XWAYLAND_ALLOW_COMMITS), so that the first frame of a
# change has what the app drew, not the X server's picture with the app's a frame later. An app that does not draw
# holds a change back only for as long as commits are held.
# Needs RI3_X11_HOLD_MS=300, RI3_FOCUS_WAIT_MS=3000 and RI3_LAYOUT_TIMEOUT_MS=4000, so that a busy machine does not
# make xterm late, and RI3_HEADLESS_RECORD for the frames.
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
# The frames ri3 drew since `since` that differ from the one before.
frames_since() {
    python3 - "$REC" "$1" <<'PY'
import sys
sys.path.insert(0, "/src/tests/visual")
from analyze import Recording
print(sum(1 for at in Recording(sys.argv[1]).times if at >= int(sys.argv[2])))
PY
}
# Whether the last change was shown within a second.
shown_soon() {
    $M -t timings | python3 -c 'import json, sys; print("yes" if json.load(sys.stdin)[-1].get("shown", 1e9) < 1000 else "no")'
}
# Runs a command and counts the frames it made.
look() { # description command…
    description=$1
    shift
    : >"$REC"
    since=$($F now)
    "$@" >/dev/null
    sleep 0.8
    check "$description: one frame, with what xterm drew" "$(frames_since "$since")" 1
}
text="seq -s ' ' 3000; exec sleep 120"

foot sh -c "$text" &
wait_windows 1
xterm -title xterm-x11 -bg 'rgb:3a/2a/1d' -fg 'rgb:dd/dd/dd' -e sh -c "$text" &
XTERM=$!
wait_windows 2
sleep 1
if [ ! -s "$REC" ]; then
    echo "ok   nothing to look at: only a ri3 that draws with the CPU records its frames"
    kill $XTERM
    $M exit >/dev/null
    exit
fi

for command in 'layout toggle split' 'layout toggle split' 'resize set width 70 ppt' 'layout tabbed' 'layout splith' \
    'floating enable' 'floating disable'; do
    look "$command" $M "$command"
done
open_xterm() {
    xterm -title xterm-new -bg 'rgb:3a/2a/1d' -fg 'rgb:dd/dd/dd' -e sh -c "$text" &
    NEW=$!
    i=0
    while [ "$(windows)" != 3 ] && [ $i -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
}
look "a new xterm" open_xterm
kill $NEW
wait_windows 2
sleep 0.5

# xterm stops: its commits are held back only as long as they may be, then the X server's picture of it is shown.
kill -STOP $XTERM
: >"$REC"
since=$($F now)
$M 'resize set width 60 ppt' >/dev/null
sleep 0.8
check "an X11 app that does not draw holds the change back only briefly" "$(shown_soon)" yes
check "and it comes in one frame" "$(frames_since "$since")" 1
kill -CONT $XTERM
sleep 0.5

kill $XTERM
rm -f "$REC"
echo "== $fails failures"
$M exit >/dev/null
