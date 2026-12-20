#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 8 (agent-mcp8.sh), what GPT Astra found in round 7.
RI3_SECTIONS=settled,… runs only those sections. Helpers come from agent_mcp4.py and agent_mcp5.py."""

import os
import shutil
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
import agent_mcp5 as r5  # noqa: E402
from agent_mcp4 import Mcp, check, find_win, wait_for, wanted  # noqa: E402

SESSION = "agent-mcp8"
WORK = base.WORK

LOGIN_PAGE = """<!doctype html><meta charset=utf-8><title>login-test</title>
<body style="font:16px sans-serif"><p><input aria-label="user" style="width:300px"></p>
<p><input type=password aria-label="pass" style="width:300px"></p></body>"""
AFTER_PAGE = "<!doctype html><meta charset=utf-8><title>after-test</title><p>after</p>"


def settled(mcp):
    """settle_reason only with settled: false, also while a window with a typed secret is guarded and on a page opened
    after it (round 7: 14 replies said settled: true with settle_reason settle_none)."""
    print("== settled: settle_reason only where it did not settle, with a guarded secret")
    after = base.serve(AFTER_PAGE)
    win = r5.open_page(mcp, LOGIN_PAGE, "login-test", "user")
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "focus_element", "role": "password text", "document": True},
        {"action": "type", "from_command": ["printf", "Sekret-8"], "expect_domain": "127.0.0.1",
         "allow_http_localhost": True, "expect_password": True}])
    check("a secret is typed", (r.get("success"), r.get("code")), (True, None))
    seen = []

    def look(what, **args):
        r = mcp.call("screenshot", scale=0.25, **args)
        seen.append((what, r.get("settled"), r.get("settle_reason")))
        return r

    def batch_look(what, actions):
        r = mcp.call("batch", actions=actions, screenshot=True, screenshot_scale=0.25)
        seen.append((what, r.get("settled"), r.get("settle_reason")))
        return r

    for i in range(3):
        r = look(f"guarded {i}")
        check(f"guarded {i}: covered", r.get("redacted") is not None, True)
        time.sleep(0.2)
    batch_look("batch, guarded", [{"action": "mouse_move", "coordinate": [900, 600]}])
    look("guarded, settle input", settle="input")
    # Another page: the window is shown again, its process still has a guard that was lifted.
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "left_click", "coordinate": [640, 500]}, {"action": "key", "text": "ctrl+l"},
        {"action": "type", "text": after + "\n"}])
    check("to another page", (r.get("success"), r.get("code")), (True, None))
    # Its title stays hidden in ri3's tree (wait_for_window) until a look of windows sees the page gone.
    check("which opens", wait_for(lambda: find_win(mcp, title="after-test - Chromium") is not None, 10), True)
    for i in range(3):
        look(f"after {i}")
        time.sleep(0.2)
    batch_look("batch, after", [{"action": "mouse_move", "coordinate": [800, 500]}])
    print(f"     {seen}")
    check("a reason only where it did not settle",
          [s for s in seen if (s[1] is True) == (s[2] is not None)], [])
    check("most did settle", sum(1 for s in seen if s[1] is True) >= len(seen) // 2, True)
    mcp.call("unlock_screenshots")
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="-test") is None, 10)


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("settled", settled)]:
            if wanted(name):
                try:
                    t0 = time.monotonic()
                    section(mcp)
                    print(f"     ({name}: {time.monotonic() - t0:.1f} s)")
                except Exception:  # noqa: BLE001 - the next sections still run, and it counts as a failure
                    traceback.print_exc(file=sys.stdout)
                    base.fails += 1
        mcp.call("session_stop", name=SESSION)
    finally:
        mcp.close()
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"== {base.fails} failures")
        sys.exit(1 if base.fails else 0)


if __name__ == "__main__":
    main()
