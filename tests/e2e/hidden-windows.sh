#!/bin/sh
# Windows nobody sees are told what they were not told yet, also where the layout shown before has them in the same
# place (tests/e2e/hidden_windows.py). Needs two monitors, RI3_FOCUS_WAIT_MS=3000 and RI3_LAYOUT_TIMEOUT_MS=4000, so
# that the layout waits for the script's windows to answer.
python3 /src/tests/e2e/hidden_windows.py "$@"
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
