#!/bin/sh
# End-to-end test for org.freedesktop.impl.portal.InputCapture (v2) with EIS (libei),
# pointer barriers, Super+Escape release, client Release, session lock, and consent denial.
#
#     ./dev tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/input-capture.sh
set -u

M=$BIN/ri3-msg
IC=$BIN/examples/input_capture_client
TC=$BIN/examples/test_client
PC=$BIN/examples/protocols_client
OUT=/src/target/e2e
work=$(mktemp -d /tmp/ri3-ic-e2e.XXXXXX) || exit 1
failures=0

pass() { echo "ok   $*"; }
fail() { echo "FAIL $*"; failures=$((failures + 1)); }

finish() {
    exec 3>&- 2>/dev/null
    rm -rf "$work"
    if [ "$failures" -eq 0 ]; then
        echo "input-capture: all checks passed"
    else
        echo "input-capture: $failures check(s) failed"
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

ic_status() { $M -t input-capture; }
keys_seen() { tr '\n' ' ' <"$work/keys" | sed 's/ $//'; }
clear_keys() { : >"$work/keys"; }

# An app the user turned down is not asked again for a while: parts after a "no" use apps of their own.
for app in CaptureTest CaptureDenied CaptureStall CaptureMany CaptureRebind; do register_app "org.ri3.$app"; done

echo "portal InputCapture SupportedCapabilities: $(gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get \
    org.freedesktop.portal.InputCapture SupportedCapabilities)"

# #1: Direct D-Bus call to impl.portal from non-frontend caller must be rejected.
direct_err=$(gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.impl.portal.InputCapture.CreateSession2 \
    /org/freedesktop/portal/desktop/session/1_999/spoof \
    org.spoof.App '{}' 2>&1)
echo "$direct_err" | grep -q 'AccessDenied' \
    && pass "direct impl.portal InputCapture.CreateSession2 rejected with AccessDenied" \
    || fail "direct InputCapture.CreateSession2 was not rejected: $direct_err"

"$TC" keys local-win >"$work/keys" 2>/dev/null &
wait_for "grep -q '^focus' $work/keys" || { fail "local-win did not open"; finish; }
clear_keys

# ----- 1. Consent denial -----
"$IC" --app org.ri3.CaptureDenied --capabilities 3 </dev/null >"$work/ic1.out" 2>"$OUT/input-capture-1.log" &
pid1=$!
wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent prompt did not open"; finish; }
sleep 0.7
wtype -k Escape
wait_for "grep -q '^refused 1' $work/ic1.out" && pass "Escape denies InputCapture consent" || fail "denial failed: $(cat "$work/ic1.out")"
wait "$pid1" 2>/dev/null

# ----- 2. Consent approval, GetZones, SetPointerBarriers, ConnectToEIS, Enable -----
mkfifo "$work/cmd"
"$IC" --app org.ri3.CaptureTest --capabilities 3 <"$work/cmd" >"$work/ic2.out" 2>"$OUT/input-capture-2.log" &
pid2=$!
exec 3>"$work/cmd"

wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "second consent prompt did not open"; finish; }
sleep 0.7
"$BIN/ri3-agent" user-screenshot -o "$OUT/input-capture-consent.png" >/dev/null
# #9: Enter must NOT approve InputCapture consent even after grace period; A approves.
wtype -k Return
sleep 0.2
if ic_status | jq -e '.prompt.kind == "consent"' >/dev/null; then
    pass "Enter does not approve InputCapture consent"
else
    fail "Enter unexpectedly approved InputCapture consent"
fi
wtype -k a
wait_for "grep -q '^started capabilities=3' $work/ic2.out" && pass "InputCapture consent approved via A key" || { fail "start failed: $(cat "$work/ic2.out")"; finish; }

# #1: Direct impl.portal ConnectToEIS on an active InputCapture session must be rejected (no keylogger!).
active_session=$(grep '^started ' "$work/ic2.out" | sed -n 's/.*session=\([^ ]*\).*/\1/p')
direct_eis=$(gdbus call --session --dest org.freedesktop.impl.portal.desktop.ri3 \
    --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.impl.portal.InputCapture.ConnectToEIS \
    "$active_session" org.ri3.CaptureTest '{}' 2>&1)
echo "$direct_eis" | grep -q 'AccessDenied' \
    && pass "direct impl.portal InputCapture.ConnectToEIS on active session rejected with AccessDenied" \
    || fail "direct InputCapture.ConnectToEIS was not rejected: $direct_eis"

echo "zones" >&3
wait_for "grep -q '^zones set=' $work/ic2.out" || { fail "GetZones failed"; finish; }
zones_line=$(grep '^zones ' "$work/ic2.out" | tail -n1)
zone_set=$(echo "$zones_line" | sed -n 's/zones set=\([0-9]*\) .*/\1/p')
echo "$zones_line" | grep -q 'list=1280x720+0+0' && pass "GetZones returned monitor geometry ($zones_line)" || fail "unexpected zones: $zones_line"

# Barrier 1: valid right edge (1280,0 -> 1280,719); Barrier 2: invalid diagonal (0,0 -> 100,100).
echo "barriers $zone_set 1:1280,0,1280,719 2:0,0,100,100" >&3
wait_for "grep -q '^barriers failed=' $work/ic2.out" || { fail "SetPointerBarriers failed"; finish; }
bar_line=$(grep '^barriers ' "$work/ic2.out" | tail -n1)
[ "$bar_line" = "barriers failed=2" ] && pass "SetPointerBarriers accepted valid right edge and rejected diagonal" || fail "unexpected barriers result: $bar_line"

echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/ic2.out" && pass "EIS receiver connected with keymap" || { fail "EIS connect failed: $(cat "$work/ic2.out")"; finish; }
grep -q '^ei_keymap size=' "$work/ic2.out" && pass "EIS keyboard received XKB keymap" || fail "no keymap received over EIS"
# #7: Second ConnectToEIS on same session rejected.
echo "eis_connect" >&3
wait_for "grep -q '^eis_error ' $work/ic2.out" && pass "second InputCapture ConnectToEIS on same session rejected" || fail "second ConnectToEIS was not rejected"

echo "enable" >&3
wait_for "grep -q '^enabled' $work/ic2.out" || { fail "Enable failed"; finish; }
sleep 0.2
"$BIN/ri3-agent" user-screenshot -o "$OUT/input-capture-armed.png" >/dev/null

# ----- 3. Crossing right barrier with held button/key does NOT activate (#3); clean crossing activates -----
"$PC" vpointer abs 980 500 drag 50 0 >/dev/null
sleep 0.2
ic_status | jq -e '.capturing == false' >/dev/null \
    && pass "crossing barrier while a local mouse button is held does not activate InputCapture" \
    || fail "InputCapture activated while local mouse button was held"

# Move pointer near right edge (x=1250, y=360), then push past x=1280 with relative motion.
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "grep -q '^activated id=.*barrier=1' $work/ic2.out" && pass "crossing right edge triggered Activated(barrier=1)" || { fail "barrier did not trigger: $(cat "$work/ic2.out")"; finish; }
wait_for "grep -q '^ei_start_emulating ' $work/ic2.out" && pass "EIS receiver got start_emulating" || fail "no ei_start_emulating"
act_id=$(grep '^activated ' "$work/ic2.out" | tail -n1 | sed -n 's/.*id=\([0-9]*\) .*/\1/p')
grep -q "^ei_start_emulating seq=$act_id\$" "$work/ic2.out" && pass "EIS start_emulating sequence matches activation_id ($act_id)" || fail "sequence mismatch: $(grep '^ei_start_emulating' "$work/ic2.out")"
sleep 0.1
"$BIN/ri3-agent" user-screenshot -o "$OUT/input-capture-active.png" >/dev/null

# Local input while capturing must go ONLY to EIS, NOT to local-win!
# (wtype sends evdev keycode 1 with a temporary keymap.)
clear_keys
wtype -k a
"$PC" vpointer rel 20 10 click scroll 1 >/dev/null
wait_for "grep -q '^ei_key [0-9]* 1' $work/ic2.out && grep -q '^ei_motion 20.0 10.0' $work/ic2.out && grep -q '^ei_button 272 1' $work/ic2.out && grep -q '^ei_scroll_discrete 0 120' $work/ic2.out" \
    && pass "captured keyboard, pointer motion, button, and scroll delivered over EIS" \
    || fail "missing EIS events: $(cat "$work/ic2.out")"
if grep -q '^key a' "$work/keys"; then
    fail "captured key leaked to local window!"
else
    pass "captured key did not leak to local window"
fi

# ----- 4. Super+Escape immediately releases capture -----
wtype -M logo -k Escape -m logo
wait_for "grep -q '^deactivated id=' $work/ic2.out" && pass "Super+Escape emitted Deactivated" || fail "Super+Escape did not deactivate"
wait_for "grep -q '^ei_stop_emulating' $work/ic2.out" && pass "EIS receiver got stop_emulating" || fail "no ei_stop_emulating"
ic_status | jq -e '.capturing == false' >/dev/null && pass "capture state returned to local desktop" || fail "still capturing"

clear_keys
wtype -k b
wait_for "grep -q '^key b' $work/keys" && pass "local window receives keys again after Super+Escape" || fail "local window did not receive key after release"

# ----- 5. Client Release with cursor_position + Session lock deactivation -----
before_act=$(grep -c '^activated ' "$work/ic2.out")
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "[ \$(grep -c '^activated ' $work/ic2.out) -gt $before_act ]" || { fail "second activation failed"; finish; }
act2=$(grep '^activated ' "$work/ic2.out" | tail -n1 | sed -n 's/.*id=\([0-9]*\) .*/\1/p')
echo "release $act2 640 360" >&3
wait_for "grep -q '^released' $work/ic2.out"
wait_for "ic_status | jq -e '.capturing == false'" && pass "client Release ended capture" || fail "client Release did not end capture"

# Trigger again, then lock the screen -> capture must deactivate immediately and stay off while locked!
before_act=$(grep -c '^activated ' "$work/ic2.out")
before_deact=$(grep -c '^deactivated ' "$work/ic2.out")
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "[ \$(grep -c '^activated ' $work/ic2.out) -gt $before_act ]" || { fail "third activation failed"; finish; }

rm -f "$work/unlock"
"$TC" lock "$work/unlock" >"$work/locker.out" 2>/dev/null &
locker_pid=$!
wait_for "grep -q '^locked' $work/locker.out" || { fail "locker did not lock"; finish; }
wait_for "[ \$(grep -c '^deactivated ' $work/ic2.out) -gt $before_deact ]" && pass "locking session immediately deactivates InputCapture" || fail "locking did not deactivate capture"

before_keys=$(grep -c '^ei_key ' "$work/ic2.out")
wtype -k x
wait_for "grep -q '^key x' $work/locker.out" || fail "locker did not receive key"
after_keys=$(grep -c '^ei_key ' "$work/ic2.out")
[ "$before_keys" -eq "$after_keys" ] && pass "while locked, keys do not reach InputCapture EIS client" || fail "keys leaked to InputCapture while locked"
touch "$work/unlock"
wait "$locker_pid" 2>/dev/null
sleep 0.2

# #6: Disconnecting EIS receiver while capturing immediately emits Deactivated and restores local input!
before_act=$(grep -c '^activated ' "$work/ic2.out")
before_deact=$(grep -c '^deactivated ' "$work/ic2.out")
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "[ \$(grep -c '^activated ' $work/ic2.out) -gt $before_act ]" || { fail "fourth activation failed"; finish; }
echo "eis_disconnect" >&3
wait_for "[ \$(grep -c '^deactivated ' $work/ic2.out) -gt $before_deact ] && ic_status | jq -e '.capturing == false'" \
    && pass "disconnecting EIS receiver immediately emits Deactivated and releases capture" \
    || fail "EIS disconnect did not deactivate capture"
clear_keys
wtype -k c
wait_for "grep -q '^key c' $work/keys" && pass "local keyboard works immediately after EIS receiver disconnects" || fail "local keyboard stuck after EIS disconnect"

# #6: Crossing the armed barrier while EIS is disconnected must NOT activate capture or swallow input!
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
sleep 0.2
ic_status | jq -e '.capturing == false' >/dev/null \
    && pass "barrier does not activate InputCapture when no EIS receiver is connected" \
    || fail "InputCapture activated without a connected EIS receiver"

# ----- 6. Stopping session via IPC notifies client with Disabled + Session::Closed -----
$M -t input-capture '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
wait_for "grep -q '^disabled$' $work/ic2.out && grep -q '^closed$' $work/ic2.out" \
    && pass "stopping InputCapture sends Disabled and Session::Closed" \
    || fail "stop signals missing: $(cat "$work/ic2.out")"
echo quit >&3
exec 3>&-
wait "$pid2" 2>/dev/null
rm -f "$work/cmd"

# #2 (second review): Partially bound EIS receiver (session granted keyboard+pointer, client binds ONLY pointer)
# must capture ONLY pointer and must NOT swallow local keyboard; clicking [Stop] during active capture stops it!
mkfifo "$work/cmd_ptr"
"$IC" --app org.ri3.CaptureTest --capabilities 3 <"$work/cmd_ptr" >"$work/ic_ptr.out" 2>"$OUT/input-capture-ptr.log" &
pid_ptr=$!
exec 3>"$work/cmd_ptr"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "partial-bind consent did not open"; finish; }
$M -t input-capture '{"action":"allow"}' | jq -e '.success' >/dev/null
wait_for "grep -q '^started capabilities=3' $work/ic_ptr.out" || { fail "partial-bind start failed"; finish; }
echo "zones" >&3
wait_for "grep -q '^zones set=' $work/ic_ptr.out"
zs_ptr=$(grep '^zones ' "$work/ic_ptr.out" | tail -n1 | sed -n 's/zones set=\([0-9]*\) .*/\1/p')
echo "barriers $zs_ptr 1:1280,0,1280,719" >&3
wait_for "grep -q '^barriers failed=' $work/ic_ptr.out"
echo "eis_connect_pointer_only" >&3
wait_for "grep -q '^eis_ready' $work/ic_ptr.out"
echo "enable" >&3
wait_for "grep -q '^enabled' $work/ic_ptr.out"
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "grep -q '^activated id=' $work/ic_ptr.out"
clear_keys
wtype -k z
wait_for "grep -q '^key z' $work/keys" \
    && pass "partially bound EIS receiver (pointer-only on kbd+ptr session) does not swallow local keyboard" \
    || fail "partially bound EIS receiver swallowed local keyboard"

# #1 (second review): Clicking [Stop] at local cursor position during active pointer capture stops InputCapture!
sleep 0.2
"$PC" vpointer abs 975 25 click >/dev/null
wait_for "ic_status | jq -e '.sessions == [] and .capturing == false'" 50 \
    && pass "clicking [Stop] pill stops InputCapture even while pointer capture is active" \
    || fail "clicking [Stop] pill during active InputCapture did not stop session"
echo quit >&3
exec 3>&-
wait "$pid_ptr" 2>/dev/null
rm -f "$work/cmd_ptr"

# ----- 7. Explicit persist_mode/restore_token (#8) + grant listing + revocation on Stop -----
mkfifo "$work/cmd3"
"$IC" --app org.ri3.CaptureTest --capabilities 3 --persist-mode 2 <"$work/cmd3" >"$work/ic3.out" 2>"$OUT/input-capture-3.log" &
pid3=$!
exec 3>"$work/cmd3"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\" and .prompt.allow_persist == true'" || { fail "persist prompt did not open"; finish; }
$M -t input-capture '{"action":"allow","remember":true}' | jq -e '.success' >/dev/null || fail "allow remember failed"
wait_for "grep -q '^started capabilities=3' $work/ic3.out" || { fail "persist start failed"; finish; }
tok=$(grep '^started ' "$work/ic3.out" | sed -n 's/.*restore_token=\([^ ]*\).*/\1/p')
[ -n "$tok" ] && pass "Allow & remember issued InputCapture restore_token" || fail "no restore_token on Allow & remember"
ic_status | jq -e '(.grants | length) == 1' >/dev/null \
    && pass "ri3-msg -t input-capture lists remembered grant" \
    || fail "remembered InputCapture grant missing: $(ic_status)"
echo quit >&3
exec 3>&-
wait "$pid3" 2>/dev/null
rm -f "$work/cmd3"

if [ -n "$tok" ]; then
    mkfifo "$work/cmd4"
    "$IC" --app org.ri3.CaptureTest --capabilities 3 --persist-mode 2 --restore-token "$tok" \
        <"$work/cmd4" >"$work/ic4.out" 2>"$OUT/input-capture-4.log" &
    pid4=$!
    exec 3>"$work/cmd4"
    if wait_for "grep -q '^started capabilities=3' $work/ic4.out" 80; then
        pass "restored InputCapture with HMAC-signed restore_token without prompting"
    else
        fail "InputCapture restore_token did not restore without prompting: $(cat "$work/ic4.out")"
        $M -t input-capture '{"action":"deny"}' >/dev/null 2>&1
    fi
    # User stop revokes the remembered grant.
    $M -t input-capture '{"action":"stop","all":true}' | jq -e '.success' >/dev/null
    ic_status | jq -e '(.grants | length) == 0' >/dev/null \
        && pass "user Stop revoked remembered InputCapture grant" \
        || fail "InputCapture grant still present after Stop: $(ic_status)"
    echo quit >&3
    exec 3>&-
    wait "$pid4" 2>/dev/null
    rm -f "$work/cmd4"

    # Re-using the revoked token must now prompt again.
    "$IC" --app org.ri3.CaptureTest --capabilities 3 --persist-mode 2 --restore-token "$tok" \
        </dev/null >"$work/ic5.out" 2>"$OUT/input-capture-5.log" &
    pid5=$!
    if wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" 50; then
        pass "revoked InputCapture restore_token no longer bypasses consent"
        $M -t input-capture '{"action":"deny"}' >/dev/null
    else
        fail "revoked InputCapture restore_token bypassed consent: $(cat "$work/ic5.out")"
    fi
    wait "$pid5" 2>/dev/null
fi


# ----- 8. A receiver that stops reading is disconnected, and the capture ends cleanly -----
# A second local window, on the right half, that logs pointer buttons.
"$PC" pointer ptr-win >"$work/ptr" 2>/dev/null &
ptr_win=$!
wait_for "$M -t get_tree | grep -q '\"name\":\"ptr-win\"'" || { fail "ptr-win did not open"; finish; }
mkfifo "$work/cmd_stall"
"$IC" --app org.ri3.CaptureStall --capabilities 3 <"$work/cmd_stall" >"$work/ic_stall.out" 2>"$OUT/input-capture-stall.log" &
pid_stall=$!
exec 3>"$work/cmd_stall"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent for the stalled receiver did not open"; finish; }
$M -t input-capture '{"action":"allow"}' | jq -e '.success' >/dev/null
wait_for "grep -q '^started capabilities=3' $work/ic_stall.out" || { fail "stalled receiver session did not start"; finish; }
echo "zones" >&3
wait_for "grep -q '^zones set=' $work/ic_stall.out"
zs_stall=$(grep '^zones ' "$work/ic_stall.out" | tail -n1 | sed -n 's/zones set=\([0-9]*\) .*/\1/p')
echo "barriers $zs_stall 1:1280,0,1280,719" >&3
wait_for "grep -q '^barriers failed=' $work/ic_stall.out"
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/ic_stall.out" || { fail "EIS connect failed: $(cat "$work/ic_stall.out")"; finish; }
echo "enable" >&3
wait_for "grep -q '^enabled' $work/ic_stall.out"
ic_status | jq -e '.sessions[0].eis == true' >/dev/null \
    && pass "ri3-msg -t input-capture shows the session's EIS client" \
    || fail "status does not show the EIS client: $(ic_status)"
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "grep -q '^activated id=' $work/ic_stall.out" || { fail "capture for the stalled receiver did not activate"; finish; }
# The client stops reading; a key and a button are held (captured) while ri3's answers to its syncs pile up past the
# limit.
echo "eis_stall" >&3
wait_for "grep -q '^stalled' $work/ic_stall.out"
clear_keys
: >"$work/ptr"
wtype -P a -s 3000 -p a &
held_pid=$!
"$PC" vpointer hold 3000 >/dev/null &
held_button=$!
sleep 0.3
echo "eis_sync 400000" >&3
wait_for "grep -q '^deactivated id=' $work/ic_stall.out && ic_status | jq -e '.capturing == false'" 100 \
    && pass "a receiver that does not read is disconnected: the capture ends with Deactivated ($(grep '^eis_sync_sent' "$work/ic_stall.out"))" \
    || fail "a receiver that does not read keeps the capture: $(cat "$work/ic_stall.out")"
wait_for "ic_status | jq -e '.sessions[0].eis == false'" \
    && pass "ri3 forgets the receiver that does not read (the session stays)" \
    || fail "ri3 still lists the receiver that does not read: $(ic_status)"
grep -q 'ei client does not read what it is sent' "$OUT/input-capture-ri3.log" \
    && pass "ri3 logs why it disconnected the receiver" \
    || fail "no log line about the receiver that does not read"
wait "$held_pid" "$held_button" 2>/dev/null
if grep -q '^key a' "$work/keys" || grep -q '^button 272 pressed' "$work/ptr"; then
    fail "what was held during the capture reached a local window: keys='$(keys_seen)' ptr='$(cat "$work/ptr")'"
else
    pass "the key and the button held during the capture do not reach a local window"
fi
$M -q '[title="^local-win$"] focus'
clear_keys
wtype -k c
wait_for "grep -q '^key c' $work/keys" \
    && pass "local keyboard works after the receiver was disconnected" \
    || fail "local keyboard stuck after the receiver was disconnected: $(keys_seen)"
: >"$work/ptr"
"$PC" vpointer abs 750 500 click >/dev/null
wait_for "grep -q '^button 272 pressed' $work/ptr && grep -q '^button 272 released' $work/ptr" \
    && pass "local clicks work after the receiver was disconnected" \
    || fail "local pointer stuck after the receiver was disconnected: $(cat "$work/ptr")"
echo "eis_resume" >&3
wait_for "grep -q '^ei_disconnected' $work/ic_stall.out" \
    && pass "the receiver learns it was disconnected once it reads again" \
    || fail "the receiver does not see that it was disconnected"
$M -t input-capture '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
echo quit >&3
exec 3>&-
wait "$pid_stall" 2>/dev/null
rm -f "$work/cmd_stall"
kill "$ptr_win" 2>/dev/null


# ----- 9. SetPointerBarriers with more than 64 barriers is turned away -----
mkfifo "$work/cmd_many"
"$IC" --app org.ri3.CaptureMany --capabilities 3 <"$work/cmd_many" >"$work/ic_many.out" 2>"$OUT/input-capture-many.log" &
pid_many=$!
exec 3>"$work/cmd_many"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent for the barrier limit did not open"; finish; }
$M -t input-capture '{"action":"allow"}' | jq -e '.success' >/dev/null
wait_for "grep -q '^started capabilities=3' $work/ic_many.out" || { fail "session for the barrier limit did not start"; finish; }
echo "zones" >&3
wait_for "grep -q '^zones set=' $work/ic_many.out"
zs_many=$(grep '^zones ' "$work/ic_many.out" | tail -n1 | sed -n 's/zones set=\([0-9]*\) .*/\1/p')
echo "barriers_many $zs_many 64" >&3
wait_for "grep -q '^barriers failed_count=0' $work/ic_many.out" \
    && pass "SetPointerBarriers takes 64 barriers" \
    || fail "SetPointerBarriers did not take 64 barriers: $(cat "$work/ic_many.out")"
# xdg-desktop-portal closes a session whose call failed.
echo "barriers_many $zs_many 10000" >&3
wait_for "grep -q '^barriers_error' $work/ic_many.out && grep -q '^closed' $work/ic_many.out" \
    && pass "SetPointerBarriers with 10000 barriers fails and the session closes ($(grep '^barriers_error' "$work/ic_many.out"))" \
    || fail "SetPointerBarriers took 10000 barriers: $(cat "$work/ic_many.out")"
wait_for "ic_status | jq -e '.sessions == []'" \
    && pass "ri3 ends the session that sent too many barriers" \
    || fail "the session that sent too many barriers stays: $(ic_status)"
grep -q 'SetPointerBarriers turned away.*10000 pointer barriers, at most 64' "$OUT/input-capture-ri3.log" \
    && pass "ri3 logs why it turned SetPointerBarriers away" \
    || fail "no log line about the turned away SetPointerBarriers"
echo quit >&3
exec 3>&-
wait "$pid_many" 2>/dev/null
rm -f "$work/cmd_many"


# ----- 10. A receiver that keeps binding its seat (each keyboard a keymap descriptor) is disconnected -----
mkfifo "$work/cmd_rebind"
"$IC" --app org.ri3.CaptureRebind --capabilities 3 <"$work/cmd_rebind" >"$work/ic_rebind.out" 2>"$OUT/input-capture-rebind.log" &
pid_rebind=$!
exec 3>"$work/cmd_rebind"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\"'" || { fail "consent for the rebinding receiver did not open"; finish; }
$M -t input-capture '{"action":"allow"}' | jq -e '.success' >/dev/null
wait_for "grep -q '^started capabilities=3' $work/ic_rebind.out" || { fail "rebinding receiver session did not start"; finish; }
echo "zones" >&3
wait_for "grep -q '^zones set=' $work/ic_rebind.out"
zs_rebind=$(grep '^zones ' "$work/ic_rebind.out" | tail -n1 | sed -n 's/zones set=\([0-9]*\) .*/\1/p')
echo "barriers $zs_rebind 1:1280,0,1280,719" >&3
wait_for "grep -q '^barriers failed=' $work/ic_rebind.out"
echo "eis_connect" >&3
wait_for "grep -q '^eis_ready' $work/ic_rebind.out" || { fail "EIS connect failed: $(cat "$work/ic_rebind.out")"; finish; }
echo "enable" >&3
wait_for "grep -q '^enabled' $work/ic_rebind.out"
"$PC" vpointer abs 980 500 rel 50 0 >/dev/null
wait_for "grep -q '^activated id=' $work/ic_rebind.out" || { fail "capture for the rebinding receiver did not activate"; finish; }
# It reads nothing and binds 20 times, with and without the keyboard by turns.
echo "eis_stall" >&3
wait_for "grep -q '^stalled' $work/ic_rebind.out"
echo "eis_rebind 20" >&3
wait_for "grep -q '^deactivated id=' $work/ic_rebind.out && ic_status | jq -e '.capturing == false and .sessions[0].eis == false'" \
    && pass "a receiver that keeps binding its seat is disconnected: the capture ends with Deactivated" \
    || fail "a receiver that keeps binding its seat stays: $(ic_status | jq -c '{capturing, sessions}')"
grep -q 'disconnecting EIS client that binds its seat too often' "$OUT/input-capture-ri3.log" \
    && pass "ri3 logs why it disconnected the rebinding receiver" \
    || fail "no log line about the rebinding receiver"
$M -q '[title="^local-win$"] focus'
clear_keys
wtype -k d
wait_for "grep -q '^key d' $work/keys" \
    && pass "local keyboard works after the rebinding receiver was disconnected" \
    || fail "local keyboard stuck after the rebinding receiver was disconnected: $(keys_seen)"
echo "eis_resume" >&3
wait_for "grep -q '^ei_disconnected' $work/ic_rebind.out" \
    && pass "the rebinding receiver learns it was disconnected" \
    || fail "the rebinding receiver does not see that it was disconnected"
$M -t input-capture '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
echo quit >&3
exec 3>&-
wait "$pid_rebind" 2>/dev/null
rm -f "$work/cmd_rebind"

finish
