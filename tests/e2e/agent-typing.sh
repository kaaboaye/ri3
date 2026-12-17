#!/bin/sh
# What an agent types arrives in Chromium, letter by letter, and the page sees no keys that do something else. Runs as
# an agent session (see run-all.sh). The page reports to the server in agent_typing.py.
python3 /src/tests/e2e/agent_typing.py
/src/target/debug/ri3-msg exit >/dev/null
