#!/bin/sh
# Runs a script inside a headless ri3 that has what screen sharing needs, like a real session: a session bus,
# PipeWire, WirePlumber and xdg-desktop-portal with ri3's portal files (set up as docs/running.md describes).
# Everything lives in a private runtime directory and ends with the script.
#
#     tests/e2e/with-portal.sh debug|release WIDTHxHEIGHT SCRIPT
#
# Logs go to target/e2e/portal-*.log. The script gets $BIN (the build's directory).
set -u

if [ "$1" = inside ]; then
    work=$(mktemp -d "$XDG_RUNTIME_DIR/portal.XXXXXX")
    mkdir -p "$work/portals" "$work/config/xdg-desktop-portal"
    cp /usr/share/xdg-desktop-portal/portals/gtk.portal /src/contrib/ri3.portal "$work/portals/"
    cp /src/contrib/ri3-portals.conf "$work/config/xdg-desktop-portal/"
    dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP I3SOCK 2>/dev/null
    XDG_DESKTOP_PORTAL_DIR="$work/portals" XDG_CONFIG_HOME="$work/config" \
        /usr/lib/xdg-desktop-portal -r >/src/target/e2e/portal-xdp.log 2>&1 &
    portal=$!
    gdbus wait --session --timeout 10 org.freedesktop.portal.Desktop
    "$2"
    kill "$portal" 2>/dev/null
    "$BIN/ri3-msg" -q exit
    exit
fi

export BIN="/src/target/$1"
cd /src || exit 1
mkdir -p target/e2e
XDG_RUNTIME_DIR=$(mktemp -d /tmp/ri3-portal.XXXXXX)
export XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
dbus-daemon --session --address="$DBUS_SESSION_BUS_ADDRESS" --nofork --nopidfile >target/e2e/portal-dbus.log 2>&1 &
bus=$!
pipewire >target/e2e/portal-pipewire.log 2>&1 &
pipewire=$!
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && [ -S "$XDG_RUNTIME_DIR/bus" ] && break; sleep 0.1; done
wireplumber >target/e2e/portal-wireplumber.log 2>&1 &
wireplumber=$!
NO_COLOR=1 timeout 170 "$BIN/ri3" --backend "${RI3_E2E_BACKEND:-headless}" --headless-outputs "$2" -c /src/tests/e2e/test.config \
    --exec "/src/tests/e2e/with-portal.sh inside $3" 2>&1 </dev/null |
    tee target/e2e/portal-ri3.log | grep --line-buffered -v " INFO \| WARN \| DEBUG "
kill "$wireplumber" "$pipewire"
sleep 0.3
kill "$bus"
wait 2>/dev/null
rm -rf "$XDG_RUNTIME_DIR"
