#!/bin/sh
# End-to-end tests for ri3-agent MCP round 7 (agent_mcp7.py): what GPT Astra found in round 6.
python3 -u /src/tests/e2e/agent_mcp7.py
rc=$?
/src/target/debug/ri3-msg exit >/dev/null 2>&1 || true
exit "$rc"
