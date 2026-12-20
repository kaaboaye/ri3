#!/bin/sh
# End-to-end tests for ri3-agent MCP round 5 (agent_mcp5.py): what GPT Astra found in round 4.
python3 /src/tests/e2e/agent_mcp5.py
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
