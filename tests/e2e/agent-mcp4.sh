#!/bin/sh
# End-to-end tests for ri3-agent MCP round 4 (agent_mcp4.py): AT-SPI actions of a batch pinned to a window follow the
# focus into its dialogs and never act behind them.
python3 /src/tests/e2e/agent_mcp4.py
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
