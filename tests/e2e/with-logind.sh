#!/bin/sh
# Runs a command with a private system bus that has a pretended logind with one session (python-dbusmock), for what
# depends on locking and suspending:
#
#     tests/e2e/with-logind.sh COMMAND…
#
# The session's object is /org/freedesktop/login1/session/auto. Logs go to target/e2e/logind-*.log.
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/system-bus"
dbus-daemon --session --address="$DBUS_SYSTEM_BUS_ADDRESS" --nofork --nopidfile >/src/target/e2e/logind-dbus.log 2>&1 &
bus=$!
python3 -m dbusmock --system --template logind >/src/target/e2e/logind-mock.log 2>&1 &
mock=$!
# The name is there before the methods are.
for _ in $(seq 100); do
    gdbus call --system -d org.freedesktop.login1 -o /org/freedesktop/login1 \
        -m org.freedesktop.DBus.Mock.AddSession auto seat0 1000 dev true >/dev/null 2>&1 && break
    sleep 0.1
done
"$@"
status=$?
kill $mock $bus
exit $status
