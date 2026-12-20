#!/bin/sh
# A window hands over buffers its GPU has not finished: ri3 keeps showing the previous ones, also when the buffer
# is the window's part of a new layout. Needs the headless-gpu backend and RI3_LAYOUT_TIMEOUT_MS=2000.
M=/src/target/debug/ri3-msg
SHOT=/src/target/e2e/fences.png
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
shot() { sleep 0.4; /src/target/debug/ri3-agent user-screenshot -o $SHOT >/dev/null; }
pixel() { python3 /src/tests/e2e/png.py $SHOT "$1" 400; }
split() { python3 /src/tests/e2e/png.py $SHOT row 18 285577; } # where the focused (right) window's titlebar starts

work=$(mktemp -d)
mkfifo "$work/cmd"
foot -T left sh -c 'exec sleep 60' &
LEFT=$!
sleep 1
/src/target/debug/examples/gpu_client gpu <"$work/cmd" >"$work/out" &
exec 3>"$work/cmd"
sleep 1
shot
check "a GPU window" "$(pixel 960)" cc0000

echo hold >&3; echo "color 0000cc" >&3
shot
check "the last finished buffer stays while the next one is drawn" "$(pixel 960)" cc0000
echo go >&3
shot
check "then the new one shows" "$(pixel 960)" 0000cc

echo hold >&3
$M 'resize set width 75 ppt' >/dev/null
shot
check "a layout waits for the GPU" "$(split)" 641
echo go >&3
shot
check "and appears once it finished" "$(split)" 321
check "with the window at its new size" "$(tail -n1 "$work/out" | cut -dx -f1)" "drew 956"

# How long the GPU held the window above is how long this script took to look, on a busy machine longer than the
# timeout: then the window counts as slow, rightly, and the next layout would not wait for it. Answering quickly makes
# it a window that is waited for again, whatever the machine.
$M 'resize set width 60 ppt' >/dev/null
$M 'resize set width 75 ppt' >/dev/null
shot
check "quick again" "$(split)" 321

# A GPU that takes too long does not block the layout forever.
echo hold >&3
$M 'resize set width 50 ppt' >/dev/null
shot
check "a new layout waits again" "$(split)" 321
sleep 2
shot
check "but not longer than the timeout" "$(split)" 641
echo go >&3
shot
echo released >&3
sleep 0.2
check "all buffers but the last came back" "$(awk '/^drew/ { n++ } /^released/ { print $4 - $2, n - $4 }' "$work/out")" "1 0"

# A closing dmabuf window keeps its last contents while the remaining window has not redrawn yet.
kill -STOP $LEFT
$M '[title="gpu"] kill' >/dev/null
shot
check "a closed GPU window stays visible until its place is taken" "$(pixel 960)" 0000cc
check "no wrong-device texture warning" "$(grep -c 'import for wrong devices' /src/target/e2e/fences.log)" 0
kill -CONT $LEFT

echo "== $fails failures"
rm -rf "$work"
$M exit >/dev/null
