#!/bin/sh
# Shortcuts apps have everywhere, through xdg-desktop-portal (GlobalShortcuts): the question, push-to-talk on a single key
# held through everything that could lose its release, whose keys win, restarts. Run it with
#
#     ./dev env RI3_E2E_PROGRAM=ri3-session tests/e2e/with-portal.sh debug 1280x720 /src/tests/e2e/app-shortcuts.sh app-shortcuts.config
#
# The app is crates/ri3/examples/shortcuts_client.rs. Keys come from wtype, which takes the way of a real keyboard;
# real ones are in tests/vm. The focused window prints what it sees of the keyboard.
set -u
M=$BIN/ri3-msg
E=/src/target/e2e
work=$(mktemp -d /tmp/ri3-shortcuts.XXXXXX) || exit 1
extra=$E/app-shortcuts-extra.config
failures=0
pass() { echo "ok   $*"; }
fail() { echo "FAIL $*"; failures=$((failures + 1)); }
check() { # description got want
    if [ "$2" = "$3" ]; then pass "$1: $2"; else fail "$1: got '$2', want '$3'"; fi
}
wait_for() { # condition [tenths of a second]
    n=0
    while ! eval "$1" >/dev/null 2>&1; do
        n=$((n + 1))
        [ "$n" -ge "${2:-50}" ] && return 1
        sleep 0.1
    done
}
ask() { $M -t shortcuts "${1:-}"; }
question() { ask | jq -e '.question != null'; }
app() { # name app-id args…: starts an app; its output is in $work/name, ending its stdin ends it
    name=$1
    shift
    printf '[Desktop Entry]\nType=Application\nName=%s\nExec=true\n' "$1" >"$APPS/$1.desktop"
    # The portal learns of a new .desktop file from a file monitor, late on a busy machine: once the app's registration
    # came first ("App info not found", on the GPU in a full run). A registration of a connection that ends at once
    # works only when it knows the file.
    wait_for "gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop \
        --method org.freedesktop.host.portal.Registry.Register '$1' '{}'" || fail "the portal does not know $1"
    mkfifo "$work/$name.in"
    sleep 100 >"$work/$name.in" &
    echo $! >"$work/$name.pid"
    "$BIN/examples/shortcuts_client" "$@" <"$work/$name.in" >"$work/$name" 2>&1 &
}
end() { kill "$(cat "$work/$1.pid")"; sleep 0.3; }
ready() { wait_for "grep -q '^ready' $work/$1" || fail "$1 is not ready: $(cat "$work/$1")"; }
# What the app heard since the last look, without times: `pressed talk, released talk`.
heard() {
    sleep "${2:-0.2}"
    unseen "$1" | sed 's/ [0-9][0-9]*//; s/ token//' | grep '^pressed\|^released\|^changed' |
        paste -sd, | sed 's/,\([^ ]\)/, \1/g'
    wc -l <"$work/$1" >"$work/$1.seen"
}
unseen() { tail -n "+$(($(cat "$work/$1.seen" 2>/dev/null || echo 0) + 1))" "$work/$1"; }
heard_release() { wait_for "unseen $1 | grep -q '^released'"; }
hold() { wtype -P "$1" -s "$2" -p "$1"; } # key milliseconds
typed() { tr '\n' ' ' <"$work/keys"; : >"$work/keys"; }
# What the window got, once the release of KEY is among it: the test client writes the keys down as they come, after
# wtype ended (read at once, a full run on the GPU found only the press).
typed_up() { wait_for "grep -qx 'up $1' $work/keys"; typed; } # key

# ri3-session starts the ri3 this script comes from.
session=$$
until [ "$(cat "/proc/$session/comm")" = ri3-session ]; do session=$(awk '{ print $4 }' "/proc/$session/stat"); done

"$BIN/examples/test_client" keys typed >>"$work/keys" &
wait_for "grep -q focus $work/keys"
: >"$work/keys"

# ----- the question -----
app talk org.ri3.Talk "talk=Talk while held=Scroll_Lock" "note=New note=CTRL+ALT+n" "taken=Taken=F8" "letter=A letter=a" "none=Nothing proposed"
wait_for question || fail "no question for new shortcuts"
wtype -k Return
sleep 0.2
question >/dev/null && pass "Return typed while the question appears does not answer it" || fail "answered by accident"
ask | jq -r '.question.shortcuts[] | "     \(.id): \(.trigger)  \(.note)"'
sleep 0.7
"$BIN/ri3-agent" user-screenshot -o "$E/app-shortcuts-question.png" >/dev/null
wtype -k Down -k space; wtype -M ctrl -k F8 -m ctrl
check "other keys can be pressed for a shortcut" "$(ask | jq -r '.question.shortcuts[1].trigger')" CTRL+F8
wtype -k Down -k space; wtype -k F8
check "a key of the config stays the user's" "$(ask | jq -r '.question.shortcuts[2] | "\(.trigger) \(.note)"')" 'null F8 belongs to your binding for "exec touch /tmp/ri3-shortcuts-f8"'
wtype -k Return
ready talk
check "the app is told its keys" "$(grep -c '^bound' "$work/talk") $(grep '^bound talk\|^bound note' "$work/talk" | paste -sd,)" "5 bound talk [Scroll Lock] Talk while held,bound note [Ctrl+F8] New note"
typed >/dev/null

# ----- push-to-talk -----
hold Scroll_Lock 700
heard_release talk
times=$(awk '/^pressed talk/ { down = $3 } /^released talk/ { print $3 - down }' "$work/talk")
[ "${times:-0}" -ge 650 ] && [ "$times" -lt 1200 ] && pass "the app knows how long it was held" || fail "held 700 ms, the app saw '$times'"
grep -q '^pressed talk .* token' "$work/talk" && pass "it may raise a window" || fail "no activation token"
check "press and release, once each" "$(heard talk)" "pressed talk, released talk"
check "the window with the focus sees nothing" "$(typed)" ""

hold Scroll_Lock 2500 &
sleep 0.2
$M -q 'workspace 2'; $M -q 'workspace 1'; $M -q 'mode other'; $M -q reload
"$BIN/examples/test_client" keys second >"$work/second.keys" & second=$!
sleep 0.4
wtype 'typed meanwhile'
check "held through focus, workspace, mode and reload, and while a program types" "$(heard talk)" "pressed talk"
check "what it types arrives" "$(grep -c '^key' "$work/second.keys")" 15
heard_release talk
check "then released" "$(heard talk)" "released talk"
grep Scroll "$work/second.keys" "$work/keys" && fail "the key leaked"
kill $second
sleep 0.2

# ----- the lock screen -----
hold Scroll_Lock 900 &
sleep 0.3
"$BIN/examples/test_client" lock "$work/unlock" >"$work/locker" &
sleep 0.4
check "locking releases the key" "$(heard talk 0)" "pressed talk, released talk"
sleep 0.5
hold Scroll_Lock 100
check "no shortcut while locked" "$(heard talk)" ""
check "the key goes to the lock screen" "$(grep -c '^key' "$work/locker")" 1
app late org.ri3.Late "go=Go=F9"
sleep 0.5
question >/dev/null && fail "a question behind the lock screen" || pass "no question while locked"
touch "$work/unlock"
wait_for question && pass "it comes after unlocking" || fail "the question was lost"
ask '{"action":"cancel"}' >/dev/null
ready late
check "an app the user refuses is told" "$(head -n1 "$work/late")" "refused 1"
hold F9 50
check "and gets nothing" "$(heard late)" ""
end late
hold Scroll_Lock 50
check "after unlocking shortcuts work" "$(heard talk)" "pressed talk, released talk"

# ----- whose key it is -----
typed >/dev/null
echo "bindsym Scroll_Lock exec touch $work/mine" >"$extra"
$M -q reload
hold Scroll_Lock 50
check "the user's binding wins" "$(heard talk) $(wait_for "[ -e $work/mine ]" && echo ran)" " ran"
: >"$extra"
$M -q reload
$M -q 'mode other'
hold Scroll_Lock 50
check "also in a binding mode" "$(heard talk) $($M -t get_binding_state | jq -r .name)" " default"
app bound org.ri3.Bound "talk=Talk=Pause"
ready bound
check "with a line in the config nothing is asked" "$(head -n1 "$work/bound")" "bound talk [F7, F6] Talk"
hold F7 300
check "the config's key is held too" "$(heard bound)" "pressed talk, released talk"
$M -q 'global org.ri3.Bound talk'
check "ri3-msg presses it" "$(heard bound)" "pressed talk, released talk"
"$BIN/examples/test_client" shortcuts greedy >"$work/greedy" &
greedy=$!
wait_for "grep -q ^active $work/greedy"
hold Scroll_Lock 50
check "a window that wants all keys gets them" "$(heard talk) $(grep -c '^key' "$work/greedy")" " 1"
hold F7 50
check "but not those of --inhibited lines" "$(heard bound) $(grep -c '^key' "$work/greedy")" "pressed talk, released talk 1"
kill $greedy
sleep 0.2
end bound
typed >/dev/null

# ----- changing and revoking -----
check "keys somebody has are refused" "$(ask '{"action":"bind","app_id":"org.ri3.Talk","shortcut":"none","trigger":"Scroll_Lock"}' | jq -r .error)" "Scroll Lock belongs to org.ri3.Talk (Talk while held)"
ask '{"action":"bind","app_id":"org.ri3.Talk","shortcut":"talk","trigger":"Mod4+Pause"}' >/dev/null
check "the app hears of new keys" "$(heard talk | cut -d, -f1)" "changed talk [Super+Pause]"
wtype -M logo -k Pause -m logo
check "and they work" "$(heard talk)" "pressed talk, released talk"
typed >/dev/null
hold Scroll_Lock 50
check "the old one is the window's again" "$(typed_up Scroll_Lock)" "key Scroll_Lock up Scroll_Lock "
app second org.ri3.Talk "talk=Talk while held=Scroll_Lock" "note=New note"
ready second
check "known shortcuts need no question" "$(head -n1 "$work/second")" "bound talk [Super+Pause] Talk while held"
wtype -M logo -k Pause -m logo
check "of two instances the newer one gets it" "$(heard talk)/$(heard second)" "/pressed talk, released talk"
end second
app list org.ri3.Talk --list
ready list
check "what is bound can be listed" "$(grep -c '^bound' "$work/list")" 5
end list
ask '{"action":"configure","app_id":"org.ri3.Talk"}' >/dev/null
sleep 0.7
wtype -k space; wtype -k Scroll_Lock; wtype -k Return
check "the list on the screen changes keys" "$(heard talk | cut -d, -f1)" "changed talk [Scroll Lock]"
ask '{"action":"forget","app_id":"org.ri3.Talk","shortcut":"note"}' >/dev/null
check "one can be revoked" "$(heard talk | grep -c note)" 0

# ----- restarts -----
hold Scroll_Lock 1500 &
sleep 0.3
$M -q restart
heard_release talk
check "a restart releases the key" "$(heard talk 0)" "pressed talk, released talk"
sleep 1.5
wait_for "[ \"\$($M -t shortcuts | jq .portal)\" = true ]"
hold Scroll_Lock 100
check "the app keeps its shortcuts over it" "$(heard talk 0.5)" "pressed talk, released talk"
hold Scroll_Lock 2500 &
sleep 1
kill -9 "$(pgrep -x ri3 -P "$session")"
heard_release talk
check "so does a crash" "$(heard talk 0)" "pressed talk, released talk"
sleep 2
hold Scroll_Lock 100
check "and the shortcut works again" "$(heard talk 0.5)" "pressed talk, released talk"
app short org.ri3.Talk "talk=Talk while held"
ready short
$M -q restart
end short
sleep 1.5
hold Scroll_Lock 100
check "an app that ended meanwhile does not get in the way" "$(heard talk 0.5)" "pressed talk, released talk"

# The portal on this session bus, not by its command line: the other portal scenarios run theirs side by side in this
# container with the same one (it ended screencast.sh's in the middle, in full runs).
portal=$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
    --method org.freedesktop.DBus.GetConnectionUnixProcessID org.freedesktop.portal.Desktop | sed 's/.* \([0-9]*\),)$/\1/')
kill "$portal"
wait_for "! kill -0 $portal" || fail "xdg-desktop-portal $portal did not end"
sleep 0.5
typed >/dev/null
hold Scroll_Lock 50
check "without the portal service the key is the window's" "$(typed_up Scroll_Lock)" "key Scroll_Lock up Scroll_Lock "
$PORTAL >>"$E/app-shortcuts-xdp.log" 2>&1 &
gdbus wait --session --timeout 10 org.freedesktop.portal.Desktop
app again org.ri3.Talk "talk=Talk while held"
ready again
hold Scroll_Lock 50
check "an app that registers again has them at once" "$(heard again)" "pressed talk, released talk"

ask '{"action":"forget","app_id":"org.ri3.Talk"}' >/dev/null
end again
app anew org.ri3.Talk "talk=Talk while held=Scroll_Lock"
wait_for question && pass "after revoking everything it has to ask" || fail "no question"
ask '{"action":"never"}' >/dev/null
ready anew
end anew
app never org.ri3.Talk "talk=Talk while held=Scroll_Lock"
ready never
check "never means never" "$(head -n1 "$work/never")" "refused 1"
app last org.ri3.Last --list
ready last
$M -q exit
wait_for "grep -q closed $work/last" && pass "when ri3 exits the app is told" || fail "nobody told the app"

rm -rf "${work:?}"
: >"$extra"
if [ "$failures" -eq 0 ]; then echo "app-shortcuts: all checks passed"; else echo "app-shortcuts: $failures check(s) failed"; fi
