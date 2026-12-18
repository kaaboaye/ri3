#!/bin/sh
# End-to-end test for org.freedesktop.impl.portal.RemoteDesktop (v2), including EIS (libei),
# combined RemoteDesktop + ScreenCast, persist_mode/restore_token, Super+Escape, and session lock.
#
#     ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/remote-desktop.sh
set -u

M=$BIN/ri3-msg
RD=$BIN/examples/remote_desktop_client
TC=$BIN/examples/test_client
PC=$BIN/examples/protocols_client
OUT=/src/target/e2e
work=$(mktemp -d /tmp/ri3-rd-e2e.XXXXXX) || exit 1
failures=0

pass() { echo "ok   $*"; }
fail() { echo "FAIL $*"; failures=$((failures + 1)); }

finish() {
    exec 3>&- 2>/dev/null
    rm -rf "$work"
    if [ "$failures" -eq 0 ]; then
        echo "remote-desktop: all checks passed"
    else
        echo "remote-desktop: $failures check(s) failed"
    fi
    exit 0
}

wait_for() {
    n=0
    while ! eval "$1" >/dev/null 2>&1; do
        n=$((n + 1))
        [ "$n" -ge "${2:-80}" ] && return 1
        sleep 0.1
    done
}

register_app() {
    printf '[Desktop Entry]\nType=Application\nName=%s\nExec=true\n' "$1" >"$APPS/$1.desktop"
}

rd_status() { $M -t remote-desktop; }
keys_seen() { tr '\n' ' ' <"$work/keys" | sed 's/ $//'; }
ptr_seen() { cat "$work/ptr"; }
clear_logs() { : >"$work/keys"; : >"$work/ptr"; }

register_app org.ri3.RemoteTest

echo "portal RemoteDesktop AvailableDeviceTypes: $(gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get \
    org.freedesktop.portal.RemoteDesktop AvailableDeviceTypes)"

# Open test windows: a key observer on the left and a pointer observer on the right.
"$TC" keys key-win >"$work/keys" 2>/dev/null &
wait_for "grep -q '^focus' $work/keys" || { fail "key-win did not open"; finish; }
"$PC" pointer ptr-win >"$work/ptr" 2>/dev/null &
wait_for "$M -t get_tree | grep -q '\"name\":\"ptr-win\"'" || { fail "ptr-win did not open"; finish; }
$M -q '[title="^key-win$"] focus'
sleep 0.2
clear_logs

# ----- 1. Unconsented input & denial -----
mkfifo "$work/cmd1"
"$RD" --app org.ri3.RemoteTest --devices 7 --try-before-start <"$work/cmd1" >"$work/rd1.out" 2>"$OUT/remote-desktop-1.log" &
pid1=$!
exec 3>"$work/cmd1"

wait_for "grep -q '^tried_before_start' $work/rd1.out" || fail "client did not try before start"
wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent prompt did not open"; finish; }
sleep 0.2
# Verify unconsented input before Start was ignored.
if grep -q '^key ' "$work/keys" || grep -q '^motion ' "$work/ptr"; then
    fail "input arrived before consent: keys='$(keys_seen)'"
else
    pass "no input passes before consent"
fi

# Grace period: Return pressed immediately after prompt opens must NOT approve it.
wtype -k Return
sleep 0.2
if rd_status | jq -e '.prompt.kind == "consent"' >/dev/null; then
    pass "grace period ignores accidental Return"
else
    fail "prompt was approved during grace period"
fi

# Capture screenshot of consent dialog, then deny with Escape.
sleep 0.6
"$BIN/ri3-agent" user-screenshot -o "$OUT/remote-desktop-consent.png" >/dev/null
wtype -k Escape
wait_for "grep -q '^refused 1' $work/rd1.out" && pass "Escape denies RemoteDesktop consent" || fail "denial failed: $(cat "$work/rd1.out")"
wait "$pid1" 2>/dev/null
exec 3>&-
rm -f "$work/cmd1"
rd_status | jq -e '.sessions == []' >/dev/null && pass "no active session after denial" || fail "session active after denial"

# ----- 2. Explicit consent + direct D-Bus input + EIS input -----
clear_logs
mkfifo "$work/cmd2"
"$RD" --app org.ri3.RemoteTest --devices 7 <"$work/cmd2" >"$work/rd2.out" 2>"$OUT/remote-desktop-2.log" &
pid2=$!
exec 3>"$work/cmd2"

wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" || { fail "second consent prompt did not open"; finish; }
sleep 0.7
wtype -k Return
wait_for "grep -q '^started devices=7' $work/rd2.out" && pass "consent approved via Enter: $(grep '^started' "$work/rd2.out")" || { fail "start failed: $(cat "$work/rd2.out")"; finish; }
sleep 0.2
"$BIN/ri3-agent" user-screenshot -o "$OUT/remote-desktop-active.png" >/dev/null

# Direct D-Bus keyboard (evdev KEY_A=30, keysym 'b'=0x62)
clear_logs
$M -q '[title="^key-win$"] focus'
sleep 0.1
echo "key 30 1" >&3
echo "key 30 0" >&3
echo "keysym 98 1" >&3
echo "keysym 98 0" >&3
wait_for "grep -q '^key a' $work/keys && grep -q '^key b' $work/keys" && pass "D-Bus NotifyKeyboardKeycode and NotifyKeyboardKeysym reach focused window" || fail "D-Bus keys missing: $(keys_seen)"

# Direct D-Bus pointer motion + button + scroll into right-half ptr-win (move right by +960, down by +360)
clear_logs
echo "motion 960 360" >&3
echo "motion 10 5" >&3
echo "button 272 1" >&3
echo "button 272 0" >&3
echo "scroll 0 2" >&3
wait_for "grep -q '^motion ' $work/ptr && grep -q '^button 272 pressed' $work/ptr && grep -q '^axis vertical ' $work/ptr" \
    && pass "D-Bus pointer motion, button, and scroll reach window" \
    || fail "D-Bus pointer missing: $(ptr_seen)"

# EIS (ConnectToEIS) sender: keyboard + pointer
$M -q '[title="^key-win$"] focus'
sleep 0.1
clear_logs
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/rd2.out" && pass "EIS sender connected: $(grep '^eis_ready' "$work/rd2.out")" || fail "EIS connect failed: $(cat "$work/rd2.out")"
# evdev KEY_E = 18
echo "eis_key 18 1" >&3
echo "eis_key 18 0" >&3
wait_for "grep -q '^key e' $work/keys" && pass "EIS KeyboardKey reaches focused window" || fail "EIS key missing: $(keys_seen)"

clear_logs
echo "eis_motion_abs 960 360" >&3
echo "eis_motion 15 10" >&3
echo "eis_button 272 1" >&3
echo "eis_button 272 0" >&3
wait_for "grep -q '^motion ' $work/ptr && grep -q '^button 272 pressed' $work/ptr" \
    && pass "EIS pointer motion and button reach window" \
    || fail "EIS pointer missing: $(ptr_seen)"

# ----- 3. Session lock blocks ALL portal input (D-Bus + EIS) and new sessions -----
$M -q '[title="^key-win$"] focus'
sleep 0.1
clear_logs
rm -f "$work/unlock"
"$TC" lock "$work/unlock" >"$work/locker.out" 2>/dev/null &
locker_pid=$!
wait_for "grep -q '^locked' $work/locker.out" || { fail "locker did not lock"; finish; }

# Try D-Bus key, EIS key, and EIS pointer while locked.
echo "key 30 1" >&3
echo "key 30 0" >&3
echo "eis_key 18 1" >&3
echo "eis_key 18 0" >&3
echo "eis_motion 40 40" >&3
sleep 0.4
if grep -q '^key ' "$work/locker.out" || grep -q '^key ' "$work/keys" || grep -q '^motion ' "$work/ptr"; then
    fail "remote input leaked while locked! locker='$(cat "$work/locker.out")' keys='$(keys_seen)'"
else
    pass "session lock blocks D-Bus and EIS remote input completely"
fi

# Starting a new RemoteDesktop session while locked must fail.
"$RD" --app org.ri3.RemoteTest --devices 3 </dev/null >"$work/locked_rd.out" 2>/dev/null \
    && fail "new RemoteDesktop session succeeded while locked" \
    || pass "new RemoteDesktop session refused while locked"

touch "$work/unlock"
wait "$locker_pid" 2>/dev/null
sleep 0.3

# Verify input works again after unlock.
clear_logs
echo "eis_key 32 1" >&3
echo "eis_key 32 0" >&3
wait_for "grep -q '^key d' $work/keys" && pass "EIS input resumes after unlock" || fail "input did not resume after unlock: $(keys_seen)"

# ----- 4. Super+Escape immediately stops active RemoteDesktop session -----
wtype -M logo -k Escape -m logo
wait_for "rd_status | jq -e '.sessions == []'" && pass "Super+Escape stops active RemoteDesktop session" || fail "Super+Escape did not stop session"
wait_for "grep -q '^closed' $work/rd2.out" && pass "client notified via Session::Closed" || fail "client did not receive Session::Closed"
wait_for "grep -q '^eis_disconnected' $work/rd2.out" && pass "EIS client disconnected" || fail "EIS client was not disconnected"
clear_logs
echo "key 30 1" >&3
echo "key 30 0" >&3
sleep 0.3
if grep -q '^key ' "$work/keys"; then
    fail "input passed after Super+Escape stop"
else
    pass "no input passes after session stopped"
fi
echo quit >&3
exec 3>&-
wait "$pid2" 2>/dev/null
rm -f "$work/cmd2"

# ----- 5. Combined RemoteDesktop + ScreenCast + explicit persist_mode/restore_token -----
# 5a: Allow once (default) must NOT issue a restore_token even when app asked persist_mode=2.
mkfifo "$work/cmd3"
"$RD" --app org.ri3.RemoteTest --devices 3 --cast-types 1 --persist-mode 2 <"$work/cmd3" >"$work/rd3.out" 2>"$OUT/remote-desktop-3.log" &
pid3=$!
exec 3>"$work/cmd3"

wait_for "rd_status | jq -e '.prompt.kind == \"consent\" and .prompt.has_cast == true and .prompt.allow_persist == true'" \
    || { fail "combined consent prompt did not open"; finish; }
$M -t remote-desktop '{"action":"allow"}' | jq -e '.success' >/dev/null || fail "allow once failed"
wait_for "rd_status | jq -e '.prompt.kind == \"picker\"'" || { fail "combined ScreenCast picker did not open"; finish; }
hint=$(rd_status | jq -r '.prompt.candidates[] | select(.kind == "output") | .hint')
$M -t remote-desktop "{\"action\":\"pick\",\"hint\":\"$hint\"}" | jq -e '.success' >/dev/null || fail "pick output failed"
wait_for "grep -q '^started ' $work/rd3.out" || { fail "combined session did not start: $(cat "$work/rd3.out")"; finish; }
line3=$(grep '^started ' "$work/rd3.out")
tok3=$(echo "$line3" | sed -n 's/.*restore_token=\([^ ]*\).*/\1/p')
streams3=$(echo "$line3" | sed -n 's/.*streams=\([^ ]*\).*/\1/p')
[ -n "$streams3" ] && pass "combined RemoteDesktop+ScreenCast started stream node=$streams3" || fail "no stream returned: $line3"
[ -z "$tok3" ] && pass "Allow once does NOT remember permission (no restore_token)" || fail "unexpected restore_token='$tok3' on Allow once"

# Verify NotifyPointerMotionAbsolute with the real PipeWire stream node ID!
clear_logs
echo "motion_abs $streams3 960 360" >&3
wait_for "grep -q '^motion ' $work/ptr" && pass "D-Bus NotifyPointerMotionAbsolute with stream node reaches window" || fail "NotifyPointerMotionAbsolute failed: $(ptr_seen)"

$M -t remote-desktop '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
wait_for "grep -q '^closed' $work/rd3.out"
echo quit >&3
exec 3>&-
wait "$pid3" 2>/dev/null
rm -f "$work/cmd3"

# 5b: Explicit Allow & remember issues restore_token and restores without prompting.
mkfifo "$work/cmd4"
"$RD" --app org.ri3.RemoteTest --devices 3 --cast-types 1 --persist-mode 2 <"$work/cmd4" >"$work/rd4.out" 2>"$OUT/remote-desktop-4.log" &
pid4=$!
exec 3>"$work/cmd4"

wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" || { fail "persist consent prompt did not open"; finish; }
$M -t remote-desktop '{"action":"allow","remember":true}' | jq -e '.success' >/dev/null || fail "allow remember failed"
wait_for "rd_status | jq -e '.prompt.kind == \"picker\"'" || { fail "persist picker did not open"; finish; }
hint=$(rd_status | jq -r '.prompt.candidates[] | select(.kind == "output") | .hint')
$M -t remote-desktop "{\"action\":\"pick\",\"hint\":\"$hint\"}" | jq -e '.success' >/dev/null || fail "pick output failed"
wait_for "grep -q '^started ' $work/rd4.out" || { fail "persist session did not start: $(cat "$work/rd4.out")"; finish; }
tok4=$(grep '^started ' "$work/rd4.out" | sed -n 's/.*restore_token=\([^ ]*\).*/\1/p')
[ -n "$tok4" ] && pass "Allow & remember issued restore_token" || fail "no restore_token returned on Allow & remember"
echo quit >&3
exec 3>&-
wait "$pid4" 2>/dev/null
rm -f "$work/cmd4"

if [ -n "$tok4" ]; then
    mkfifo "$work/cmd5"
    "$RD" --app org.ri3.RemoteTest --devices 3 --cast-types 1 --persist-mode 2 --restore-token "$tok4" \
        <"$work/cmd5" >"$work/rd5.out" 2>"$OUT/remote-desktop-5.log" &
    pid5=$!
    exec 3>"$work/cmd5"
    if wait_for "grep -q '^started ' $work/rd5.out" 80; then
        pass "restored RemoteDesktop+ScreenCast with restore_token without prompting"
    else
        fail "restore_token did not restore without prompting: $(cat "$work/rd5.out")"
        $M -t remote-desktop '{"action":"deny"}' >/dev/null 2>&1
    fi
    # Clicking the [Stop] button on the active-session indicator pill ends the session.
    sleep 0.2
    "$PC" vpointer abs 975 25 click >/dev/null
    wait_for "rd_status | jq -e '.sessions == []'" 50 \
        && pass "clicking the on-screen [Stop] indicator pill stops the session" \
        || fail "clicking [Stop] pill did not stop session"
    echo quit >&3
    exec 3>&-
    wait "$pid5" 2>/dev/null
    rm -f "$work/cmd5"
fi

finish
