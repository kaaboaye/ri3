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
import agent_mcp5 as r5  # noqa: E402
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


# Astra's form of round 6: fields whose Enter is counted, one with maxlength, one whose page stops every other key, one
# that takes everything, and one that formats a phone number.
ENTER_PAGE = """<!doctype html><meta charset=utf-8><title>enter-test 0</title>
<body style="font:16px sans-serif">
<p>Enters: <span id=count>0</span></p>
<p><input aria-label="limited" maxlength="12" style="width:300px"></p>
<p><input aria-label="blocked" value="kept" style="width:300px"
   onkeydown="if (event.key !== 'Enter') event.preventDefault()"></p>
<p><input aria-label="free" style="width:300px"></p>
<p><input aria-label="phone" style="width:300px"
   oninput="var d = this.value.replace(/\\D/g, '').slice(0, 10);
            this.value = d.length > 6 ? '(' + d.slice(0, 3) + ') ' + d.slice(3, 6) + '-' + d.slice(6) : d"></p>
<script>
document.addEventListener('keydown', function (e) {
  if (e.key !== 'Enter') return;
  var c = document.getElementById('count');
  c.textContent = String(+c.textContent + 1);
  document.title = 'enter-test ' + c.textContent;
});
</script>"""


def enter(mcp):
    """Return after text checks that the field shows exactly what it has to (round 6: set_text past maxlength and into
    a field whose page stops the keys let Enter through, and in a full field with maxlength=12 typing 123 or 012 let it
    through, as the field still contained them). set_text checks the field shows its text."""
    print("== enter: Return after type and set_text into fields that do not take all of it")
    win = r5.open_page(mcp, ENTER_PAGE, "enter-test", "limited")
    enters = {"n": 0}

    def no_enter(what):
        time.sleep(0.3)
        check(f"{what}: no Enter", base.title_of(mcp, win), f"enter-test {enters['n']} - Chromium")

    def one_enter(what):
        enters["n"] += 1
        want = f"enter-test {enters['n']} - Chromium"
        check(f"{what}: Enter", wait_for(lambda: base.title_of(mcp, win) == want, 5) or base.title_of(mcp, win), True)

    def focus_end(name):
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "focus_element", "name": name, "document": True}, {"action": "key", "text": "End"}])
        check(f"focus {name}", r.get("success"), True)

    # type: as in round 6.
    focus_end("limited")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "1234567890123"},
                                                     {"action": "key", "text": "Return"}])
    check("type past maxlength, Return: text_unconfirmed", (r.get("code"), r.get("failed_at")), ("text_unconfirmed", 1))
    no_enter("type past maxlength")
    focus_end("blocked")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "abc"}, {"action": "key", "text": "Return"}])
    check("type into a field that stops keys, Return: text_unconfirmed", r.get("code"), "text_unconfirmed")
    no_enter("type into the blocked field")

    # set_text past maxlength and into the blocked field: refused, and Return after it too.
    for name, text in (("limited", "abcdefghijklmnop"), ("blocked", "xyz")):
        r = mcp.call("set_text", name=name, text=text, document=True)
        print(f"     set_text {name}: {r}")
        check(f"set_text into {name}: text_unconfirmed", (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
        r = mcp.call("key", text="Return")
        check(f"Return after set_text into {name}: text_unconfirmed", r.get("code"), "text_unconfirmed")
        no_enter(f"set_text into {name}")
        r = mcp.call("batch", screenshot=False, actions=[{"action": "set_text", "name": name, "text": text,
                                                          "document": True}, {"action": "key", "text": "Return"}])
        check(f"in a batch: stops at set_text into {name}", (r.get("code"), r.get("failed_at")), ("text_unconfirmed", 0))
        no_enter(f"batch set_text into {name}")

    # A full field: what is typed is dropped, whatever it is.
    r = mcp.call("set_text", name="limited", text="123456789012", document=True)
    check("set_text 12 characters into the limited field", r.get("success"), True)
    for more in ("999", "123", "012"):
        focus_end("limited")
        r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": more},
                                                         {"action": "key", "text": "Return"}])
        check(f"type {more} into the full field, Return: text_unconfirmed", (r.get("code"), r.get("failed_at")),
              ("text_unconfirmed", 1))
        no_enter(f"{more} into the full field")
        r = mcp.call("type", text=more + "\n")
        check(f"{more} with a line end: text_unconfirmed", r.get("code"), "text_unconfirmed")
        r = mcp.call("key", text="Return")
        check(f"and Return after that: text_unconfirmed", r.get("code"), "text_unconfirmed")
        no_enter(f"{more} with a line end into the full field")

    # What fields take goes on as before.
    r = mcp.call("set_text", name="free", text="Zażółć 123", document=True)
    check("set_text into the free field", (r.get("success"), r.get("verified")), (True, "exact"))
    r = mcp.call("key", text="Return")
    check("Return after it", r.get("success"), True)
    one_enter("set_text into the free field")
    focus_end("free")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": " ok"}, {"action": "type", "text": "!"},
                                                     {"action": "key", "text": "Return"}])
    check("type twice and Return into the free field", (r.get("success"), r.get("code")), (True, None))
    one_enter("type into the free field")
    check("which has it all", mcp.call("wait_for_value", name="free", equals="Zażółć 123 ok!", timeout=5).get("success"),
          True)
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "focus_element", "name": "free", "document": True}, {"action": "key", "text": "ctrl+a"},
        {"action": "type", "text": "new\n"}])
    check("over a selection with a line end", (r.get("success"), r.get("code")), (True, None))
    one_enter("over a selection")
    # A field that formats what it takes: with verify: "formatted" since round 8.
    r = mcp.call("set_text", name="phone", text="1234567890", document=True, verify="formatted")
    check("set_text into the phone field, which formats it", (r.get("success"), r.get("code")), (True, None))
    focus_end("phone")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "key", "text": "ctrl+a"},
                                                     {"action": "type", "text": "9876543210", "verify": "formatted"},
                                                     {"action": "key", "text": "Return"}])
    check("type into the phone field and Return", (r.get("success"), r.get("code")), (True, None))
    one_enter("the phone field")
    r = mcp.call("set_text", name="limited", text="abcdefghijklmnop", document=True, verify=False)
    check("set_text with verify: false", (r.get("success"), r.get("code")), (True, None))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="enter-test") is None, 10)


def double_wait(mcp):
    """The wait for a browser's renderer is the same for the same keys: a picture after wait_for_idle, which waited its
    2 s for 5000 keys, does not wait another 2 s but says renderer_unconfirmed (round 6: 2 s and 2 s again). New keys
    after it are waited for anew."""
    print("== double_wait: wait_for_idle and a picture after 5000 keys into a browser")
    win = r5.open_page(mcp, r5.R5_PAGE, "round5", "Go")
    r5.counter_reset(mcp, heavy=True)
    t0 = time.monotonic()
    raw = mcp.call_raw("batch", actions=r5.arrows(5000) + [{"action": "wait_for_idle", "timeout": 10}], screenshot=True,
                       settle="input")
    took = time.monotonic() - t0
    r = raw["structuredContent"]
    idle = next((x for x in r.get("results", []) if x.get("action") == "wait_for_idle"), {})
    print(f"     5000 keys: {took:.1f} s idle={idle} settled={r.get('settled')} reason={r.get('settle_reason')} "
          f"picture waited={r.get('waited_ms')} ms")
    check("wait_for_idle waited for the renderer and says renderer_unconfirmed",
          (idle.get("renderer_unconfirmed"), idle.get("waited_ms", 0) >= 1500), (True, True))
    check("the picture does not wait for it again: renderer_unconfirmed at once",
          (r.get("settled"), r.get("settle_reason"), r.get("waited_ms", 9999) < 1000),
          (False, "renderer_unconfirmed", True))
    check("the page got them all", mcp.call("wait_for_value", role="status", equals="K5000", timeout=30).get("success"),
          True)
    # The next keys are waited for again: 400 keys take 2 s, and are settled then.
    raw = mcp.call_raw("batch", actions=r5.arrows(400), screenshot=True, settle="input")
    r = raw["structuredContent"]
    print(f"     400 keys after: settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')}")
    check("400 keys after it: waited for", r.get("waited_ms", 0) >= 1000, True)
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="round5") is None, 10)


def timings(mcp):
    """Every reply says how long it took (elapsed_ms), and a batch with timings: true how long each step took (round 6:
    no times in the replies, so the agent could only guess what was slow)."""
    print("== timings: elapsed_ms and the times of a batch's steps")
    t0 = time.monotonic()
    r = mcp.call("windows")
    took = (time.monotonic() - t0) * 1000
    check("windows says elapsed_ms", isinstance(r.get("elapsed_ms"), (int, float)), True)
    check("within what the call took", 0 <= r.get("elapsed_ms", -1) <= took, True)
    raw = mcp.call_raw("screenshot", scale=0.25)
    check("a screenshot says it too, in its text as well",
          ("elapsed_ms" in raw["structuredContent"], '"elapsed_ms"' in raw["content"][-1]["text"]), (True, True))
    steps = [{"action": "wait", "duration": 0.1}, {"action": "i3_command", "command": "nop"},
             {"action": "wait", "duration": 0.05, "if": {"window": {"title": "no such window"}}},
             {"action": "cursor_position"}]
    r = mcp.call("batch", actions=steps, screenshot=True, screenshot_scale=0.25)
    check("without timings: true one field more than before, elapsed_ms",
          ("timings" in r, "elapsed_ms" in r), (False, True))
    r = mcp.call("batch", actions=steps, screenshot=True, screenshot_scale=0.25, timings=True)
    times = r.get("timings") or []
    print(f"     timings: {times} elapsed_ms={r.get('elapsed_ms')}")
    check("a time for each step and the picture",
          [(t.get("index"), t.get("action")) for t in times],
          [(0, "wait"), (1, "i3_command"), (2, "wait"), (3, "cursor_position"), (None, "screenshot")])
    check("the wait took its 100 ms", 95 <= (times[0].get("ms", 0) if times else 0) < 1000, True)
    check("the skipped one did not wait", (times[2].get("ms", 99) if len(times) > 2 else 99) < 50, True)
    check("they add up to no more than the call",
          sum(t.get("ms", 0) for t in times) <= r.get("elapsed_ms", 0), True)
    r = mcp.call("batch", actions=steps, timings="yes")
    check("timings must be a boolean", (r.get("code"), r.get("done")), ("invalid_params", 0))


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("x11_unicode", x11_unicode), ("wtype_x11", wtype_x11), ("enter", enter),
                              ("double_wait", double_wait), ("timings", timings)]:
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
