#!/bin/sh
# immediate_resize enabled: a layout is shown at once, as on X11, also while a window has not drawn its new size. Its old
# contents are cut off at its place, or its background fills the rest. Only a new window is waited for, and the next
# layout waits until the windows drew the one before (or the time is up), so that a border dragged with the mouse asks
# a window for a new size only once it has drawn the last one.
# Needs RI3_LAYOUT_TIMEOUT_MS=4000, so that waiting would show, also on a busy machine.
M=/src/target/debug/ri3-msg
SHOT=/src/target/e2e/immediate-resize.png
NEXT=/src/target/e2e/immediate-resize-next.png
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
shot() { /src/target/debug/ri3-agent user-screenshot -o "$1" >/dev/null; }
# Where the focused (right) window's titlebar starts in a picture, by its background color.
row() { python3 /src/tests/e2e/png.py "$1" row 18 285577; }
# The same on the screen now.
split() {
    shot $SHOT
    row $SHOT
}

pixel() { # X Y, after `split`
    python3 /src/tests/e2e/png.py $SHOT "$1" "$2"
}

# A new window is waited for, up to the 4 s: on a busy machine foot took longer than the second this paused. The left
# one, which is stopped below, has to be there before the right one starts.
foot -T left sh -c 'exec sleep 60' &
LEFT=$!
for _ in $(seq 40); do [ "$(split)" = 1 ] && break; sleep 0.2; done
foot -T right sh -c 'exec sleep 60' &
for _ in $(seq 40); do [ "$(split)" = 641 ] && break; sleep 0.2; done
check "two windows side by side" "$(split)" 641

kill -STOP $LEFT
$M 'resize set width 75 ppt' >/dev/null
start=$(date +%s%3N)
sleep 0.3
shot $SHOT
# The next one at once, and the pictures read after it: the hung window is waited for at most 4 s from the first one,
# and reading a picture takes a quarter of a second here, much more on a busy machine.
$M 'resize set width 25 ppt' >/dev/null
sleep 0.3
shot $NEXT
shown=$(date +%s%3N)
check "the layout does not wait for a hung window" "$(row $SHOT)" 321
check "its old contents are cut off at its place" "$(pixel 317 400) $(pixel 319 400) $(pixel 321 400)" "242424 222222 285577"
check "the next layout waits for it to draw the one before" "$(row $NEXT)" 321
echo "     the second picture $((shown - start)) ms after the first resize, reading them $(($(date +%s%3N) - shown)) ms" >&2
sleep 4
check "but not longer than a layout waits for a window" "$(split)" 961
check "its background fills the rest of its place" "$(pixel 800 400) $(pixel 957 715)" "242424 242424"
$M 'resize set width 30 ppt' >/dev/null
sleep 0.3
check "a window that was too slow is not waited for any more" "$(split)" 897
kill -CONT $LEFT
sleep 0.5
$M 'resize set width 50 ppt' >/dev/null
sleep 0.5
check "then it draws itself" "$(split)" 641

kill -STOP $LEFT
foot -T new sh -c 'exec sleep 60' &
sleep 0.7
check "a new window is shown with its first picture, while the hung one is not waited for" "$(split)" 854
kill -CONT $LEFT

echo "== $fails failures"
$M exit >/dev/null
