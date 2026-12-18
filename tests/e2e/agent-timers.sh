#!/bin/sh
# Waits of an agent leave no calloop complaint in the log. Runs as an agent session (see run-all.sh). The checks are in
# agent_timers.py.
python3 /src/tests/e2e/agent_timers.py
/src/target/debug/ri3-msg exit >/dev/null
