#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 7 (agent-mcp7.sh), what GPT Astra found in round 6.
RI3_SECTIONS=x11_unicode,… runs only those sections. Helpers come from agent_mcp4.py and agent_mcp5.py."""

import os
import shutil
import subprocess
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
from agent_mcp4 import Mcp, check, find_win, read, wait_for, wanted  # noqa: E402

SESSION = "agent-mcp7"
WORK = base.WORK
POLISH = "Zażółć gęślą jaźń"


def open_editor(mcp, title, out, x11):
    backend = "x11" if x11 else "wayland"
    mcp.call("launch", command=f"env GDK_BACKEND={backend} python3 /src/tests/e2e/editor_gtk.py '{title}' {out}")
    check(f"{title} opens", wait_for(lambda: find_win(mcp, title=title) is not None, 15), True)
    editor = find_win(mcp, title=title) or {}
    check(f"{title} on {backend}", editor.get("x11"), x11)
    mcp.call("i3_command", command=f"[con_id={editor.get('id')}] focus")
    check(f"{title}: its text view is in the tree",
          mcp.call("wait_for_value", role="text", equals="DOCUMENT CONTENT", timeout=15).get("success"), True)
    return editor.get("id")


def close(mcp, win, title):
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, title=title) is None, 10)


def x11_unicode(mcp):
    """Text with characters the keyboard layout does not have arrives in X11 apps as it does in Wayland ones (round 6:
    `Zażółć gęślą jaźń` came as `Za1234 g56l7 ja89` into Mousepad and xfce4-terminal on Xwayland, and a Save As name
    `próba 01.txt` as `pr2ba 01.txt`, while type said it succeeded)."""
    print("== x11_unicode: Polish text into GTK on X11 and Wayland, a Save As name, a terminal")
    for x11 in (True, False):
        backend = "x11" if x11 else "wayland"
        title = f"pl-{backend}.txt - Editor"
        out = os.path.join(WORK, f"pl-{backend}")
        win = open_editor(mcp, title, out, x11)
        for n in range(3):
            r = mcp.call("batch", screenshot=False, actions=[
                {"action": "key", "text": "ctrl+a"},
                {"action": "type", "text": POLISH},
                {"action": "key", "text": "ctrl+d"},
            ])
            check(f"{backend} {n}: the batch", (r.get("success"), r.get("code")), (True, None))
            check(f"{backend} {n}: the document has the text",
                  wait_for(lambda o=out: read(o + ".doc") == POLISH, 5) or read(out + ".doc"), True)
            os.unlink(out + ".doc") if os.path.exists(out + ".doc") else None
        # Characters of the layout around them, a line end and a tab, many distinct ones (more keymaps than one).
        mixed = "Łódź\tżółw ąę\nПривет, мир! Ωμέγα ß ÆØÅ ĳ ŉ ő ű"
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "key", "text": "ctrl+a"},
            {"action": "type", "text": mixed},
            {"action": "key", "text": "ctrl+d"},
        ])
        check(f"{backend}: mixed text", (r.get("success"), r.get("code")), (True, None))
        check(f"{backend}: the document has the mixed text",
              wait_for(lambda o=out: read(o + ".doc") == mixed, 5) or read(out + ".doc"), True)
        # The name in a Save As: a line end at its end presses Return.
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "key", "text": "ctrl+shift+s"},
            {"action": "wait_for_window", "title": "Save As", "focused": True, "timeout": 15},
            {"action": "wait_for_value", "role": "text", "equals": "untitled.txt", "timeout": 10},
            {"action": "key", "text": "ctrl+a"},
            {"action": "type", "text": "próba 01.txt\n"},
        ])
        check(f"{backend}: Save As", (r.get("success"), r.get("code")), (True, None))
        check(f"{backend}: saved as próba 01.txt",
              wait_for(lambda o=out: read(o + ".saved") == "/tmp/próba 01.txt", 10) or read(out + ".saved"), True)
        if os.path.exists("/tmp/próba 01.txt"):
            os.unlink("/tmp/próba 01.txt")
        if find_win(mcp, title="Save As"):
            mcp.call("key", text="Escape")
        close(mcp, win, title)

    # A terminal on X11 reads keys with Xlib, not GTK.
    out = os.path.join(WORK, "xterm.txt")
    mcp.call("launch", command=f"env LC_ALL=C.UTF-8 xterm -u8 -T xterm-pl -e sh -c 'cat > {out}'")
    check("xterm opens", wait_for(lambda: find_win(mcp, title="xterm-pl") is not None, 15), True)
    xterm = (find_win(mcp, title="xterm-pl") or {}).get("id")
    mcp.call("i3_command", command=f"[con_id={xterm}] focus")
    time.sleep(0.5)
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": POLISH + "\n"}, {"action": "key", "text": "ctrl+d"}])
    print(f"     xterm: {r}")
    if r.get("success"):
        check("xterm: the file has the text", wait_for(lambda: read(out) == POLISH + "\n", 5) or read(out), True)
    else:
        # Where it cannot be confirmed, type must not say it worked.
        check("xterm: refused, nothing typed", (r.get("code"), read(out) in ("", None)), ("x11_unsupported", True))
        mcp.call("key", text="ctrl+d")
    wait_for(lambda: find_win(mcp, title="xterm-pl") is None, 10)
    if find_win(mcp, title="xterm-pl"):
        close(mcp, xterm, "xterm-pl")


def wtype_x11(_mcp):
    """Programs that type with a virtual keyboard of their own (wtype, dictation tools) on the user's desktop: into an
    X11 window the text is what was typed (round 7: every character came as another one, digits mostly, as the window
    looked its keys up in the keymap of the seat, which was back right after them)."""
    print("== wtype_x11: wtype into a GTK entry on X11, on the desktop the session runs on")
    msg = "/src/target/debug/ri3-msg"
    out_path = os.path.join(WORK, "wtype-x11.out")
    env = dict(os.environ, GDK_BACKEND="x11", LANG="C.UTF-8")
    with open(out_path, "w") as out:
        app = subprocess.Popen(["python3", "/src/tests/e2e/entry_gtk.py", "wtype-x11"], stdout=out, env=env)
    try:
        def focused():
            tree = subprocess.run([msg, "-t", "get_tree"], capture_output=True, text=True).stdout
            return '"focused":true' in tree.split('"name":"wtype-x11"')[0].rsplit("{", 3)[-1] or \
                '"name":"wtype-x11"' in tree and subprocess.run(
                    [msg, "[title=\"^wtype-x11$\"] focus"], capture_output=True).returncode == 0
        check("the X11 entry opens", wait_for(focused, 15), True)
        time.sleep(0.5)

        def last():
            lines = (read(out_path) or "").splitlines()
            return lines[-1] if lines else None

        for text in (POLISH, "abc xyz", "Zażółć gęślą jaźń, 10 €!"):
            subprocess.run(["wtype", "-M", "ctrl", "a", "-m", "ctrl", "-k", "BackSpace"], env=env)
            check(f"emptied before {text!r}", wait_for(lambda: last() in (None, "''"), 5) or last(), True)
            subprocess.run(["wtype", text], env=env)
            check(f"wtype {text!r}", wait_for(lambda t=text: last() == repr(t), 5) or last(), True)
    finally:
        app.terminate()
        app.wait(5)


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("x11_unicode", x11_unicode), ("wtype_x11", wtype_x11)]:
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
