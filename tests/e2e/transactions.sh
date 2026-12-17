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

echo "== $fails failures"
$M exit >/dev/null
