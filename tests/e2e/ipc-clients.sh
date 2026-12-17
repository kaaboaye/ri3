#!/bin/sh
# IPC clients that stop, read slowly or ask for more than they read must not hold up ri3 or other clients.
sleep 1
python3 /src/tests/e2e/ipc-clients.py "$PPID" /src/target/e2e/ipc-clients.log || echo "FAIL the scenario did not get to its end"
/src/target/debug/ri3-msg exit >/dev/null
