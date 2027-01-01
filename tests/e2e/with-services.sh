#!/bin/sh
# Runs a command with everything the bar's controls talk to, all of it private: PipeWire and WirePlumber with two outputs, an
# input and nothing real, and services_mock.py for the rest. $SERVICES is its directory; the programs `tailscale` and
# `pkexec` there are pretended too, and $SERVICES/pkexec-says tells how the user answers the password window.
#
#     tests/e2e/with-services.sh COMMAND…
export SERVICES="$XDG_RUNTIME_DIR/services" USER=dev
rm -rf "$SERVICES"
mkdir -p "$SERVICES/bin" "$SERVICES/state"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$SERVICES/system-bus" RI3_TAILSCALE_SOCKET="$SERVICES/tailscaled.sock"
cat >"$SERVICES/bin/tailscale" <<'END'
#!/bin/sh
ask() { printf 'GET %s HTTP/1.0\r\n\r\n' "$1" | python3 -c '
import socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.sendall(sys.stdin.buffer.read())
print(s.makefile().read())' "$RI3_TAILSCALE_SOCKET"; }
if [ -z "$AS_ROOT" ] && ! ask /localapi/v0/prefs | grep -q "\"OperatorUser\": \"$USER\""; then
    echo "Access denied: prefs write access denied" >&2
    exit 1
fi
case "$1" in
up) ask /set/state=Running ;;
down) ask /set/state=Stopped ;;
set) ask "/set/operator=${2#--operator=}" ;;
esac >/dev/null
END
cat >"$SERVICES/bin/pkexec" <<'END'
#!/bin/sh
echo "pkexec $*" >>"$SERVICES/calls"
case "$(cat "$SERVICES/pkexec-says")" in
yes) shift; AS_ROOT=1 exec "$@" ;;
cancel) echo "Error executing command as another user: Request dismissed" >&2; exit 126 ;;
wrong) echo "Error executing command as another user: Not authorized" >&2; exit 127 ;;
*) echo "Error executing command as another user: No authentication agent found." >&2; exit 127 ;;
esac
END
chmod +x "$SERVICES"/bin/*
echo none >"$SERVICES/pkexec-says"
export PATH="$SERVICES/bin:$PATH"
log=/src/target/e2e/services
dbus-daemon --session --address="$DBUS_SYSTEM_BUS_ADDRESS" --nofork --nopidfile >$log-dbus.log 2>&1 &
pids=$!
for _ in $(seq 100); do [ -S "$SERVICES/system-bus" ] && break; sleep 0.05; done
python3 /src/tests/e2e/services_mock.py "$SERVICES" >$log-mock.log 2>&1 &
pids="$pids $!"
# A script of its own, for the one that starts it again.
cat >"$SERVICES/start-pipewire" <<'END'
#!/bin/sh
log=/src/target/e2e/services
pipewire >>$log-pipewire.log 2>&1 &
echo $! >"$SERVICES/pipewire.pids"
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break; sleep 0.05; done
XDG_STATE_HOME="$SERVICES/state" wireplumber >>$log-wireplumber.log 2>&1 &
echo $! >>"$SERVICES/pipewire.pids"
device() { # CLASS NAME DESCRIPTION
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink object.linger=true media.class=$1 node.name=$2
        node.description=\"$3\" audio.position=[ FL FR ] monitor.channel-volumes=true }" >>$log-pipewire.log 2>&1
}
for _ in $(seq 100); do wpctl status >/dev/null 2>&1 && break; sleep 0.05; done
device Audio/Sink monitor "LG HDR 4K"
device Audio/Sink card "Sound BlasterX G1"
device Audio/Source/Virtual webcam "C920 webcam"
END
chmod +x "$SERVICES/start-pipewire"
rm -f $log-pipewire.log $log-wireplumber.log
"$SERVICES/start-pipewire"
"$@"
status=$?
kill $pids $(cat "$SERVICES/pipewire.pids")
wait 2>/dev/null
exit $status
