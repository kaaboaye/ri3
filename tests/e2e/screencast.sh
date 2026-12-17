#!/bin/sh
# Screen casting a window group through xdg-desktop-portal and PipeWire, the way Chromium does it.
#
# Without arguments (from run-all.sh) this starts a session bus, PipeWire and WirePlumber in a private runtime
# directory, then a headless ri3 that runs this script again with `inside`. Inside, it starts
# xdg-desktop-portal with ri3's portal files, builds the developer's layout (a tabbed group on the left, a
# window on the right), asks the *frontend* portal for a screen cast with the test client, picks the group
# through `ri3-msg -t screencast`, and checks the frames while the group changes: tab switch, a window moved
# in, its workspace hidden, the group resized. Then an output cast with persist_mode, restored without asking.
# Frames land in target/e2e/screencast-*.png.
set -u

if [ "${1:-}" != inside ]; then
    cd /src || exit 1
    mkdir -p target/e2e
    rt=$(mktemp -d /tmp/ri3-screencast.XXXXXX)
    chmod 700 "$rt"
    export XDG_RUNTIME_DIR="$rt"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$rt/bus"
    dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile >target/e2e/screencast-dbus.log 2>&1 &
    bus=$!
    pipewire >target/e2e/screencast-pipewire.log 2>&1 &
    pw=$!
    for _ in $(seq 50); do [ -S "$rt/pipewire-0" ] && [ -S "$rt/bus" ] && break; sleep 0.1; done
    wireplumber >target/e2e/screencast-wireplumber.log 2>&1 &
    wp=$!
    NO_COLOR=1 timeout 170 target/debug/ri3 --backend headless --headless-outputs 1280x720 \
        -c /src/tests/e2e/test.config --exec "/src/tests/e2e/screencast.sh inside" 2>&1 </dev/null \
        | tee target/e2e/screencast.log | grep --line-buffered -v " INFO \| WARN \| DEBUG "
    status=$?
    kill "$wp" "$pw" 2>/dev/null
    sleep 0.3
    kill "$bus" 2>/dev/null
    wait 2>/dev/null
    rm -rf "$rt"
    exit $status
fi

msg=/src/target/debug/ri3-msg
client=/src/target/debug/examples/screencast_client
out=/src/target/e2e
work=$(mktemp -d /tmp/ri3-screencast-work.XXXXXX)
failures=0
fail() { echo "FAIL: $*"; failures=$((failures + 1)); }
pass() { echo "ok: $*"; }

finish() {
    exec 3>&- 2>/dev/null
    [ -n "${portal_pid:-}" ] && kill "$portal_pid" 2>/dev/null
    rm -rf "$work"
    if [ "$failures" -eq 0 ]; then echo "screencast: all checks passed"; else echo "screencast: $failures check(s) failed"; fi
    $msg -q exit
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

snap() { # name → waits for the next frame, prints "WxH top-color"
    echo "snap $1" >&3
    if ! wait_for "grep -q '^snap $1 ' $work/client.out" 100; then
        echo "none none"
        return
    fi
    line=$(grep "^snap $1 " "$work/client.out")
    size=$(echo "$line" | cut -d' ' -f3)
    top=$(echo "$line" | sed -n 's/.* top=\([0-9a-f]*\):.*/\1/p')
    echo "$size $top"
}

# xdg-desktop-portal with ri3's portal definition and config (as docs/running.md installs them).
mkdir -p "$work/portals" "$work/config/xdg-desktop-portal"
cp /usr/share/xdg-desktop-portal/portals/gtk.portal /src/contrib/ri3.portal "$work/portals/"
cp /src/contrib/ri3-portals.conf "$work/config/xdg-desktop-portal/"
dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP I3SOCK 2>/dev/null
XDG_DESKTOP_PORTAL_DIR="$work/portals" XDG_CONFIG_HOME="$work/config" \
    /usr/lib/xdg-desktop-portal -r >"$out/screencast-portal.log" 2>&1 &
portal_pid=$!
wait_for "gdbus introspect --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop | grep -q ScreenCast" 100 \
    || { fail "xdg-desktop-portal has no ScreenCast"; finish; }
version=$(gdbus call --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop \
    --method org.freedesktop.DBus.Properties.Get org.freedesktop.portal.ScreenCast AvailableSourceTypes)
echo "portal ScreenCast AvailableSourceTypes: $version"

# The developer's layout: workspace 1 split in two, a tabbed group of two terminals on the left (red, green),
# a terminal on the right (grey).
open_foot red cc2222
$msg -q '[class="red"] focus; split h; layout tabbed'
open_foot green 22aa22
$msg -q 'focus parent'
open_foot grey 777777
red=$(con_of_class red)
group=$($msg -t get_tree | jq -r --argjson id "$red" '.. | objects | select(.nodes? | any(.id == $id)) | .id')
echo "group: $($msg -t get_tree | jq -r ".. | objects | select(.id == $group) | .layout") container $group"

# An app asks for a window or a screen; the picker opens and the test picks the group.
mkfifo "$work/cmd"
$client --types 3 --cursor-mode 1 --out "$out" <"$work/cmd" >"$work/client.out" 2>"$out/screencast-client.log" &
exec 3>"$work/cmd"
wait_for "$msg -t screencast | jq -e '.picker != null'" 100 || { fail "the picker did not open"; finish; }
echo "picker offers:"
$msg -t screencast | jq -r '.picker.candidates[] | "  \(.hint)  \(.kind)  \(.label)  (\(.detail))"'
$msg -t screencast "{\"action\":\"pick\",\"con_id\":$group}" | jq -e .success >/dev/null || fail "pick"
wait_for "grep -q '^started' $work/client.out" 100 || { fail "the cast did not start: $(cat "$work/client.out")"; finish; }
grep '^started' "$work/client.out"
$msg -t screencast | jq -c '.casts[] | {id, label, state, size}'

set -- $(snap initial)
size0=$1
[ "$2" = 22aa22 ] && pass "the group shows its selected tab (green) at $1" || fail "initial frame: $*"

$msg -q '[class="red"] focus'
set -- $(snap tab)
[ "$2" = cc2222 ] && [ "$1" = "$size0" ] && pass "switching tabs switches the stream (red)" || fail "after the tab switch: $*"

# A third terminal, always printing, is moved into the group from the right side.
$msg -q '[class="grey"] focus'
open_foot blue 2222cc sh -c 'while :; do date +%T.%N; sleep 0.1; done'
$msg -q "[con_id=$group] mark share"
$msg -q '[class="blue"] move container to mark share'
set -- $(snap moved)
[ "$2" = 2222cc ] && [ "$1" = "$size0" ] && pass "a window moved into the group shows up (blue)" || fail "after moving a window in: $*"
echo "group now: $($msg -t screencast | jq -r '.casts[0].label')"

# The group's workspace goes away: the stream keeps following it.
$msg -q 'workspace 2'
set -- $(snap hidden)
[ "$2" = 2222cc ] && [ "$1" = "$size0" ] && pass "frames keep coming while the workspace is hidden" || fail "hidden: $*"
set -- $(snap hidden2)
[ "$2" = 2222cc ] && pass "…and keep updating (ticking terminal)" || fail "hidden, second frame: $*"

# The group gets the whole (hidden) workspace: the stream is renegotiated to the new size.
$msg -q '[class="grey"] move container to workspace 3'
sleep 0.5
set -- $(snap resized)
if [ "$1" != "$size0" ] && [ "$2" = 2222cc ]; then
    pass "the stream follows the group's size ($size0 → $1)"
else
    fail "after resizing: $* (was $size0)"
fi

echo quit >&3
exec 3>&-
wait_for "grep -q '^closed' $work/client.out" 50 || fail "the client did not close"
wait_for "$msg -t screencast | jq -e '.casts == []'" 50 && pass "closing the session ends the cast" || fail "cast still running"

# An output with the pointer drawn in, remembered (persist_mode 2) and restored without asking.
$msg -q 'workspace 1'
rm -f "$work/cmd" && mkfifo "$work/cmd"
: >"$work/client.out"
$client --types 1 --cursor-mode 2 --persist-mode 2 --out "$out" <"$work/cmd" >"$work/client.out" 2>>"$out/screencast-client.log" &
exec 3>"$work/cmd"
wait_for "$msg -t screencast | jq -e '.picker != null'" 100 || { fail "the picker did not open for the output"; finish; }
hint=$($msg -t screencast | jq -r '.picker.candidates[] | select(.kind == "output") | .hint')
$msg -t screencast "{\"action\":\"pick\",\"hint\":\"$hint\"}" >/dev/null
wait_for "grep -q '^started' $work/client.out" 100 || { fail "the output cast did not start"; finish; }
token=$(sed -n 's/.*restore_token=\([^ ]*\).*/\1/p' "$work/client.out")
set -- $(snap output)
[ "$1" = 1280x720 ] && pass "output cast at 1280x720" || fail "output frame: $*"
echo quit >&3
exec 3>&-
wait_for "grep -q '^closed' $work/client.out" 50

if [ -n "$token" ]; then
    rm -f "$work/cmd" && mkfifo "$work/cmd"
    : >"$work/client.out"
    $client --types 1 --cursor-mode 2 --persist-mode 2 --restore-token "$token" --out "$out" \
        <"$work/cmd" >"$work/client.out" 2>>"$out/screencast-client.log" &
    exec 3>"$work/cmd"
    if wait_for "grep -q '^started' $work/client.out" 100; then
        pass "restored with the token, without the picker"
    else
        fail "restore: $(cat "$work/client.out"), picker: $($msg -t screencast | jq -c .picker)"
        $msg -t screencast '{"action":"cancel"}' >/dev/null
    fi
    echo quit >&3
    exec 3>&-
    wait_for "grep -q '^closed' $work/client.out" 50
else
    fail "no restore token"
fi

finish
