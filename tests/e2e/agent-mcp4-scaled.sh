#!/bin/sh
# agent_mcp4.py's page coordinates in a session drawn at scale 2 (its window on a 2560x1600 output): Chromium gives a
# page's elements in device pixels.
RI3_SECTIONS=coordinates python3 /src/tests/e2e/agent_mcp4.py
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
