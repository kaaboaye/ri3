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

# An app the user turned down is not asked again for a while: parts after a "no" use apps of their own.
for app in RemoteTest RemoteDenied RemoteEis RemoteFrames Pushy Twice; do register_app "org.ri3.$app"; done

echo "portal RemoteDesktop AvailableDeviceTypes: $(gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get \
    org.freedesktop.portal.RemoteDesktop AvailableDeviceTypes)"

# #1: Direct D-Bus call to impl.portal from non-frontend caller must be rejected.
direct_err=$(gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.impl.portal.RemoteDesktop.CreateSession \
    /org/freedesktop/portal/desktop/request/1_999/spoof \
    /org/freedesktop/portal/desktop/session/1_999/spoof \
    org.spoof.App '{}' 2>&1)
echo "$direct_err" | grep -q 'AccessDenied' \
    && pass "direct impl.portal RemoteDesktop.CreateSession rejected with AccessDenied" \
    || fail "direct RemoteDesktop.CreateSession was not rejected: $direct_err"

# #10: wl_touch must NOT be advertised on the seat when no touchscreen RemoteDesktop session is active.
if wayland-info -i wl_seat 2>/dev/null | grep -q 'capabilities:.*touch'; then
    fail "wl_touch advertised before any RemoteDesktop touchscreen session"
else
    pass "wl_touch absent during normal desktop use"
fi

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
"$RD" --app org.ri3.RemoteDenied --devices 7 --try-before-start <"$work/cmd1" >"$work/rd1.out" 2>"$OUT/remote-desktop-1.log" &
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
# #9: Enter must NOT approve RemoteDesktop consent even after the 600 ms grace period.
wtype -k Return
sleep 0.2
if rd_status | jq -e '.prompt.kind == "consent"' >/dev/null; then
    pass "Enter does not approve RemoteDesktop consent"
else
    fail "Enter unexpectedly approved RemoteDesktop consent"
fi
wtype -k a
wait_for "grep -q '^started devices=7' $work/rd2.out" && pass "consent approved via A key: $(grep '^started' "$work/rd2.out")" || { fail "start failed: $(cat "$work/rd2.out")"; finish; }
sleep 0.2
"$BIN/ri3-agent" user-screenshot -o "$OUT/remote-desktop-active.png" >/dev/null

# #10: wl_touch IS advertised while a touchscreen RemoteDesktop session is active.
if wayland-info -i wl_seat 2>/dev/null | grep -q 'capabilities:.*touch'; then
    pass "wl_touch dynamically added during touchscreen RemoteDesktop session"
else
    fail "wl_touch missing during touchscreen RemoteDesktop session"
fi

# #1: Direct impl.portal injection / ConnectToEIS on an ACTIVE session handle must be rejected!
active_session=$(grep '^started ' "$work/rd2.out" | sed -n 's/.*session=\([^ ]*\).*/\1/p')
direct_inj=$(gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.impl.portal.RemoteDesktop.NotifyKeyboardKeycode \
    "$active_session" '{}' 30 1 2>&1)
echo "$direct_inj" | grep -q 'AccessDenied' \
    && pass "direct impl.portal NotifyKeyboardKeycode on active session rejected with AccessDenied" \
    || fail "direct NotifyKeyboardKeycode was not rejected: $direct_inj"
direct_eis=$(gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.impl.portal.RemoteDesktop.ConnectToEIS \
    "$active_session" org.ri3.RemoteTest '{}' 2>&1)
echo "$direct_eis" | grep -q 'AccessDenied' \
    && pass "direct impl.portal RemoteDesktop.ConnectToEIS on active session rejected with AccessDenied" \
    || fail "direct ConnectToEIS was not rejected: $direct_eis"

# Direct D-Bus keyboard (evdev KEY_A=30, keysym 'b'=0x62) + #7 out-of-range keycode ignored safely
clear_logs
$M -q '[title="^key-win$"] focus'
sleep 0.1
echo "key 10000 1" >&3
echo "key 30 1" >&3
echo "key 30 0" >&3
echo "keysym 98 1" >&3
echo "keysym 98 0" >&3
wait_for "grep -q '^key a' $work/keys && grep -q '^key b' $work/keys" && pass "D-Bus NotifyKeyboardKeycode/Keysym reach focused window (out-of-range keycode safely ignored)" || fail "D-Bus keys missing: $(keys_seen)"

# #4 (second review): Unheld remote key/button releases must NOT be forwarded to the shared seat!
clear_logs
echo "key 30 0" >&3
echo "key 42 0" >&3
echo "button 272 0" >&3
sleep 0.2
if grep -q '^up ' "$work/keys" || grep -q '^button ' "$work/ptr"; then
    fail "unheld remote release leaked to windows: keys='$(keys_seen)' ptr='$(ptr_seen)'"
else
    pass "unheld remote key and button releases are ignored (cannot bypass rate limit or release local input)"
fi

# Direct D-Bus pointer motion + button + #3 extreme/NaN scroll values + normal scroll
clear_logs
echo "motion 960 360" >&3
echo "motion 10 5" >&3
echo "button 272 1" >&3
echo "button 272 0" >&3
echo "scroll_axis 0 1e300" >&3
echo "scroll_axis NaN inf" >&3
echo "scroll 0 2" >&3
wait_for "grep -q '^motion ' $work/ptr && grep -q '^button 272 pressed' $work/ptr && grep -q '^axis vertical ' $work/ptr" \
    && pass "D-Bus pointer motion, button, and scroll work (extreme/NaN scroll safely bounded)" \
    || fail "D-Bus pointer missing: $(ptr_seen)"

# EIS (ConnectToEIS) sender: keyboard + pointer + #7 reject second EIS connection on same session
$M -q '[title="^key-win$"] focus'
sleep 0.1
clear_logs
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/rd2.out" && pass "EIS sender connected: $(grep '^eis_ready' "$work/rd2.out")" || fail "EIS connect failed: $(cat "$work/rd2.out")"
echo "eis_connect" >&3
wait_for "grep -q '^eis_error ' $work/rd2.out" && pass "second ConnectToEIS on same session rejected" || fail "second ConnectToEIS was not rejected: $(cat "$work/rd2.out")"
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

# ----- 3. Session lock releases held remote modifiers (#4) and blocks ALL portal input -----
$M -q '[title="^key-win$"] focus'
sleep 0.1
clear_logs
# Hold Left Shift (evdev 42) from RemoteDesktop right before locking.
echo "key 42 1" >&3
sleep 0.1
rm -f "$work/unlock"
"$TC" lock "$work/unlock" >"$work/locker.out" 2>/dev/null &
locker_pid=$!
wait_for "grep -q '^locked' $work/locker.out" || { fail "locker did not lock"; finish; }

# #4: Typing a lowercase key into the lock screen must produce lowercase 'a' (remote Shift was released on lock).
wtype -k a
wait_for "grep -q '^key a' $work/locker.out" \
    && pass "held remote Shift released before lock (locker received lowercase 'a')" \
    || fail "held remote Shift leaked into locker: $(cat "$work/locker.out")"

# Try D-Bus key, EIS key, and EIS pointer while locked.
: >"$work/locker.out"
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

# ----- 4. Super+Escape (#2) works even while RemoteDesktop holds Shift AND starts a titlebar drag -----
echo "key 42 1" >&3
echo "eis_motion_abs 100 10" >&3
echo "button 272 1" >&3
sleep 0.1
wtype -M logo -k Escape -m logo
wait_for "rd_status | jq -e '.sessions == []'" && pass "Super+Escape stops RemoteDesktop even with remote-held Shift and mouse drag" || fail "Super+Escape did not stop session"
wait_for "grep -q '^closed' $work/rd2.out" && pass "client notified via Session::Closed" || fail "client did not receive Session::Closed"
wait_for "grep -q '^eis_disconnected' $work/rd2.out" && pass "EIS client disconnected" || fail "EIS client was not disconnected"
# #10: wl_touch removed again once touchscreen RemoteDesktop session ended.
if wayland-info -i wl_seat 2>/dev/null | grep -q 'capabilities:.*touch'; then
    fail "wl_touch still advertised after RemoteDesktop session ended"
else
    pass "wl_touch removed after touchscreen RemoteDesktop session ended"
fi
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
# One motion onto the window, which then has the focus: it is told so by `enter` (with where), not also by a `motion`.
wait_for "grep -qE '^(enter|motion) ' $work/ptr" && pass "D-Bus NotifyPointerMotionAbsolute with stream node reaches window" || fail "NotifyPointerMotionAbsolute failed: $(ptr_seen)"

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
rd_status | jq -e '(.grants | length) == 1' >/dev/null \
    && pass "ri3-msg -t remote-desktop lists remembered grant" \
    || fail "remembered grant missing from status: $(rd_status)"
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
        pass "restored RemoteDesktop+ScreenCast with HMAC-signed restore_token without prompting"
    else
        fail "restore_token did not restore without prompting: $(cat "$work/rd5.out")"
        $M -t remote-desktop '{"action":"deny"}' >/dev/null 2>&1
    fi
    # #2 + #8: Clicking [Stop] pill works even during a remote-held mouse drag AND revokes the remembered grant!
    echo "motion_abs 0 100 10" >&3
    echo "button 272 1" >&3
    sleep 0.2
    "$PC" vpointer abs 975 25 click >/dev/null
    wait_for "rd_status | jq -e '.sessions == []'" 50 \
        && pass "clicking [Stop] indicator pill stops session even during remote drag" \
        || fail "clicking [Stop] pill did not stop session"
    rd_status | jq -e '(.grants | length) == 0' >/dev/null \
        && pass "user Stop revoked remembered RemoteDesktop grant" \
        || fail "grant still present after user Stop: $(rd_status)"
    echo quit >&3
    exec 3>&-
    wait "$pid5" 2>/dev/null
    rm -f "$work/cmd5"

    # #8: Re-using the revoked restore_token must now open the consent prompt again!
    "$RD" --app org.ri3.RemoteTest --devices 3 --cast-types 1 --persist-mode 2 --restore-token "$tok4" \
        </dev/null >"$work/rd6.out" 2>"$OUT/remote-desktop-6.log" &
    pid6=$!
    if wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" 50; then
        pass "revoked restore_token no longer bypasses consent"
        $M -t remote-desktop '{"action":"deny"}' >/dev/null
    else
        fail "revoked restore_token bypassed consent: $(cat "$work/rd6.out")"
    fi
    wait "$pid6" 2>/dev/null
fi

# ----- 6. An EIS client can neither leave file descriptors in ri3 nor stall it with a flood -----
ri3_pid=$$
while [ "$ri3_pid" -gt 1 ] && [ "$(cat "/proc/$ri3_pid/comm")" != ri3 ]; do ri3_pid=$(awk '{ print $4 }' "/proc/$ri3_pid/stat"); done
# Descriptors of ri3 that are the memfd the client sends.
client_fds_in_ri3() { ls -l "/proc/$ri3_pid/fd" | grep -c 'memfd:ri3-e2e-eis-fd'; }
mkfifo "$work/cmd7"
"$RD" --app org.ri3.RemoteEis --devices 3 <"$work/cmd7" >"$work/rd7.out" 2>"$OUT/remote-desktop-7.log" &
pid7=$!
exec 3>"$work/cmd7"
wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent prompt for the EIS checks did not open"; finish; }
$M -t remote-desktop '{"action":"allow"}' | jq -e '.success' >/dev/null || fail "allow once failed"
wait_for "grep -q '^started ' $work/rd7.out" || { fail "session for the EIS checks did not start: $(cat "$work/rd7.out")"; finish; }
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/rd7.out" || { fail "EIS connect failed: $(cat "$work/rd7.out")"; finish; }
rd_status | jq -e '.sessions[0].eis == true' >/dev/null \
    && pass "ri3-msg -t remote-desktop shows the session's EIS client" \
    || fail "status does not show the EIS client: $(rd_status)"

# While a client writes requests as fast as its socket takes them, ri3 keeps answering, and the client still works.
echo "eis_flood 2000" >&3
sleep 0.3
slowest=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
    t0=$(date +%s%N)
    $M -t get_version >/dev/null
    ms=$((($(date +%s%N) - t0) / 1000000))
    [ "$ms" -gt "$slowest" ] && slowest=$ms
    sleep 0.1
done
wait_for "grep -q '^eis_flood_done' $work/rd7.out" 50 || fail "EIS flood did not end"
[ "$slowest" -lt 1000 ] \
    && pass "ri3 answers IPC within $slowest ms while an EIS client floods it ($(grep '^eis_flood_done' "$work/rd7.out") requests)" \
    || fail "ri3 took $slowest ms to answer IPC while an EIS client flooded it"
$M -q '[title="^key-win$"] focus'
sleep 0.2
clear_logs
echo "eis_key 18 1" >&3
echo "eis_key 18 0" >&3
wait_for "grep -q '^key e' $work/keys" && pass "EIS input works after the flood" || fail "EIS key missing after the flood: $(keys_seen)"

# Frames carrying 16 descriptors each, every one right after an ordinary frame, while a flood keeps ri3 reading (so
# that they also come in while ri3 reads the socket): ri3 never holds one of the descriptors, disconnects the client
# at the first, and forgets it.
echo "eis_flood 3000" >&3
sleep 0.2
echo "eis_fds 50" >&3
most=0
for _ in $(seq 50); do
    held=$(client_fds_in_ri3)
    [ "$held" -gt "$most" ] && most=$held
    sleep 0.01
done
wait_for "grep -q '^eis_fds_sent' $work/rd7.out" || fail "client did not send the descriptors"
wait_for "grep -q '^eis_disconnected' $work/rd7.out" \
    && pass "EIS client that sent file descriptors is disconnected ($(grep '^eis_fds_sent' "$work/rd7.out") frames with them got out)" \
    || fail "EIS client that sent file descriptors stays connected"
held=$(client_fds_in_ri3)
[ "$most" = 0 ] && [ "$held" = 0 ] \
    && pass "ri3 never holds a descriptor the EIS client sent" \
    || fail "ri3 held up to $most descriptors the EIS client sent ($held after the disconnect)"
grep -q 'ei client sent file descriptors' "$OUT/remote-desktop-ri3.log" \
    && pass "ri3 logs why it disconnected the EIS client" \
    || fail "no log line about the descriptors from the EIS client"
wait_for "rd_status | jq -e '.sessions[0].eis == false'" \
    && pass "ri3 forgets the disconnected EIS client (the session stays)" \
    || fail "ri3 still lists the disconnected EIS client: $(rd_status)"
$M -t remote-desktop '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
wait_for "grep -q '^closed' $work/rd7.out"
echo quit >&3
exec 3>&-
wait "$pid7" 2>/dev/null
rm -f "$work/cmd7"


# ----- 7. An EIS client that sends events without ever a frame is disconnected -----
mkfifo "$work/cmd8"
"$RD" --app org.ri3.RemoteFrames --devices 3 <"$work/cmd8" >"$work/rd8.out" 2>"$OUT/remote-desktop-8.log" &
pid8=$!
exec 3>"$work/cmd8"
wait_for "rd_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent prompt for the frame check did not open"; finish; }
$M -t remote-desktop '{"action":"allow"}' | jq -e '.success' >/dev/null || fail "allow once failed"
wait_for "grep -q '^started ' $work/rd8.out" || { fail "session for the frame check did not start: $(cat "$work/rd8.out")"; finish; }
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/rd8.out" || { fail "EIS connect failed: $(cat "$work/rd8.out")"; finish; }
echo "eis_noframe 2000" >&3
wait_for "grep -q '^eis_disconnected' $work/rd8.out" \
    && pass "EIS client that sends 2000 motions without a frame is disconnected" \
    || fail "EIS client that never sends a frame stays connected"
grep -q 'Too many requests without a frame' "$OUT/remote-desktop-ri3.log" \
    && pass "ri3 logs why it disconnected the EIS client without frames" \
    || fail "no log line about the EIS client without frames"
wait_for "rd_status | jq -e '.sessions[0].eis == false'" \
    && pass "ri3 forgets the EIS client without frames (the session stays)" \
    || fail "ri3 still lists the EIS client without frames: $(rd_status)"
$M -t remote-desktop '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
wait_for "grep -q '^closed' $work/rd8.out"
echo quit >&3
exec 3>&-
wait "$pid8" 2>/dev/null
rm -f "$work/cmd8"


# ----- 8. An app that asks again and again cannot take the desktop -----
# It asks 20 times in a row, each time as soon as it is told no. The user is asked once, and Escape says no at once,
# also right after the question appears, while typing on (when A would do nothing).
: >"$work/pushy.out"
(
    for _ in $(seq 20); do "$RD" --app org.ri3.Pushy --devices 3 </dev/null >>"$work/pushy.out" 2>/dev/null; done
    echo done >>"$work/pushy.out"
) &
pushy=$!
wait_for "rd_status | jq -e '.prompt.app_id == \"org.ri3.Pushy\"'" || { fail "the pushy app was not asked"; finish; }
wtype -k x -k Escape
wait_for "grep -q '^done' $work/pushy.out" 100 \
    && pass "Escape right after the question appeared says no" \
    || fail "the pushy app is still waiting: $(rd_status | jq -c .prompt)"
wait "$pushy" 2>/dev/null
asked=$(grep -c 'prompt: asking the user app="org.ri3.Pushy"' "$OUT/remote-desktop-ri3.log")
refused=$(grep -c '^refused 1' "$work/pushy.out")
[ "$asked" = 1 ] && [ "$refused" = 20 ] \
    && pass "an app asking 20 times after no is asked once and turned down 20 times" \
    || fail "the pushy app was asked $asked times, turned down $refused times"
grep -q 'not asking the user.*org.ri3.Pushy.*quiet for' "$OUT/remote-desktop-ri3.log" \
    && pass "ri3 logs why it does not ask the pushy app" \
    || fail "no log line about the pushy app"
rd_status | jq -e '.prompt == null' >/dev/null && pass "no question is left on the screen" || fail "a question stays: $(rd_status | jq -c .prompt)"
$M -q '[title="^key-win$"] focus'
sleep 0.1
clear_logs
wtype -k g
wait_for "grep -q '^key g' $work/keys" && pass "the user has the desktop back" || fail "keys do not reach windows: $(keys_seen)"

# An app has one question at a time; Shift+Escape says no and blocks the app until ri3 restarts.
"$RD" --app org.ri3.Twice --devices 3 </dev/null >"$work/twice1.out" 2>/dev/null &
twice1=$!
wait_for "rd_status | jq -e '.prompt.app_id == \"org.ri3.Twice\"'" || { fail "the app asking twice was not asked"; finish; }
"$RD" --app org.ri3.Twice --devices 3 </dev/null >"$work/twice2.out" 2>/dev/null
grep -q '^refused 1' "$work/twice2.out" && rd_status | jq -e '.prompt.app_id == "org.ri3.Twice"' >/dev/null \
    && pass "a second request while the first is on the screen is turned down at once" \
    || fail "second request: $(cat "$work/twice2.out"), prompt: $(rd_status | jq -c .prompt)"
wtype -M shift -k Escape -m shift
wait "$twice1" 2>/dev/null
grep -q '^refused 1' "$work/twice1.out" && pass "Shift+Escape says no" || fail "Shift+Escape: $(cat "$work/twice1.out")"
"$RD" --app org.ri3.Twice --devices 3 </dev/null >"$work/twice3.out" 2>/dev/null
grep -q '^refused 1' "$work/twice3.out" && grep -q 'not asking the user.*org.ri3.Twice.*blocked' "$OUT/remote-desktop-ri3.log" \
    && pass "a blocked app is turned down without a question" \
    || fail "blocked app: $(cat "$work/twice3.out")"

finish
