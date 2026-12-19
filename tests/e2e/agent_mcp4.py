#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 4 (agent-mcp4.sh). RI3_SECTIONS=dialog,… runs only those sections."""

import base64
import http.server
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from PIL import Image

AGENT_BIN = os.environ.get("RI3_AGENT_BIN", "/src/target/debug/ri3-agent")
SESSION = "agent-mcp4"
WORK = tempfile.mkdtemp(prefix="ri3-agent-mcp4.", dir="/tmp")
SECTIONS = [s for s in os.environ.get("RI3_SECTIONS", "").split(",") if s]
fails = 0


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}: {got}")
    else:
        fails += 1
        print(f"FAIL {description}: got {got!r}, want {want!r}")


def wanted(section):
    return not SECTIONS or section in SECTIONS


def wait_for(condition, seconds=10.0):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if condition():
            return True
        time.sleep(0.05)
    return condition()


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return None


class Mcp:
    def __init__(self):
        self.next_id = 1
        self.proc = subprocess.Popen(
            [AGENT_BIN, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
        )
        self.ask("initialize", protocolVersion="2025-06-18")

    def ask(self, method, **params):
        rid = self.next_id
        self.next_id += 1
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params}) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(f"mcp exited: {self.proc.stderr.read()}")
        return json.loads(line)["result"]

    def call_raw(self, tool, **arguments):
        return self.ask("tools/call", name=tool, arguments=arguments)

    def call(self, tool, **arguments):
        return self.call_raw(tool, **arguments)["structuredContent"]

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def windows(mcp):
    return mcp.call("windows").get("windows", [])


def find_win(mcp, title=None, contains=None):
    for w in windows(mcp):
        t = w.get("title") or ""
        if title is not None and t != title:
            continue
        if contains is not None and contains not in t:
            continue
        return w
    return None


def serve(page):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(page.encode())

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_port}/"


def dialogs(mcp):
    """allow_dialogs in a pinned batch: AT-SPI actions go where the focus is, never into the window behind a dialog."""
    print("== dialogs: pinned batch, allow_dialogs, AT-SPI actions follow the focus")
    out = os.path.join(WORK, "editor")
    app = "/src/tests/e2e/editor_gtk.py"
    mcp.call("launch", command=f"python3 {app} 'notes.txt - Editor' {out}")
    check("editor opens", wait_for(lambda: find_win(mcp, title="notes.txt - Editor") is not None), True)
    editor = find_win(mcp, title="notes.txt - Editor")["id"]
    mcp.call("i3_command", command=f"[con_id={editor}] focus")
    check("editor's text view is in the tree",
          mcp.call("wait_for_value", role="text", equals="DOCUMENT CONTENT", timeout=10).get("success"), True)

    # Astra's flow: pinned to the editor, Save As opens, its name field is set by role and read back by role.
    r = mcp.call("batch", target_window_id=editor, allow_dialogs=True, compact=False, actions=[
        {"action": "key", "text": "ctrl+shift+s"},
        {"action": "wait_for_window", "title": "Save As", "focused": True, "timeout": 5},
        {"action": "set_text", "role": "text", "text": "from-agent.txt"},
        {"action": "wait_for_value", "role": "text", "equals": "from-agent.txt", "timeout": 5},
    ])
    check("pinned batch with allow_dialogs: set_text and wait_for_value in Save As succeed",
          (r.get("success"), r.get("code")), (True, None))
    dialog = find_win(mcp, title="Save As")
    results = r.get("results") or []
    set_win = results[2].get("element", {}) if len(results) > 2 else {}
    check("set_text went to the dialog's field", bool(dialog) and set_win.get("role") == "text", True)
    check("wait_for_value read the dialog", (results[3].get("window") or {}).get("title") if len(results) > 3 else None,
          "Save As")
    # The element of the dialog is found by id too (GTK's file chooser has the role `file chooser`).
    els = mcp.call("elements", role="text", interactive=True)
    field = next((e for e in els.get("elements", []) if e.get("text") == "from-agent.txt"), None)
    check("the name field is listed in the dialog", field is not None, True)
    if field:
        r_id = mcp.call("batch", target_window_id=editor, allow_dialogs=True, actions=[
            {"action": "set_text", "id": field["id"], "text": "by-id.txt"},
            {"action": "wait_for_value", "id": field["id"], "equals": "by-id.txt", "timeout": 5},
        ])
        check("set_text by id of the dialog's field in a pinned batch", (r_id.get("success"), r_id.get("code")),
              (True, None))
        # Without allow_dialogs the dialog is outside the batch: nothing is done.
        r_no = mcp.call("batch", target_window_id=editor, actions=[
            {"action": "set_text", "id": field["id"], "text": "refused.txt"},
        ])
        check("without allow_dialogs set_text by id into the dialog fails with focus_changed",
              (r_no.get("success"), r_no.get("code")), (False, "focus_changed"))
        r_no = mcp.call("batch", target_window_id=editor, actions=[
            {"action": "set_text", "role": "text", "text": "refused.txt"},
        ])
        check("without allow_dialogs set_text by role fails with focus_changed (the editor has no focus)",
              (r_no.get("success"), r_no.get("code")), (False, "focus_changed"))
        # The editor's own text view while its dialog has the focus: acting there is refused.
        r_behind = mcp.call("batch", target_window_id=editor, allow_dialogs=True, actions=[
            {"action": "set_text", "role": "text", "window": editor, "text": "behind"},
        ])
        check("pinned set_text into the window behind its dialog fails with focus_changed",
              (r_behind.get("success"), r_behind.get("code")), (False, "focus_changed"))
    # Save: the dialog closes with the name typed by the agent, the editor keeps its document.
    r_save = mcp.call("batch", target_window_id=editor, allow_dialogs=True, actions=[
        {"action": "set_text", "role": "text", "text": "saved-name.txt"},
        {"action": "key", "text": "Return"},
        {"action": "wait_for_window", "title": "notes.txt - Editor", "focused": True, "timeout": 5},
        {"action": "key", "text": "ctrl+d"},
    ])
    check("saving from the pinned batch succeeds", (r_save.get("success"), r_save.get("code")), (True, None))
    check("the file was saved under the name set in the dialog",
          wait_for(lambda: (read(out + ".saved") or "").endswith("/saved-name.txt"), 5), True)
    check("the editor's document is unchanged", wait_for(lambda: read(out + ".doc") == "DOCUMENT CONTENT", 5), True)

    # Unpinned: role/name lookups go to the focused window, as before.
    r_un = mcp.call("batch", actions=[
        {"action": "key", "text": "ctrl+shift+s"},
        {"action": "wait_for_window", "title": "Save As", "focused": True, "timeout": 5},
        {"action": "set_text", "role": "text", "text": "unpinned.txt"},
        {"action": "key", "text": "Escape"},
        {"action": "wait_for_window", "title": "notes.txt - Editor", "focused": True, "timeout": 5},
        {"action": "key", "text": "ctrl+d"},
    ])
    check("unpinned batch with the dialog succeeds", (r_un.get("success"), r_un.get("code")), (True, None))
    time.sleep(0.3)
    check("unpinned: the editor's document is still unchanged", read(out + ".doc"), "DOCUMENT CONTENT")
    mcp.call("i3_command", command=f"[con_id={editor}] kill")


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
        print(f"== {fails} failures")
        sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
