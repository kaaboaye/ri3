#!/bin/sh
# The agent's input goes at the pace of the apps: big batches, windows that go away, submitting in a file dialog, text
# beyond U+FFFF right after a click, and how pictures settle. Runs as an agent session (see run-all.sh). The checks are
# in agent_input.py.
python3 /src/tests/e2e/agent_input.py
/src/target/debug/ri3-msg exit >/dev/null
