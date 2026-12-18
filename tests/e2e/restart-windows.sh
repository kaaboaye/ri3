#!/bin/sh
# An app's windows over restarts, under ri3-session: several of one app with icons (like Chromium) all come back in
# their places, and nothing the app answers ends it. The app is crates/ri3-bar/examples/restart_client.rs, which answers
# every size at once. run-all.sh also runs this under an older ri3-session, if target/e2e/old-ri3-session has one
# (restart-windows-old), as the developer's ri3-session is from their last login.
M=/src/target/debug/ri3-msg
C=/src/target/debug/examples/restart_client
LOG=/src/target/e2e/${1:-restart-windows}.log
work=$(mktemp -d /tmp/ri3-restart-windows.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
eventually() { # description want command…
    what=$1 want=$2
    shift 2
    for _ in $(seq 50); do [ "$("$@" 2>/dev/null)" = "$want" ] && break; sleep 0.1; done
    check "$what" "$("$@")" "$want"
}
SESSION=$(awk '{ print $4 }' "/proc/$PPID/stat")
ri3_pid() { pgrep -x ri3 -P "$SESSION"; }
restart() {
    old=$(ri3_pid)
    $M -q restart
    for _ in $(seq 100); do
        new=$(ri3_pid)
        [ -n "$new" ] && [ "$new" != "$old" ] && $M -t get_version >/dev/null 2>&1 && break
        sleep 0.1
    done
    # The keeper gives windows a second to come back; this is more.
    sleep 1.5
}
# The containers of the app's windows and their titles.
places() { $M -t get_tree | jq -c '[.. | objects | select(.app_id? == "restart_client") | [.id, .name]] | sort'; }
ready() { grep -c '^ready$' "$1"; }

# Three windows with icons. The keeper used to make the one with the last icon first, and ri3 took it for another.
$C one two three >"$work/three" 2>&1 &
eventually "three windows" 1 ready "$work/three"
before=$(places)
check "in three places" "$(echo "$before" | jq length)" 3
for time in first second; do
    restart
    check "$time restart: every window in its place" "$(places)" "$before"
done
check "none taken for a new one" "$(grep -c 'not expected app_id=Some("restart_client")' "$LOG")" 0

# One window gets a second size before another of the app gets its first: here because the hidden one comes back as a
# new window, which takes half of the first one's place. The keeper answered the second size for the app, and its
# answer to the first one ended the app.
$M -q 'workspace 2'
$C main hidden:spare >"$work/hidden" 2>&1 &
eventually "a window and a hidden one" 1 ready "$work/hidden"
restart
check "the app is still there" "$(grep -c disconnected "$work/hidden")" 0
check "with its window" "$($M -t get_tree | jq -c '[.. | objects | select(.name? == "main") | .name]')" '["main"]'
if [ "${1:-restart-windows}" = restart-windows ]; then
    check "the hidden window stays hidden" "$($M -t get_tree | jq -c '[.. | objects | select(.name? == "spare") | .name]')" '[]'
fi
check "the other app too" "$(grep -c disconnected "$work/three")" 0

rm -rf "$work"
echo "== $fails failures"
$M -q exit
