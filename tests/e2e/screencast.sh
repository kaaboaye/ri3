#!/bin/sh
# Screen casting a window group through xdg-desktop-portal and PipeWire, the way Chromium does it. Run it with
#
#     ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/screencast.sh
#
# Builds the developer's layout (a tabbed group on the left, a window on the right), asks the *frontend* portal
# for a screen cast with the test client (crates/ri3/examples/screencast_client.rs), picks the group through
# `ri3-msg -t screencast`, and checks the frames while the group changes: tab switch, windows moved in and out,
# its workspace hidden, the group resized. Then an output cast with persist_mode, restored without asking.
# The frames land in target/e2e/screencast-*.png. run-all.sh runs it with RI3_CAST_FRAME_ON_PAUSE=1: whenever the
# stream gets a new size, ri3 sends a frame just as the consumer paused it, which a busy machine does now and then.
# PipeWire kept that frame across the new buffers and sent it first, naming a buffer ri3 never filled (2026-12-22).
set -u

msg=$BIN/ri3-msg
client=$BIN/examples/screencast_client
gpu=false
# On the GPU frames stay there: ri3 draws into buffers the consumer reads without a copy.
[ "${RI3_E2E_BACKEND:-headless}" = headless-gpu ] && client="$client --dmabuf" gpu=true
out=/src/target/e2e
work=$(mktemp -d /tmp/ri3-screencast-work.XXXXXX)
failures=0
fail() { echo "FAIL: $*"; failures=$((failures + 1)); }
pass() { echo "ok: $*"; }

finish() {
    exec 3>&- 2>/dev/null
    # A frame ri3 could not draw reaches the app as a buffer marked corrupted, which it skips: only ri3's log tells.
    unsent=$(grep -E 'screen cast frame failed|screen cast: no buffer' "$out/screencast-ri3.log" 2>/dev/null | sed 's/.* WARN //')
    [ -z "$unsent" ] || fail "ri3 could not draw or allocate frames of a cast: $unsent"
    waiting=$(grep -c 'still waiting to go out' "$out/screencast-ri3.log")
    echo "frames still waiting when a stream got new buffers: $waiting"
    rm -rf "$work"
    if [ "$failures" -eq 0 ]; then echo "screencast: all checks passed"; else echo "screencast: $failures check(s) failed"; fi
    exit 0
}

# Waits up to $2 tenths of a second for the shell condition $1.
wait_for() {
    n=0
    while ! eval "$1" >/dev/null 2>&1; do
        n=$((n + 1))
        [ "$n" -ge "$2" ] && return 1
        sleep 0.1
    done
}

con_of_class() { # the container of the window with this class
    $msg -t get_tree | jq -r --arg c "$1" '.. | objects | select(.window_properties?.class == $c) | .id' | head -n1
}

open_foot() { # class background command…
    class=$1 bg=$2
    shift 2
    foot --app-id="$class" -o "colors-dark.background=$bg" -o colors-dark.foreground=ffffff "$@" >/dev/null 2>&1 &
    wait_for "[ -n \"\$(con_of_class $class)\" ]" 100 || fail "window $class did not open"
}

# Whether the client still runs (a zombie, not yet waited for, does not).
client_alive() {
    kill -0 "$client_pid" 2>/dev/null && ! grep -qs '^State:[[:space:]]*Z' "/proc/$client_pid/status"
}

# The client ended on its own (it could not read a frame, or crashed): what follows cannot be checked.
client_gone() {
    wait "$client_pid"
    fail "the client ended with $?: $(grep '^error' "$work/client.out" || tail -n3 "$out/screencast-client.log")"
    finish
}

# Sends the client a command. A write to a client that has ended kills the writer (SIGPIPE): a subshell, not the
# script, which says then why the client ended (it ended without a word on 2026-12-22).
tell_client() { (echo "$1" >&3) 2>/dev/null; }

# Ends the client and checks that it read every frame.
quit_client() {
    tell_client quit
    exec 3>&-
    wait_for "grep -q '^closed' $work/client.out" 50 || fail "the client did not close"
    wait "$client_pid" || fail "the client ended with $?: $(grep '^error' "$work/client.out")"
}

snap() { # name → saves the latest frame; sets size, color (the most common one) and frames
    answers=$(grep -c "^snap $1 " "$work/client.out")
    tell_client "snap $1"
    wait_for "[ \$(grep -c '^snap $1 ' $work/client.out) -gt $answers ] || ! client_alive" 50
    client_alive || client_gone
    [ "$(grep -c "^snap $1 " "$work/client.out")" -gt "$answers" ] || { size=none color=none frames=0; return; }
    line=$(grep "^snap $1 " "$work/client.out" | tail -n1)
    size=$(echo "$line" | cut -d' ' -f3)
    color=$(echo "$line" | sed -n 's/.* top=\([0-9a-f]*\):.*/\1/p')
    frames=$(echo "$line" | sed -n 's/.* frames=\([0-9]*\) .*/\1/p')
}

expect() { # name size color message: waits until the stream shows that
    for _ in $(seq 30); do
        snap "$1"
        [ "$size" = "$2" ] && [ "$color" = "$3" ] && { pass "$4 ($size, $frames frames so far)"; return; }
        sleep 0.1
    done
    fail "$4: got $size $color, expected $2 $3"
}

frames_during() { # seconds → how many frames arrive meanwhile
    snap count; before=$frames
    sleep "$1"
    snap count
    frames=$((frames - before))
}

ri3_pid=$(pgrep -o -f '^/[^ ]*/ri3 --backend headless.*with-portal.sh inside - .*screencast.sh')
cpu_during() { # seconds → CPU use of ri3, % of one core
    a=$(awk '{print $14 + $15}' "/proc/$ri3_pid/stat")
    sleep "$1"
    b=$(awk '{print $14 + $15}' "/proc/$ri3_pid/stat")
    awk -v d=$((b - a)) -v s="$1" -v hz="$(getconf CLK_TCK)" 'BEGIN { printf "%.1f", d * 100 / (s * hz) }'
}

echo "portal source types: $(gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get \
    org.freedesktop.portal.ScreenCast AvailableSourceTypes)"

# Direct calls to the backend from another D-Bus client (not xdg-desktop-portal) must be rejected.
direct_denied() {
    err=$("$@" 2>&1)
    rc=$?
    [ "$rc" -ne 0 ] && echo "$err" | grep -q 'AccessDenied'
}
direct_denied gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.impl.portal.ScreenCast.CreateSession \
    /org/freedesktop/portal/desktop/request/rogue/r1 /org/freedesktop/portal/desktop/session/rogue/s1 org.rogue.App "{}" \
    && pass "direct ScreenCast.CreateSession from non-frontend rejected" \
    || fail "direct ScreenCast.CreateSession was not rejected with AccessDenied"
direct_denied gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.impl.portal.Screenshot.Screenshot \
    /org/freedesktop/portal/desktop/request/rogue/r2 org.rogue.App "" "{}" \
    && pass "direct Screenshot.Screenshot from non-frontend rejected" \
    || fail "direct Screenshot.Screenshot was not rejected with AccessDenied"
direct_denied gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.impl.portal.GlobalShortcuts.CreateSession \
    /org/freedesktop/portal/desktop/request/rogue/r3 /org/freedesktop/portal/desktop/session/rogue/s3 org.rogue.App "{}" \
    && pass "direct GlobalShortcuts.CreateSession from non-frontend rejected" \
    || fail "direct GlobalShortcuts.CreateSession was not rejected with AccessDenied"

# The developer's layout: workspace 1 split in two, a tabbed group of two terminals on the left (red, green),
# a terminal on the right (grey).
open_foot red cc2222
$msg -q '[class="red"] focus; split h; layout tabbed'
open_foot green 22aa22
$msg -q 'focus parent'
open_foot grey 777777
red=$(con_of_class red)
group=$($msg -t get_tree | jq -r --argjson id "$red" '.. | objects | select((.nodes // []) | any(.id == $id)) | .id')
echo "group: $($msg -t get_tree | jq -r ".. | objects | select(.id == $group) | .layout") container $group"

# An app asks for a window or a screen; the picker opens and the test picks the group.
mkfifo "$work/cmd"
$client --types 3 --cursor-mode 1 --out "$out" <"$work/cmd" >"$work/client.out" 2>"$out/screencast-client.log" &
client_pid=$!
exec 3>"$work/cmd"
wait_for "$msg -t screencast | jq -e '.picker != null'" 100 || { fail "the picker did not open"; finish; }
echo "picker offers:"
$msg -t screencast | jq -r '.picker.candidates[] | "  \(.hint)  \(.kind)  \(.label)  (\(.detail))"'
sleep 0.2
$BIN/ri3-agent user-screenshot -o "$out/screencast-picker.png" >/dev/null
$msg -t screencast "{\"action\":\"pick\",\"con_id\":$group}" | jq -e .success >/dev/null || fail "pick"
wait_for "grep -q '^started' $work/client.out" 100 || { fail "the cast did not start: $(cat "$work/client.out")"; finish; }
grep '^started' "$work/client.out"
$msg -t screencast | jq -c '.casts[] | {id, label, state, size}'
active_session=$($msg -t screencast | jq -r '.casts[0].session')
direct_denied gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path "$active_session" --method org.freedesktop.impl.portal.Session.Close \
    && pass "direct Session.Close on active session from non-frontend rejected" \
    || fail "direct Session.Close was not rejected with AccessDenied"
$msg -t screencast | jq -e '.casts | length == 1' >/dev/null || fail "cast ended after rejected Session.Close"

snap initial
size0=$size
expect initial "$size0" 22aa22 "the group shows its selected tab (green)"
[ "$size0" = none ] && fail "no frame at all"
[ "$($msg -t screencast | jq '.casts[0].gpu_buffers')" = $gpu ] && pass "frames in GPU buffers: $gpu" || fail "GPU buffers: not $gpu"

# Nothing changes: no frames, no work (once the first picture was repeated for consumers that start slowly).
sleep 1.2
frames_during 2
[ "$frames" -eq 0 ] && pass "a static group sends no frames" || fail "$frames frames in 2 s from a static group"
echo "cpu casting a static group: $(cpu_during 3)%"

$msg -q '[class="red"] focus'
expect tab "$size0" cc2222 "switching tabs switches the stream (red)"

# A third terminal, printing ten times a second, is moved into the group from the right side.
$msg -q '[class="grey"] focus'
open_foot blue 2222cc sh -c 'while :; do date +%T.%N; sleep 0.1; done'
$msg -q "[con_id=$group] mark share"
$msg -q '[class="blue"] move container to mark share'
$msg -q '[class="blue"] focus'
expect moved "$size0" 2222cc "a window moved into the group shows up (blue)"
echo "group now: $($msg -t screencast | jq -r '.casts[0].label')"

# The group's workspace goes away: the stream keeps following it, at full rate.
$msg -q 'workspace 2'
expect hidden "$size0" 2222cc "frames keep coming while the workspace is hidden"
frames_during 2
[ "$frames" -ge 12 ] && pass "a hidden window updates at the cast's rate ($frames frames in 2 s)" \
    || fail "only $frames frames in 2 s from a hidden window drawing 10 times a second"
echo "cpu casting a terminal updating at 10 Hz: $(cpu_during 3)%"

# Windows taken out of the hidden group disappear from the stream.
$msg -q '[class="blue"] move container to workspace 4'
expect out "$size0" cc2222 "a window moved out of the group is gone (red again)"

# The group gets the whole (hidden) workspace: the stream is renegotiated to the new size.
$msg -q '[class="grey"] move container to workspace 3'
wide=1276x${size0#*x}
expect resized "$wide" cc2222 "the stream follows the group's size ($size0 → $wide)"

quit_client
wait_for "$msg -t screencast | jq -e '.casts == []'" 50 && pass "closing the session ends the cast" || fail "cast still running"

# An output with the pointer drawn in, remembered (persist_mode 2) and restored without asking.
$msg -q 'workspace 1'
rm -f "$work/cmd" && mkfifo "$work/cmd"
: >"$work/client.out"
$client --types 1 --cursor-mode 2 --persist-mode 2 --out "$out" <"$work/cmd" >"$work/client.out" 2>>"$out/screencast-client.log" &
client_pid=$!
exec 3>"$work/cmd"
wait_for "$msg -t screencast | jq -e '.picker != null'" 100 || { fail "the picker did not open for the output"; finish; }
hint=$($msg -t screencast | jq -r '.picker.candidates[] | select(.kind == "output") | .hint')
$msg -t screencast "{\"action\":\"pick\",\"hint\":\"$hint\"}" >/dev/null
wait_for "grep -q '^started' $work/client.out" 100 || { fail "the output cast did not start"; finish; }
token=$(sed -n 's/.*restore_token=\([^ ]*\).*/\1/p' "$work/client.out")
expect output 1280x720 cc2222 "an output cast shows the workspace (red)"
quit_client

if [ -n "$token" ]; then
    rm -f "$work/cmd" && mkfifo "$work/cmd"
    : >"$work/client.out"
    $client --types 1 --cursor-mode 2 --persist-mode 2 --restore-token "$token" --out "$out" \
        <"$work/cmd" >"$work/client.out" 2>>"$out/screencast-client.log" &
    client_pid=$!
    exec 3>"$work/cmd"
    if wait_for "grep -q '^started' $work/client.out" 100; then
        pass "restored with the token, without the picker"
    else
        fail "restore: $(cat "$work/client.out"), picker: $($msg -t screencast | jq -c .picker)"
        $msg -t screencast '{"action":"cancel"}' >/dev/null
    fi
    expect restored 1280x720 cc2222 "the restored cast shows the workspace"

    # A locked session: the cast stands still, whatever happens behind the lock, and nothing new can be shared.
    sleep 1.2
    rm -f "$work/unlock"
    "$BIN/examples/test_client" lock "$work/unlock" >"$work/locker.out" &
    sleep 0.5
    $msg -q 'workspace 3'
    frames_during 1
    snap locked
    [ "$frames" -gt 0 ] && [ "$color" = cc2222 ] && pass "while locked the last picture stays" || fail "locked: shows $color"
    $client --types 2 --out "$out" </dev/null >"$work/second.out" 2>>"$out/screencast-client.log" \
        && fail "a locked session could be shared" || pass "a locked session cannot be shared"
    touch "$work/unlock"
    expect unlocked 1280x720 777777 "after unlocking it goes on (grey)"

    # Locking closes an open picker.
    $client --types 2 --out "$out" </dev/null >"$work/second.out" 2>>"$out/screencast-client.log" &
    second=$!
    wait_for "$msg -t screencast | jq -e '.picker != null'" 100 || fail "the second picker did not open"
    rm -f "$work/unlock"
    "$BIN/examples/test_client" lock "$work/unlock" >"$work/locker.out" &
    wait_for "$msg -t screencast | jq -e '.picker == null'" 30 && pass "locking closes the picker" || fail "picker open behind the lock"
    wait "$second" && fail "the app was not told"
    touch "$work/unlock"
    quit_client
else
    fail "no restore token"
fi

finish
