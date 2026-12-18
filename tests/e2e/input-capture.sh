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

register_app org.ri3.CaptureTest

echo "portal InputCapture SupportedCapabilities: $(gdbus call --session --dest org.freedesktop.portal.Desktop \
    --object-path /org/freedesktop/portal/desktop --method org.freedesktop.DBus.Properties.Get \
    org.freedesktop.portal.InputCapture SupportedCapabilities)"

"$TC" keys local-win >"$work/keys" 2>/dev/null &
wait_for "grep -q '^focus' $work/keys" || { fail "local-win did not open"; finish; }
clear_keys

# ----- 1. Consent denial -----
"$IC" --app org.ri3.CaptureTest --capabilities 3 </dev/null >"$work/ic1.out" 2>"$OUT/input-capture-1.log" &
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
wtype -k Return
wait_for "grep -q '^started capabilities=3' $work/ic2.out" && pass "InputCapture consent approved" || { fail "start failed: $(cat "$work/ic2.out")"; finish; }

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

echo "enable" >&3
wait_for "grep -q '^enabled' $work/ic2.out" || { fail "Enable failed"; finish; }
sleep 0.2
"$BIN/ri3-agent" user-screenshot -o "$OUT/input-capture-armed.png" >/dev/null

# ----- 3. Crossing right barrier activates capture and redirects input to EIS -----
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

# ----- 6. Stopping session via IPC notifies client with Disabled + Session::Closed -----
$M -t input-capture '{"action":"stop","all":true}' | jq -e '.success' >/dev/null || fail "IPC stop failed"
wait_for "grep -q '^disabled$' $work/ic2.out && grep -q '^closed$' $work/ic2.out" \
    && pass "stopping InputCapture sends Disabled and Session::Closed" \
    || fail "stop signals missing: $(cat "$work/ic2.out")"
echo quit >&3
exec 3>&-
wait "$pid2" 2>/dev/null
rm -f "$work/cmd"

# ----- 7. Explicit persist_mode/restore_token for InputCapture -----
mkfifo "$work/cmd3"
"$IC" --app org.ri3.CaptureTest --capabilities 3 --persist-mode 2 <"$work/cmd3" >"$work/ic3.out" 2>"$OUT/input-capture-3.log" &
pid3=$!
exec 3>"$work/cmd3"
wait_for "ic_status | jq -e '.prompt.kind == \"consent\" and .prompt.allow_persist == true'" || { fail "persist prompt did not open"; finish; }
$M -t input-capture '{"action":"allow","remember":true}' | jq -e '.success' >/dev/null || fail "allow remember failed"
wait_for "grep -q '^started capabilities=3' $work/ic3.out" || { fail "persist start failed"; finish; }
tok=$(grep '^started ' "$work/ic3.out" | sed -n 's/.*restore_token=\([^ ]*\).*/\1/p')
[ -n "$tok" ] && pass "Allow & remember issued InputCapture restore_token" || fail "no restore_token on Allow & remember"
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
        pass "restored InputCapture with restore_token without prompting"
    else
        fail "InputCapture restore_token did not restore without prompting: $(cat "$work/ic4.out")"
        $M -t input-capture '{"action":"deny"}' >/dev/null 2>&1
    fi
    echo quit >&3
    exec 3>&-
    wait "$pid4" 2>/dev/null
    rm -f "$work/cmd4"
fi

finish
