#!/bin/sh
# A change of focus is shown once the windows drew it, so that its first frame has it complete. A window that does not
# answer delays that only until the deadline and is not waited for the next times, until it was quick three times in a
# row. Runs as an agent session, for the pointer.
# Needs RI3_FOCUS_WAIT_MS=3000 and RI3_LAYOUT_TIMEOUT_MS=4000, so the script can look at the screen while the focus
# waits.
A="/src/target/debug/ri3-agent --session focus"
M=/src/target/debug/ri3-msg
SHOT=/src/target/e2e/focus.png
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
# Where the focused window's titlebar starts on screen, by its background color: 1 left, 641 right.
focused() {
    /src/target/debug/ri3-agent user-screenshot -o $SHOT >/dev/null
    python3 /src/tests/e2e/png.py $SHOT row 18 285577
}
# The windows ri3 waited for in the last change, and whether each had drawn by then.
waited() {
    $M -t timings | python3 -c 'import json, sys
c = json.load(sys.stdin)[-1]
print(" ".join(w["window"].split("#")[0] + ("+" if (w["drew"] or 1e9) <= c.get("shown", 0) else "-") for w in c.get("windows", [])))'
}

foot -T left sh -c 'exec sleep 60' &
LEFT=$!
sleep 1
foot -T right sh -c 'exec sleep 60' &
RIGHT=$!
sleep 1
check "the right window has the focus" "$(focused)" 641

$M 'focus left' >/dev/null
sleep 0.3
check "the focus moves at once when both windows draw it" "$(focused)" 1
check "and both were in the first frame" "$(waited)" "foot+ foot+"

# The right window hangs: the new focus is not shown before it drew it, but not later than the deadline.
kill -STOP $RIGHT
$M 'focus right' >/dev/null
sleep 0.5
check "the old focus stays while a window draws the new one" "$(focused)" 1
sleep 3
check "until the deadline" "$(focused)" 641
kill -CONT $RIGHT
sleep 1

# It is not waited for the next time.
kill -STOP $RIGHT
$M 'focus left' >/dev/null
sleep 0.3
check "a window that was slow is not waited for" "$(focused)" 1
kill -CONT $RIGHT
sleep 1

# Once it could, it answered that well within the time it could have been waited for. Twice more, and it is waited for
# again.
$M 'focus right' >/dev/null
sleep 0.5
$M 'focus left' >/dev/null
sleep 0.5
kill -STOP $RIGHT
$M 'focus right' >/dev/null
sleep 0.5
check "once quick again, it is waited for again" "$(focused)" 1
kill -CONT $RIGHT
sleep 1
check "and then the focus moves" "$(focused)" 641

# The pointer does not wait: using it shows the new focus at once, so that it meets the windows the user means.
kill -STOP $RIGHT
$M 'focus left' >/dev/null
sleep 0.5
check "the new focus waits for the window" "$(focused)" 641
$A mouse_move 600 400 >/dev/null
sleep 0.3
check "but not when the pointer moves" "$(focused)" 1
kill -CONT $RIGHT
sleep 1

kill $LEFT $RIGHT
sleep 0.5

# The same for X11 windows through Xwayland: focus waits for them to redraw, times out once if one hangs, skips it
# while slow, and waits again once it has answered quickly three times in a row.
xterm -T xleft -e sh -c 'exec sleep 60' &
XLEFT=$!
sleep 1
xterm -T xright -e sh -c 'exec sleep 60' &
XRIGHT=$!
sleep 1
check "the right X11 window has the focus" "$(focused)" 641

$M 'focus left' >/dev/null
sleep 0.3
check "X11 focus moves at once when both windows draw it" "$(focused)" 1
check "and both X11 windows were in the first frame" "$(waited)" "XTerm+ XTerm+"

kill -STOP $XRIGHT
$M 'focus right' >/dev/null
sleep 0.5
check "the old focus stays while an X11 window draws the new one" "$(focused)" 1
sleep 3
check "until the deadline (X11)" "$(focused)" 641
kill -CONT $XRIGHT
sleep 1

kill -STOP $XRIGHT
$M 'focus left' >/dev/null
sleep 0.3
check "an X11 window that was slow is not waited for" "$(focused)" 1
kill -CONT $XRIGHT
sleep 1

$M 'focus right' >/dev/null
sleep 0.5
$M 'focus left' >/dev/null
sleep 0.5
kill -STOP $XRIGHT
$M 'focus right' >/dev/null
sleep 0.5
check "once quick again, an X11 window is waited for again" "$(focused)" 1
kill -CONT $XRIGHT
sleep 1
check "and then the X11 focus moves" "$(focused)" 641

kill $XLEFT $XRIGHT
sleep 0.3

# Hidden windows (background tabs and other workspaces) must not stay Activated.
LOG_A=/src/target/e2e/focus-a.log
LOG_B=/src/target/e2e/focus-b.log
/src/target/debug/examples/test_client activated A >"$LOG_A" &
CLIENT_A=$!
sleep 0.5
/src/target/debug/examples/test_client activated B >"$LOG_B" &
CLIENT_B=$!
sleep 0.5
# On a full run the client can finish its first configure after the fixed sleep.
# Wait for both initial states before testing changes of focus.
for _ in $(seq 100); do
    grep -qE '^(activated|inactive)$' "$LOG_A" && grep -qE '^(activated|inactive)$' "$LOG_B" && break
    sleep 0.05
done
last() { grep -E '^(activated|inactive)$' "$1" | tail -n 1; }
check "side-by-side: focused window is activated" "$(last "$LOG_B")" "activated"
check "side-by-side: unfocused window is inactive" "$(last "$LOG_A")" "inactive"

$M 'layout tabbed' >/dev/null
sleep 0.5
check "tabbed: visible tab is activated" "$(last "$LOG_B")" "activated"
check "tabbed: resized background tab stays inactive" "$(last "$LOG_A")" "inactive"

$M 'focus left' >/dev/null
sleep 0.5
check "switch tab: newly visible tab is activated" "$(last "$LOG_A")" "activated"
check "switch tab: hidden background tab becomes inactive" "$(last "$LOG_B")" "inactive"

$M 'workspace 2' >/dev/null
sleep 0.5
check "hidden workspace: window becomes inactive" "$(last "$LOG_A")" "inactive"
check "hidden workspace: background tab stays inactive" "$(last "$LOG_B")" "inactive"

$M 'workspace 1' >/dev/null
sleep 0.5
check "return to workspace: focused tab is activated again" "$(last "$LOG_A")" "activated"
check "return to workspace: background tab stays inactive" "$(last "$LOG_B")" "inactive"

$M 'workspace 2; [title="^B$"] focus prev sibling' >/dev/null
sleep 0.5
check "IPC focus follows the sibling" "$($M -t get_tree | jq -r '.. | objects | select(.focused == true) | .name')" A
check "workspace stays hidden" "$($M -t get_workspaces | jq -r '.[] | select(.name == "1") | .visible')" false
$A key z >/dev/null
sleep 0.3
check "the hidden sibling gets no key" "$(grep -c '^key z' "$LOG_A")" 0

kill $CLIENT_A $CLIENT_B
echo "== $fails failures"
$M exit >/dev/null
