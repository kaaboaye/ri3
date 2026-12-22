#!/bin/sh
# Runs a script inside a headless ri3 that has what the desktop portals need, like a real session: a session bus,
# PipeWire, WirePlumber and xdg-desktop-portal with ri3's portal files (set up as docs/running.md describes).
# Everything lives in a private runtime directory and ends with the script.
#
#     tests/e2e/with-portal.sh debug|release WIDTHxHEIGHT[,WIDTHxHEIGHT…] SCRIPT [CONFIG]
#
# Logs go to target/e2e/NAME-*.log. The script gets $BIN (the build's directory), $APPS (where the .desktop files of apps
# the portal should know belong) and $PORTAL (the command that starts xdg-desktop-portal, which runs already).
# RI3_E2E_PROGRAM=ri3-session runs it in a ri3 that can be restarted.
set -u
name=$(basename "$3" .sh)

if [ "$1" = inside ]; then
    work=$(mktemp -d "$XDG_RUNTIME_DIR/portal.XXXXXX")
    export APPS="$work/data/applications"
    mkdir -p "$work/portals" "$work/config/xdg-desktop-portal" "$APPS"
    cp /usr/share/xdg-desktop-portal/portals/gtk.portal /src/contrib/ri3.portal "$work/portals/"
    cp /src/contrib/ri3-portals.conf "$work/config/xdg-desktop-portal/"
    dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP I3SOCK 2>/dev/null
    export PORTAL="env XDG_DESKTOP_PORTAL_DIR=$work/portals XDG_CONFIG_HOME=$work/config XDG_DATA_HOME=$work/data \
        /usr/lib/xdg-desktop-portal -r"
    # When it ends before the script, the log says how (once it ended in the middle of screencast.sh).
    { $PORTAL; echo "xdg-desktop-portal ended with $? at $(date +%T.%N)"; } >"/src/target/e2e/$name-xdp.log" 2>&1 &
    gdbus wait --session --timeout 10 org.freedesktop.portal.Desktop
    # Scripts end with 0 after their checks, failed or not: anything else is a failure, or a signal that ended them in
    # the middle without a word (SIGPIPE ended screencast.sh so on 2026-12-22).
    "$3"
    script_status=$?
    [ "$script_status" = 0 ] || echo "FAIL $name.sh ended with $script_status"
    # The portal on the bus is still one of $PORTAL, else somebody else ended it in the middle (a script that ends it
    # starts it again, app-shortcuts.sh; one that D-Bus starts for the next call has none of the settings above).
    owner=$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.GetConnectionUnixProcessID org.freedesktop.portal.Desktop 2>/dev/null |
        sed 's/.* \([0-9]*\),)$/\1/')
    tr '\0' '\n' <"/proc/${owner:-0}/environ" 2>/dev/null | grep -qx "XDG_DESKTOP_PORTAL_DIR=$work/portals" ||
        echo "FAIL xdg-desktop-portal ended before the script: $(grep 'ended with' "/src/target/e2e/$name-xdp.log")"
    "$BIN/ri3-msg" -q exit
    exit
fi

export BIN="/src/target/$1"
cd /src || exit 1
mkdir -p target/e2e
XDG_RUNTIME_DIR=$(mktemp -d /tmp/ri3-portal.XXXXXX)
# What apps were allowed must not stay for the next run.
export XDG_RUNTIME_DIR XDG_STATE_HOME="$XDG_RUNTIME_DIR/state" DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile >"target/e2e/$name-dbus.log" 2>&1 &
bus=$!
pipewire >"target/e2e/$name-pipewire.log" 2>&1 &
pipewire=$!
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && [ -S "$XDG_RUNTIME_DIR/bus" ] && break; sleep 0.1; done
wireplumber >"target/e2e/$name-wireplumber.log" 2>&1 &
wireplumber=$!
# Without Xwayland, which none of these scripts needs: run-all.sh runs them beside scenarios that do, and all X11
# displays of the container (:0 to :32) are shared.
# ri3's status goes through a file, past the pipe: one the timeout ended had a script that hung.
{
    NO_COLOR=1 timeout 170 "$BIN/${RI3_E2E_PROGRAM:-ri3}" --backend "${RI3_E2E_BACKEND:-headless}" --headless-outputs "$2" \
        -c "/src/tests/e2e/${4:-test.config}" --no-xwayland --exec "/src/tests/e2e/with-portal.sh inside - $3" 2>&1 </dev/null
    echo $? >"$XDG_RUNTIME_DIR/ri3-status"
} | tee "target/e2e/$name-ri3.log" | grep --line-buffered -v " INFO \| WARN \| DEBUG "
status=$(cat "$XDG_RUNTIME_DIR/ri3-status" 2>/dev/null)
[ "$status" = 0 ] || echo "FAIL ri3 exited with ${status:-no status}"
kill "$wireplumber" "$pipewire"
sleep 0.3
# The portal and what D-Bus started for it end with the bus.
kill "$bus"
wait 2>/dev/null
rm -rf "$XDG_RUNTIME_DIR"
