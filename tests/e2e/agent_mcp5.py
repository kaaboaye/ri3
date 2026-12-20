#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 5 (agent-mcp5.sh), what GPT Astra found in round 4.
RI3_SECTIONS=dialogs,… runs only those sections. Helpers come from agent_mcp4.py."""

import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
from agent_mcp4 import Mcp, check, find_win, read, wait_for, wanted  # noqa: E402

SESSION = "agent-mcp5"
WORK = base.WORK


def dialogs(mcp):
    """A dialog of another window of the same process is not a dialog of the pinned window (Mousepad: Ctrl+Shift+N,
    Save As in the new window, a batch pinned to the first with allow_dialogs set the dialog's name)."""
    print("== dialogs: only dialogs of the pinned window, not of its process's other windows")
    out = os.path.join(WORK, "editor5")
    mcp.call("launch", command=f"python3 /src/tests/e2e/editor_gtk.py 'notes.txt - Editor' {out}")
    check("editor opens", wait_for(lambda: find_win(mcp, title="notes.txt - Editor") is not None), True)
    first = find_win(mcp, title="notes.txt - Editor")["id"]
    mcp.call("i3_command", command=f"[con_id={first}] focus")
    check("its text view is in the tree",
          mcp.call("wait_for_value", role="text", equals="DOCUMENT CONTENT", timeout=10).get("success"), True)
    r = mcp.call("batch", actions=[
        {"action": "key", "text": "ctrl+shift+n"},
        {"action": "wait_for_window", "title": "untitled 2 - Editor", "focused": True, "timeout": 5},
        {"action": "key", "text": "ctrl+shift+s"},
        {"action": "wait_for_window", "title": "Save As", "focused": True, "timeout": 5},
    ])
    check("a second document window of the process opens its Save As", (r.get("success"), r.get("code")), (True, None))
    second = (find_win(mcp, title="untitled 2 - Editor") or {}).get("id")
    dialog = find_win(mcp, title="Save As") or {}
    check("windows says whose dialog it is", dialog.get("transient_for"), second)
    check("the same process", dialog.get("pid") == (find_win(mcp, title="notes.txt - Editor") or {}).get("pid"), True)
    check("the dialog's name field", mcp.call("wait_for_value", role="text", equals="untitled.txt", timeout=5).get("success"),
          True)

    # Astra's batch: pinned to the first window, allow_dialogs, set_text by role. Nothing may happen in the dialog.
    for what, action in [
        ("set_text by role", {"action": "set_text", "role": "text", "text": "from-agent.txt"}),
        ("click_element", {"action": "click_element", "role": "button", "name": "Cancel"}),
        ("wait_for_value", {"action": "wait_for_value", "role": "text", "equals": "untitled.txt", "timeout": 0.5}),
        ("a key", {"action": "key", "text": "x"}),
        ("typing", {"action": "type", "text": "typed"}),
        ("a click into the dialog", {"action": "left_click", "coordinate": [dialog.get("rect", [600, 300, 10, 10])[0] + 30,
                                                                         dialog.get("rect", [600, 300, 10, 10])[1] + 30]}),
    ]:
        r = mcp.call("batch", target_window_id=first, allow_dialogs=True, screenshot=False, actions=[action])
        check(f"pinned to the first window: {what} in the second's dialog fails with focus_changed",
              (r.get("success"), r.get("code")), (False, "focus_changed"))
    els = mcp.call("elements", role="text", interactive=True)
    field = next((e for e in els.get("elements", []) if e.get("text") == "untitled.txt"), None)
    check("the dialog's field is listed", field is not None, True)
    if field:
        r = mcp.call("batch", target_window_id=first, allow_dialogs=True, screenshot=False, actions=[
            {"action": "set_text", "id": field["id"], "text": "by-id.txt"},
        ])
        check("pinned to the first window: set_text by id of the dialog's field fails with focus_changed",
              (r.get("success"), r.get("code")), (False, "focus_changed"))
    check("the dialog's name is unchanged",
          mcp.call("wait_for_value", role="text", equals="untitled.txt", timeout=2).get("success"), True)

    # Pinned to the window the dialog belongs to, it and the question it asks are the batch's.
    exists = "/tmp/agent-mcp5-exists.txt"
    with open(exists, "w") as f:
        f.write("old")
    r = mcp.call("batch", target_window_id=second, allow_dialogs=True, compact=False, actions=[
        {"action": "set_text", "role": "text", "text": os.path.basename(exists)},
        {"action": "wait_for_value", "role": "text", "equals": os.path.basename(exists), "timeout": 5},
        {"action": "key", "text": "Return"},
        {"action": "wait_for_element", "role": "button", "name": "Replace", "timeout": 5},
        {"action": "click_element", "role": "button", "name": "Replace"},
        {"action": "wait_for_window", "title": "untitled 2 - Editor", "focused": True, "timeout": 5},
    ])
    check("pinned to the second window: its Save As and the question of that dialog are the batch's",
          (r.get("success"), r.get("code"), r.get("failed_at")), (True, None, None))
    if not r.get("success"):
        print(f"     batch: {r}\n     windows: {mcp.call('windows')}\n     elements: {mcp.call('elements', interactive=True)}")
    check("it saved under that name", wait_for(lambda: read(f"{out}-2.saved") == exists, 5), True)
    os.unlink(exists)
    mcp.call("i3_command", command=f"[con_id={second}] kill")
    mcp.call("i3_command", command=f"[con_id={first}] kill")


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("dialogs", dialogs)]:
            if wanted(name):
                section(mcp)
        mcp.call("session_stop", name=SESSION)
    finally:
        mcp.close()
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"== {base.fails} failures")
        sys.exit(1 if base.fails else 0)


if __name__ == "__main__":
    main()
