#!/usr/bin/env python3
"""End-to-end regression tests for ri3-agent MCP round 3 (agent-mcp.sh)."""

import base64
import http.server
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from PIL import Image

AGENT_BIN = "/src/target/debug/ri3-agent"
SESSION = "agent-mcp"
E2E = "/src/target/e2e"
WORK = tempfile.mkdtemp(prefix="ri3-agent-mcp.", dir="/tmp")
fails = 0


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}: {got}")
    else:
        fails += 1
        print(f"FAIL {description}: got {got!r}, want {want!r}")


def wait_for(condition, seconds=10.0):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if condition():
            return True
        time.sleep(0.05)
    return condition()


class Mcp:
    def __init__(self):
        self.next_id = 1
        self.proc = subprocess.Popen(
            [AGENT_BIN, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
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


def write_script(name, code):
    path = os.path.join(WORK, name)
    with open(path, "w") as f:
        f.write(code)
    return path


def windows(mcp):
    return mcp.call("windows").get("windows", [])


def find_win(mcp, title=None, app_id=None):
    for w in windows(mcp):
        if title is not None and w.get("title") != title:
            continue
        if app_id is not None and w.get("app_id") != app_id:
            continue
        return w
    return None


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return

        # =====================================================================
        # 1. X11 window close (Ctrl+Q) must not timeout or return settled: false
        # =====================================================================
        print("== 1. X11 close timeout")
        x11_app = write_script("x11_close.py", r"""
import gi, sys
gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk

win = Gtk.Window(title=sys.argv[1])
win.set_default_size(600, 400)
win.add(Gtk.TextView())
def on_key(_, ev):
    if ev.keyval in (Gdk.KEY_q, Gdk.KEY_Q) and (ev.state & Gdk.ModifierType.CONTROL_MASK):
        win.destroy()
        Gtk.main_quit()
        return True
    return False
win.connect("key-press-event", on_key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
        # Test without final screenshot
        mcp.call("launch", command=f"GDK_BACKEND=x11 python3 {x11_app} x11-close-1")
        check("x11-close-1 opens", wait_for(lambda: find_win(mcp, title="x11-close-1") is not None), True)
        w = find_win(mcp, title="x11-close-1")
        check("x11-close-1 is X11", w.get("x11") if w else None, True)
        mcp.call("i3_command", command='[title="^x11-close-1$"] focus')
        t0 = time.monotonic()
        r_no_shot = mcp.call("batch", actions=[{"action": "key", "text": "ctrl+q"}])
        dt_no_shot = time.monotonic() - t0
        check(
            "X11 Ctrl+Q without screenshot succeeds quickly",
            (r_no_shot.get("success"), r_no_shot.get("code"), dt_no_shot < 4.0),
            (True, None, True),
        )
        check("x11-close-1 closed", wait_for(lambda: find_win(mcp, title="x11-close-1") is None, 3.0), True)

        # Test with final screenshot
        mcp.call("launch", command=f"GDK_BACKEND=x11 python3 {x11_app} x11-close-2")
        check("x11-close-2 opens", wait_for(lambda: find_win(mcp, title="x11-close-2") is not None), True)
        mcp.call("i3_command", command='[title="^x11-close-2$"] focus')
        t0 = time.monotonic()
        r_shot = mcp.call("batch", actions=[{"action": "key", "text": "ctrl+q"}], screenshot=True)
        dt_shot = time.monotonic() - t0
        check(
            "X11 Ctrl+Q with screenshot succeeds and settles quickly",
            (r_shot.get("success"), r_shot.get("settled"), dt_shot < 4.0),
            (True, True, True),
        )
        check("x11-close-2 closed", wait_for(lambda: find_win(mcp, title="x11-close-2") is None, 3.0), True)

        # =====================================================================
        # 2. Batch focus protection, target_window_id, allow_dialogs, expect_focus ID
        # =====================================================================
        print("== 2. batch focus protection & two terminals")
        t1_out = os.path.join(WORK, "term1.txt")
        t2_out = os.path.join(WORK, "term2.txt")
        mcp.call("launch", command=f"foot -T term1 sh -c 'stty -echo; cat >{t1_out}'")
        check("term1 opens", wait_for(lambda: find_win(mcp, title="term1") is not None), True)
        w1 = find_win(mcp, title="term1")
        w1_id = w1["id"]

        # expect_focus by window_id
        mcp.call("i3_command", command=f'[con_id={w1_id}] focus')
        check("expect_focus matches by window_id", mcp.call("expect_focus", window_id=w1_id).get("success"), True)
        check("expect_focus fails on wrong window_id", mcp.call("expect_focus", window_id=w1_id + 9999).get("code"), "focus_changed")

        # Launch second terminal that exits immediately after reading one line
        mcp.call("launch", command=f"foot -T term2 sh -c 'stty -echo; IFS= read -r line; printf \"%s\" \"$line\" >{t2_out}'")
        check("term2 opens", wait_for(lambda: find_win(mcp, title="term2") is not None), True)
        w2 = find_win(mcp, title="term2")
        w2_id = w2["id"]
        mcp.call("i3_command", command=f'[con_id={w2_id}] focus')
        check("term2 has focus", mcp.call("expect_focus", window_id=w2_id).get("success"), True)

        # Send a line, Enter, and 500 characters in a batch (no explicit target_window_id)
        actions = [
            {"action": "type", "text": "first-line"},
            {"action": "key", "text": "Return"},
            {"action": "type", "text": "x" * 500},
        ]
        raw_two_terms = mcp.call_raw("batch", actions=actions)
        r_two_terms = raw_two_terms["structuredContent"]
        has_image = any(c.get("type") == "image" for c in raw_two_terms.get("content", []))
        time.sleep(0.3)
        t1_got = open(t1_out).read() if os.path.exists(t1_out) else ""
        t2_got = open(t2_out).read() if os.path.exists(t2_out) else ""
        check("two terminals (type 500): batch fails with window_gone",
              (r_two_terms.get("success"), r_two_terms.get("code")),
              (False, "window_gone"))
        check("two terminals (type 500): failed batch includes screenshot", has_image, True)
        check("two terminals (type 500): term2 got first-line", t2_got, "first-line")
        check("two terminals (type 500): term1 got ZERO leaked chars", len(t1_got), 0)

        # Also test with 500 individual key actions
        t2b_out = os.path.join(WORK, "term2b.txt")
        mcp.call("launch", command=f"foot -T term2b sh -c 'stty -echo; IFS= read -r line; printf \"%s\" \"$line\" >{t2b_out}'")
        check("term2b opens", wait_for(lambda: find_win(mcp, title="term2b") is not None), True)
        w2b_id = find_win(mcp, title="term2b")["id"]
        mcp.call("i3_command", command=f'[con_id={w2b_id}] focus')
        actions_keys = [
            {"action": "type", "text": "second-line"},
            {"action": "key", "text": "Return"},
            *[{"action": "key", "text": "y"} for _ in range(500)],
        ]
        raw_two_keys = mcp.call_raw("batch", actions=actions_keys)
        r_two_keys = raw_two_keys["structuredContent"]
        time.sleep(0.3)
        t1_got2 = open(t1_out).read() if os.path.exists(t1_out) else ""
        t2b_got = open(t2b_out).read() if os.path.exists(t2b_out) else ""
        check("two terminals (500 keys): batch fails with window_gone",
              (r_two_keys.get("success"), r_two_keys.get("code")),
              (False, "window_gone"))
        check("two terminals (500 keys): term2b got second-line", t2b_got, "second-line")
        check("two terminals (500 keys): term1 still got ZERO leaked chars", len(t1_got2), 0)

        # Normal focus switches in an unpinned batch MUST succeed (clicking another window, i3_command focus,
        # ctrl+n opening a new window, and super+Return opening a terminal).
        t3_out = os.path.join(WORK, "term3.txt")
        mcp.call("launch", command=f"foot -T term3 sh -c 'stty -echo; cat >{t3_out}'")
        check("term3 opens", wait_for(lambda: find_win(mcp, title="term3") is not None), True)
        w3_id = find_win(mcp, title="term3")["id"]
        mcp.call("i3_command", command="layout splith")
        mcp.call("i3_command", command=f'[con_id={w1_id}] focus')
        w3_rect = find_win(mcp, title="term3")["rect"]
        r_click_switch = mcp.call(
            "batch",
            actions=[
                {"action": "type", "text": "L\n"},
                {"action": "left_click", "coordinate": [int(w3_rect[0] + w3_rect[2] / 2), int(w3_rect[1] + w3_rect[3] / 2)]},
                {"action": "type", "text": "R\n"},
                {"action": "i3_command", "command": "focus left"},
                {"action": "type", "text": "2\n"},
            ],
        )
        time.sleep(0.2)
        t1_switch = open(t1_out).read() if os.path.exists(t1_out) else ""
        t3_switch = open(t3_out).read() if os.path.exists(t3_out) else ""
        check("unpinned batch: click other window + i3_command focus left + type succeeds",
              (r_click_switch.get("success"), t1_switch, t3_switch),
              (True, "L\n2\n", "R\n"))

        # target_window_id pins pointer actions (left_click, scroll, mouse_move) to that window too
        mcp.call("i3_command", command=f'[con_id={w1_id}] focus')
        w3_center = [int(w3_rect[0] + w3_rect[2] / 2), int(w3_rect[1] + w3_rect[3] / 2)]
        r_pin_click = mcp.call("batch", target_window_id=w1_id, actions=[{"action": "left_click", "coordinate": w3_center}])
        r_pin_scroll = mcp.call("batch", target_window_id=w1_id, actions=[{"action": "scroll", "coordinate": w3_center, "scroll_direction": "down", "scroll_amount": 1}])
        r_pin_move = mcp.call("batch", target_window_id=w1_id, actions=[{"action": "mouse_move", "coordinate": w3_center}])
        check("target_window_id rejects left_click on another window",
              (r_pin_click.get("success"), r_pin_click.get("code")), (False, "focus_changed"))
        check("target_window_id rejects scroll on another window",
              (r_pin_scroll.get("success"), r_pin_scroll.get("code")), (False, "focus_changed"))
        check("target_window_id rejects mouse_move onto another window",
              (r_pin_move.get("success"), r_pin_move.get("code")), (False, "focus_changed"))

        # left_mouse_up is exempted from focus guards so buttons never get stuck pressed
        mcp.call("i3_command", command=f'[con_id={w3_id}] focus')
        r_mouse_up = mcp.call("batch", target_window_id=w1_id, actions=[{"action": "left_mouse_up"}])
        check("left_mouse_up succeeds even when target_window_id lacks focus",
              r_mouse_up.get("success"), True)

        mcp.call("i3_command", command="layout tabbed")

        # key super+Return (ri3 shortcut opening a terminal) + type "ls" in one unpinned batch
        super_dir = os.path.join(WORK, "super-rt")
        os.makedirs(os.path.join(super_dir, "ri3"), mode=0o700, exist_ok=True)
        super_out = os.path.join(WORK, "super_term.txt")
        super_sh = write_script("super_term.sh", f"#!/bin/sh\nexec foot -T super-term sh -c 'stty -echo; cat >{super_out}'\n")
        super_cfg = write_script(
            "super.config",
            f"set $mod Mod4\n"
            f"font pango:DejaVu Sans Mono 10\n"
            f"bindsym $mod+Return exec sh {super_sh}\n",
        )
        super_sock = os.path.join(super_dir, "ri3", "agent-super-ret.sock")
        super_env = dict(os.environ, XDG_RUNTIME_DIR=super_dir)
        super_env.pop("WAYLAND_DISPLAY", None)
        super_env.pop("I3SOCK", None)
        super_ri3 = subprocess.Popen(
            [
                "/src/target/debug/ri3",
                "--backend", "headless",
                "--headless-outputs", "1280x720",
                "--no-xwayland",
                "-c", super_cfg,
                "--agent", "super-ret",
                "--ipc-socket", super_sock,
            ],
            env=super_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            check("super-ret ri3 starts", wait_for(lambda: os.path.exists(super_sock), 5.0), True)
            # Launch an initial window so the batch starts with an existing focused window before super+Return.
            subprocess.run(
                [AGENT_BIN, "--session", "super-ret", "launch", "foot -T base-term sh -c 'exec sleep 30'"],
                env=super_env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
            )
            batch_super_in = json.dumps({
                "actions": [
                    {"action": "key", "text": "super+Return"},
                    {"action": "wait", "duration": 0.6},
                    {"action": "type", "text": "ls\n"},
                ]
            })
            res_super = subprocess.run(
                [AGENT_BIN, "--session", "super-ret", "batch"],
                input=batch_super_in,
                text=True,
                capture_output=True,
                env=super_env,
                check=False,
            )
            r_super = json.loads(res_super.stdout) if res_super.stdout.strip() else {}
            got_ls = wait_for(lambda: os.path.exists(super_out) and "ls" in open(super_out).read(), 3.0)
            if not got_ls:
                w_dbg = subprocess.run([AGENT_BIN, "--session", "super-ret", "windows"], capture_output=True, text=True, env=super_env).stdout
                print(f"DEBUG super-ret: batch={r_super} windows={w_dbg.strip()}", file=sys.stderr)
            check("unpinned batch: key super+Return + type 'ls' succeeds",
                  (r_super.get("success"), got_ls),
                  (True, True))
        finally:
            super_ri3.terminate()
            try:
                super_ri3.wait(timeout=3)
            except subprocess.TimeoutExpired:
                super_ri3.kill()

        # target_window_id refuses input when another window is focused
        mcp.call("i3_command", command=f'[con_id={w3_id}] focus')
        r_pinned = mcp.call("batch", target_window_id=w1_id, actions=[{"action": "type", "text": "nope"}])
        check("target_window_id stops when another window has focus",
              (r_pinned.get("success"), r_pinned.get("code")),
              (False, "focus_changed"))

        # allow_dialogs allows same-process floating dialog, rejects different-process window;
        # unpinned batch allows ctrl+n opening a new normal window AND cleanly closing a dialog/child back to main
        dialog_out = os.path.join(WORK, "dialog.txt")
        newwin_out = os.path.join(WORK, "newwin.txt")
        main_out = os.path.join(WORK, "main.txt")
        dlg_app = write_script("dlg.py", f"""
import gi
gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk

win = Gtk.Window(title="dlg-main")
win.set_default_size(600, 400)
main_entry = Gtk.Entry()
win.add(main_entry)
def on_main_activate(_):
    open({main_out!r}, "w").write(main_entry.get_text())
    main_entry.set_text("")
main_entry.connect("activate", on_main_activate)
def open_dlg():
    d = Gtk.Dialog(title="dlg-child", transient_for=win, flags=0)
    entry = Gtk.Entry()
    d.get_content_area().add(entry)
    d.show_all()
    entry.grab_focus()
    def on_entry_activate(_):
        open({dialog_out!r}, "w").write(entry.get_text())
        d.destroy()
    entry.connect("activate", on_entry_activate)
def open_new_win():
    w2 = Gtk.Window(title="dlg-new-win")
    w2.set_default_size(500, 300)
    entry = Gtk.Entry()
    w2.add(entry)
    w2.show_all()
    entry.grab_focus()
    def on_entry_activate(_):
        open({newwin_out!r}, "w").write(entry.get_text())
        w2.destroy()
    entry.connect("activate", on_entry_activate)
def on_key(_, ev):
    if ev.keyval == Gdk.KEY_d and (ev.state & Gdk.ModifierType.CONTROL_MASK):
        open_dlg()
        return True
    if ev.keyval == Gdk.KEY_n and (ev.state & Gdk.ModifierType.CONTROL_MASK):
        open_new_win()
        return True
    return False
win.connect("key-press-event", on_key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
main_entry.grab_focus()
Gtk.main()
""")
        mcp.call("launch", command=f"python3 {dlg_app}")
        check("dlg-main opens", wait_for(lambda: find_win(mcp, title="dlg-main") is not None), True)
        dlg_main_id = find_win(mcp, title="dlg-main")["id"]
        mcp.call("i3_command", command=f'[con_id={dlg_main_id}] focus')

        # Unpinned batch: open dialog, submit (closing dialog), wait, continue typing into main window
        r_dlg_close = mcp.call(
            "batch",
            actions=[
                {"action": "key", "text": "ctrl+d"},
                {"action": "wait_for_window", "title": "dlg-child", "focused": True, "timeout": 3},
                {"action": "type", "text": "abc\n"},
                {"action": "wait", "duration": 0.5},
                {"action": "type", "text": "into-main\n"},
            ],
        )
        check("unpinned batch: dialog close returns cleanly to main without window_gone",
              (
                  r_dlg_close.get("success"),
                  wait_for(lambda: os.path.exists(dialog_out) and open(dialog_out).read() == "abc", 3.0),
                  wait_for(lambda: os.path.exists(main_out) and open(main_out).read() == "into-main", 3.0),
              ),
              (True, True, True))
        wait_for(lambda: find_win(mcp, title="dlg-child") is None, 3.0)

        # Unpinned batch: dialog close + wait_for_idle + continue typing into main
        r_dlg_idle = mcp.call(
            "batch",
            actions=[
                {"action": "key", "text": "ctrl+d"},
                {"action": "wait_for_window", "title": "dlg-child", "focused": True, "timeout": 3},
                {"action": "type", "text": "via-idle\n"},
                {"action": "wait_for_idle", "timeout": 3},
                {"action": "type", "text": "after-idle\n"},
            ],
        )
        check("unpinned batch: dialog close + wait_for_idle continues into main",
              (
                  r_dlg_idle.get("success"),
                  wait_for(lambda: os.path.exists(dialog_out) and open(dialog_out).read() == "via-idle", 3.0),
                  wait_for(lambda: os.path.exists(main_out) and open(main_out).read() == "after-idle", 3.0),
              ),
              (True, True, True))
        wait_for(lambda: find_win(mcp, title="dlg-child") is None, 3.0)

        # Unpinned batch: ctrl+n opens a new non-dialog window, submits (closes), and continues typing into main
        r_ctrl_n = mcp.call(
            "batch",
            actions=[
                {"action": "key", "text": "ctrl+n"},
                {"action": "wait", "duration": 0.4},
                {"action": "type", "text": "new-window-ok\n"},
                {"action": "wait", "duration": 0.4},
                {"action": "type", "text": "after-newwin\n"},
            ],
        )
        check("unpinned batch: ctrl+n new window + close + type into main succeeds",
              (
                  r_ctrl_n.get("success"),
                  wait_for(lambda: os.path.exists(newwin_out) and open(newwin_out).read() == "new-window-ok", 3.0),
                  wait_for(lambda: os.path.exists(main_out) and open(main_out).read() == "after-newwin", 3.0),
              ),
              (True, True, True))
        wait_for(lambda: find_win(mcp, title="dlg-new-win") is None, 3.0)
        mcp.call("i3_command", command=f'[con_id={dlg_main_id}] focus')

        # Without allow_dialogs, target_window_id stops when dialog takes focus
        r_no_dlg = mcp.call(
            "batch",
            target_window_id=dlg_main_id,
            actions=[
                {"action": "key", "text": "ctrl+d"},
                {"action": "wait_for_window", "title": "dlg-child", "focused": True, "timeout": 3},
                {"action": "type", "text": "blocked"},
            ],
        )
        check("target_window_id without allow_dialogs rejects dialog focus",
              (r_no_dlg.get("success"), r_no_dlg.get("code"), r_no_dlg.get("failed_at")),
              (False, "focus_changed", 2))
        # Close dlg-child
        mcp.call("i3_command", command='[title="^dlg-child$"] kill')
        wait_for(lambda: find_win(mcp, title="dlg-child") is None, 3.0)
        mcp.call("i3_command", command=f'[con_id={dlg_main_id}] focus')

        # With allow_dialogs: true, typing into same-process dialog succeeds
        r_with_dlg = mcp.call(
            "batch",
            target_window_id=dlg_main_id,
            allow_dialogs=True,
            actions=[
                {"action": "key", "text": "ctrl+d"},
                {"action": "wait_for_window", "title": "dlg-child", "focused": True, "timeout": 3},
                {"action": "type", "text": "allowed\n"},
            ],
        )
        check("target_window_id with allow_dialogs accepts same-process dialog",
              (r_with_dlg.get("success"), wait_for(lambda: os.path.exists(dialog_out) and open(dialog_out).read() == "allowed", 3.0)),
              (True, True))

        # Cleanup terminals and dlg-main
        for t in ("term1", "term3", "dlg-main"):
            mcp.call("i3_command", command=f'[title="^{t}$"] kill')

        # =====================================================================
        # 3. MCP interface: upfront validation, compact mode, split status fields
        # =====================================================================
        print("== 3. MCP interface: validation, compact, split status")
        val_out = os.path.join(WORK, "val.txt")
        mcp.call("launch", command=f"foot -T valterm sh -c 'stty -echo; cat >{val_out}'")
        check("valterm opens", wait_for(lambda: find_win(mcp, title="valterm") is not None), True)
        mcp.call("i3_command", command='[title="^valterm$"] focus')

        # Bad screenshot_scale must fail BEFORE executing any action
        r_bad_scale = mcp.call(
            "batch",
            actions=[{"action": "type", "text": "SHOULD_NOT_RUN\n"}],
            screenshot=True,
            screenshot_scale=0.2,
        )
        time.sleep(0.2)
        val_got = open(val_out).read() if os.path.exists(val_out) else ""
        check("bad screenshot_scale rejected before running actions",
              (r_bad_scale.get("success"), r_bad_scale.get("code"), r_bad_scale.get("done"), val_got),
              (False, "invalid_params", 0, ""))

        # Bad action param later in batch rejected before running action 0
        r_bad_action = mcp.call(
            "batch",
            actions=[
                {"action": "type", "text": "SHOULD_NOT_RUN_2\n"},
                {"action": "scroll", "scroll_direction": "diagonal"},
            ],
        )
        time.sleep(0.2)
        val_got2 = open(val_out).read() if os.path.exists(val_out) else ""
        check("bad action param later in batch rejected upfront",
              (r_bad_action.get("success"), r_bad_action.get("code"), r_bad_action.get("done"), r_bad_action.get("failed_at"), val_got2),
              (False, "invalid_params", 0, 1, ""))

        # repeat > 100 is clamped on execution rather than rejected with invalid_params
        r_repeat_clamp = mcp.call("batch", actions=[{"action": "key", "text": "Right", "repeat": 105}])
        check("batch clamps repeat > 100 without invalid_params", r_repeat_clamp.get("success"), True)

        # Compact mode + split status fields
        r_compact = mcp.call(
            "batch",
            compact=True,
            actions=[
                *[{"action": "key", "text": "a"} for _ in range(50)],
                {"action": "windows"},
            ],
            screenshot=True,
            settle="input",
        )
        check("compact batch returns count and only inspection results",
              (r_compact.get("success"), r_compact.get("compact"), r_compact.get("done"), len(r_compact.get("results", []))),
              (True, True, 51, 1))
        check("split status fields present on settled batch",
              ("input_acked" in r_compact, "settled" in r_compact, "waited_ms" in r_compact),
              (True, True, True))
        r_none = mcp.call("screenshot", settle="none")
        check("settle=none reports settled=false with settle_reason",
              (r_none.get("success"), r_none.get("settled"), bool(r_none.get("settle_reason")), "input_acked" in r_none, "waited_ms" in r_none),
              (True, False, True, True, True))

        mcp.call("i3_command", command='[title="^valterm$"] kill')

        # =====================================================================
        # 4. Chromium counter page: settled truthfulness + wait_for_element / wait_for_value
        # =====================================================================
        print("== 4. Chromium counter page & AT-SPI wait_for_element / wait_for_value")
        PAGE = """<!doctype html><meta charset=utf-8><title>counter-test</title>
<body style="margin:0;font:24px monospace;background:#fff;color:#000">
<canvas id="bits" width="320" height="20" style="display:block"></canvas>
<div id="count" role="status" aria-label="counter">0</div>
<textarea id="area" aria-label="editor" spellcheck="false" style="width:1200px;height:400px;font:16px monospace"></textarea>
<div>
<input id="max5" maxlength="5" aria-label="max5" />
<input id="prevent" aria-label="prevent" />
<input id="steal" aria-label="steal-field" />
<input id="pw" type="password" aria-label="secret-pw" value="supersecret" />
</div>
<div id="delayed"></div>
<script>
const area = document.getElementById('area');
const count = document.getElementById('count');
const ctx = document.getElementById('bits').getContext('2d');
const prevent = document.getElementById('prevent');
const steal = document.getElementById('steal');
function drawBits(n) {
    // 16-bit marker: bit 15..0 in 16 blocks of 20x20 px; cyan=1 (#00ffff), magenta=0 (#ff00ff)
    for (let i = 0; i < 16; i++) {
        const bit = (n >> i) & 1;
        ctx.fillStyle = bit ? '#00ffff' : '#ff00ff';
        ctx.fillRect(i * 20, 0, 20, 20);
    }
}
drawBits(0);
area.addEventListener('input', () => {
    const n = area.value.length;
    count.textContent = String(n);
    drawBits(n);
});
prevent.addEventListener('keydown', (e) => {
    if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault();
    }
});
steal.addEventListener('input', () => {
    if (steal.value.length >= 1) {
        document.getElementById('pw').focus();
    }
});
let arrows = 0;
area.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
        arrows++;
        count.textContent = 'A' + arrows;
        drawBits(arrows);
    } else if (e.key === 'F8') {
        setTimeout(() => {
            const btn = document.createElement('button');
            btn.textContent = 'Appeared Button';
            document.getElementById('delayed').appendChild(btn);
        }, 300);
    } else if (e.key === 'F9') {
        area.value = 'x'.repeat(5000);
        area.setSelectionRange(5000, 5000);
        count.textContent = '5000';
        drawBits(5000);
    }
});
</script></body>"""

        def decode_png_counter(raw_reply):
            img_item = next((c for c in raw_reply.get("content", []) if c.get("type") == "image"), None)
            if not img_item:
                return None
            im = Image.open(io.BytesIO(base64.b64decode(img_item["data"]))).convert("RGB")
            # Locate the first row containing the cyan/magenta 320px strip (below Chromium chrome)
            strip_y = None
            for y in range(0, min(im.height, 300)):
                r, g, b = im.getpixel((10, y))
                if (r < 40 and g > 200 and b > 200) or (r > 200 and g < 40 and b > 200):
                    # Verify a few pixels down to avoid border anti-aliasing
                    if y + 10 < im.height:
                        strip_y = y + 10
                        break
            if strip_y is None:
                return None
            # Find left edge of strip
            strip_x = 0
            for x in range(0, min(im.width, 100)):
                r, g, b = im.getpixel((x, strip_y))
                if (r < 40 and g > 200 and b > 200) or (r > 200 and g < 40 and b > 200):
                    strip_x = x
                    break
            val = 0
            for i in range(16):
                r, g, b = im.getpixel((strip_x + i * 20 + 10, strip_y))
                if r < 80 and g > 180 and b > 180:
                    val |= (1 << i)
            return val

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.end_headers()
                self.wfile.write(PAGE.encode())

            def log_message(self, *_):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/"
        mcp.call("launch", command=f"chromium --no-sandbox --test-type --no-first-run --force-renderer-accessibility {url}")
        check("Chromium opens counter page", wait_for(lambda: any("counter-test" in (w.get("title") or "") for w in windows(mcp)), 30.0), True)
        chr_win = next((w for w in windows(mcp) if "counter-test" in (w.get("title") or "")), None)
        check("Chromium window found", chr_win is not None, True)
        if chr_win:
            mcp.call("i3_command", command=f'[con_id={chr_win["id"]}] focus')
            # Wait for the textarea to appear in AT-SPI using wait_for_element!
            r_we = mcp.call("wait_for_element", role="entry", name="editor", timeout=15)
            check("wait_for_element finds textarea", r_we.get("success"), True)
            # Focus textarea
            mcp.call("focus_element", role="entry", name="editor")
            time.sleep(0.2)

            # Test wait_for_element on dynamically added button
            r_dyn = mcp.call("batch", actions=[
                {"action": "key", "text": "F8"},
                {"action": "wait_for_element", "role": "button", "name": "Appeared Button", "timeout": 5},
            ])
            check("wait_for_element waits for delayed DOM button", r_dyn.get("success"), True)

            # Test password field refusal in wait_for_value
            r_pw = mcp.call("wait_for_value", role="password text", contains="super", timeout=1)
            check("wait_for_value refuses password field",
                  (r_pw.get("success"), r_pw.get("code") in ("secret_protected", "invalid_params")),
                  (False, True))

            # Test 10/50/250 chars in settle="input", 2000/4000 chars in settle="reaction"
            for label, n_chars, settle_mode in [
                ("10 chars input", 10, "input"),
                ("50 chars input", 50, "input"),
                ("250 chars input", 250, "input"),
                ("2000 chars reaction", 2000, "reaction"),
                ("4000 chars reaction", 4000, "reaction"),
            ]:
                # Clear textarea first
                mcp.call("batch", actions=[
                    {"action": "focus_element", "role": "entry", "name": "editor"},
                    {"action": "key", "text": "ctrl+a"},
                    {"action": "key", "text": "BackSpace"},
                    {"action": "wait_for_value", "role": "entry", "name": "editor", "length": 0, "timeout": 5},
                ])
                raw = mcp.call_raw(
                    "batch",
                    actions=[{"action": "type", "text": "a" * n_chars}],
                    screenshot=True,
                    settle=settle_mode,
                    compact=True,
                )
                r = raw["structuredContent"]
                shown_in_png = decode_png_counter(raw)
                settled = r.get("settled")
                # Truthfulness invariant: if settled=True, the screenshot MUST actually show all n_chars!
                truthful = (not settled) or (shown_in_png == n_chars)
                print(f"     {label}: settled={settled} reason={r.get('settle_reason')} waited_ms={r.get('waited_ms')} shown_in_png={shown_in_png}/{n_chars}", file=sys.stderr)
                check(f"Chromium {label}: settled=true only when picture shows {n_chars}", truthful, True)
                if not settled:
                    check(f"Chromium {label}: settled=false has settle_reason", bool(r.get("settle_reason")), True)
                # Ensure wait_for_value catches completion reliably
                r_wv = mcp.call("wait_for_value", role="entry", name="editor", length=n_chars, timeout=20)
                check(f"Chromium {label}: wait_for_value reaches {n_chars}", (r_wv.get("success"), r_wv.get("length")), (True, n_chars))

            # Test non-empty textarea: 5000 existing chars + type 3000 chars with settle="input"
            # Must compare against pre-type baseline (5000 + 3000 = 8000), never claiming settled=true prematurely. A
            # renderer starved by a busy machine may not catch up before the stall check gives up: then settled=false
            # with a reason, which is true, and the text is all there once it has.
            mcp.call("batch", actions=[
                {"action": "focus_element", "role": "entry", "name": "editor"},
                {"action": "key", "text": "F9"},
                {"action": "wait_for_value", "role": "entry", "name": "editor", "length": 5000, "timeout": 5},
            ])
            t0 = time.monotonic()
            raw_nonempty = mcp.call_raw(
                "batch",
                actions=[{"action": "type", "text": "a" * 3000}],
                screenshot=True,
                settle="input",
                compact=True,
            )
            dt_nonempty = (time.monotonic() - t0) * 1000.0
            r_ne = raw_nonempty["structuredContent"]
            shown_ne = decode_png_counter(raw_nonempty)
            print(f"     non-empty 5000+3000 input: wall={dt_nonempty:.0f}ms settled={r_ne.get('settled')} reason={r_ne.get('settle_reason')} waited_ms={r_ne.get('waited_ms')} shown_in_png={shown_ne}/8000", file=sys.stderr)
            check("Chromium non-empty 5000+3000 input: settled never lies",
                  (not r_ne.get("settled")) or (shown_ne == 8000), True)
            if not r_ne.get("settled"):
                check("Chromium non-empty 5000+3000 input: settled=false has settle_reason", bool(r_ne.get("settle_reason")), True)
            r_wv_ne = mcp.call("wait_for_value", role="entry", name="editor", length=8000, timeout=20)
            check("Chromium non-empty 5000+3000 input: wait_for_value reaches 8000",
                  (r_wv_ne.get("success"), r_wv_ne.get("length")), (True, 8000))

            # Test maxlength=5 with 16 chars: must break early (<1.5 s), report settled=false with reason and real waited_ms
            mcp.call("focus_element", role="entry", name="max5")
            time.sleep(0.1)
            t0 = time.monotonic()
            r_max5 = mcp.call(
                "batch",
                actions=[{"action": "type", "text": "a" * 16}],
                screenshot=True,
                settle="input",
            )
            dt_max5 = (time.monotonic() - t0) * 1000.0
            print(f"     maxlength=5 (16 chars) input: wall={dt_max5:.0f}ms settled={r_max5.get('settled')} reason={r_max5.get('settle_reason')} waited_ms={r_max5.get('waited_ms')}", file=sys.stderr)
            check("Chromium maxlength=5: fast break (<1.5s), settled=false, reason, waited_ms accounted",
                  (
                      r_max5.get("success"),
                      dt_max5 < 1500.0,
                      r_max5.get("settled"),
                      r_max5.get("settle_reason"),
                      (r_max5.get("waited_ms") or 0) >= 50,
                  ),
                  (True, True, False, "text_unconfirmed", True))

            # Test preventDefault() with 50 chars: must break early (<1.5 s), report settled=false with reason
            mcp.call("focus_element", role="entry", name="prevent")
            time.sleep(0.1)
            t0 = time.monotonic()
            r_prev = mcp.call(
                "batch",
                actions=[{"action": "type", "text": "b" * 50}],
                screenshot=True,
                settle="input",
            )
            dt_prev = (time.monotonic() - t0) * 1000.0
            print(f"     preventDefault (50 chars) input: wall={dt_prev:.0f}ms settled={r_prev.get('settled')} reason={r_prev.get('settle_reason')} waited_ms={r_prev.get('waited_ms')}", file=sys.stderr)
            check("Chromium preventDefault: fast break (<1.5s), settled=false, reason, waited_ms accounted",
                  (
                      r_prev.get("success"),
                      dt_prev < 1500.0,
                      r_prev.get("settled"),
                      r_prev.get("settle_reason"),
                      (r_prev.get("waited_ms") or 0) >= 50,
                  ),
                  (True, True, False, "text_unconfirmed", True))

            # Test wait_for_value timeout does NOT echo raw field text (reports length only)
            mcp.call("batch", actions=[
                {"action": "focus_element", "role": "entry", "name": "editor"},
                {"action": "key", "text": "ctrl+a"},
                {"action": "key", "text": "BackSpace"},
                {"action": "type", "text": "SENTINEL_UNLEAKED"},
                {"action": "wait_for_value", "role": "entry", "name": "editor", "equals": "SENTINEL_UNLEAKED", "timeout": 5},
            ])
            r_wv_to = mcp.call("wait_for_value", role="entry", name="editor", equals="NEVER_MATCHES", timeout=0.2)
            err_to = r_wv_to.get("error") or ""
            check("wait_for_value timeout reports length without echoing raw text",
                  (r_wv_to.get("success"), r_wv_to.get("code"), "SENTINEL_UNLEAKED" not in err_to, "length=17" in err_to),
                  (False, "timeout", True, True))

            # Re-focus textarea for 2000 arrows test
            mcp.call("focus_element", role="entry", name="editor")
            time.sleep(0.1)

            # Test 2000 arrow keys in settle="input": settled must not lie about premature picture
            arrow_actions = [{"action": "key", "text": "Right" if i % 2 == 0 else "Left"} for i in range(2000)]
            raw_arrows = mcp.call_raw("batch", actions=arrow_actions, screenshot=True, settle="input", compact=True)
            r_arrows = raw_arrows["structuredContent"]
            shown_arrows = decode_png_counter(raw_arrows)
            settled_arrows = r_arrows.get("settled")
            print(f"     2000 arrows input: settled={settled_arrows} reason={r_arrows.get('settle_reason')} waited_ms={r_arrows.get('waited_ms')} shown_in_png={shown_arrows}/2000", file=sys.stderr)
            check("Chromium 2000 arrows input: settled never lies",
                  (not settled_arrows) or (shown_arrows == 2000),
                  True)
            r_wv_arrows = mcp.call("wait_for_value", role="status", equals="A2000", timeout=20)
            check("Chromium 2000 arrows: wait_for_value reaches A2000", r_wv_arrows.get("success"), True)

            # Test set_text keeps TypingGuard::Exact: JS stealing focus to password field mid-typing aborts with focus_changed
            r_steal = mcp.call("set_text", role="entry", name="steal-field", text="z" * 4000)
            print(f"     set_text Exact guard on JS focus steal: {r_steal}", file=sys.stderr)
            check("set_text aborts with focus_changed when JS steals focus to password field",
                  (r_steal.get("success"), r_steal.get("code"), (r_steal.get("typed") or 0) < 4000),
                  (False, "focus_changed", True))

            # Test secret_protected refusal on wait_for_element and wait_for_value
            mcp.call("focus_element", role="password text")
            r_sec = mcp.call(
                "type",
                from_command=["printf", "MYSECRET123"],
                expect_domain="127.0.0.1",
                allow_http_localhost=True,
                expect_password=True,
            )
            print(f"     secret: {r_sec}", file=sys.stderr)
            check("secret typed into localhost password field", r_sec.get("success"), True)
            r_we_sec = mcp.call("wait_for_element", role="button", name="Appeared Button", timeout=1)
            r_wv_sec = mcp.call("wait_for_value", role="entry", name="editor", non_empty=True, timeout=1)
            check("wait_for_element refuses secret_protected window",
                  (r_we_sec.get("success"), r_we_sec.get("code")),
                  (False, "secret_protected"))
            check("wait_for_value refuses secret_protected window",
                  (r_wv_sec.get("success"), r_wv_sec.get("code")),
                  (False, "secret_protected"))
            mcp.call("unlock_screenshots")

        mcp.call("session_stop", name=SESSION)
    finally:
        mcp.close()
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"== {fails} failures")
        sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
