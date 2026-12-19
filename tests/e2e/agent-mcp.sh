#!/bin/sh
# End-to-end tests for ri3-agent MCP round 3:
# - Chromium settle truthfulness on heavy input + wait_for_element / wait_for_value (with secret_protected guards)
# - Batch focus protection (two terminals where the second exits after one line), target_window_id, allow_dialogs,
#   and expect_focus by window ID
# - X11 window close (Ctrl+Q) without 10s not_responding timeout or false settled: false
# - MCP batch compact mode, upfront validation (e.g. screenshot_scale out of range), and split status fields
python3 /src/tests/e2e/agent_mcp.py
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
