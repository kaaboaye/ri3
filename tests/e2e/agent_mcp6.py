#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 6 (agent-mcp6.sh), what GPT Astra found in round 5.
RI3_SECTIONS=focus,… runs only those sections. Helpers come from agent_mcp4.py and agent_mcp5.py."""

import os
import shutil
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
import agent_mcp5 as r5  # noqa: E402
from agent_mcp4 import Mcp, check, decode_bits, find_win, wait_for, wanted  # noqa: E402

SESSION = "agent-mcp6"
WORK = base.WORK

# Like https://www.selenium.dev/selenium/web/web-form.html, where Astra found it: a text input, a disabled one and a
# read-only one, and a heading that takes no focus.
WEB_FORM = """<!doctype html><meta charset=utf-8><title>Web form</title>
<body style="font:16px sans-serif">
<h1>Web form</h1>
<form onsubmit="return false" style="display:flex;flex-direction:column;gap:12px;width:400px">
<label>Text input <input type="text" id="my-text-id" name="my-text"></label>
<label>Password <input type="password" name="my-password"></label>
<label>Textarea <textarea name="my-textarea"></textarea></label>
<label>Disabled input <input type="text" name="my-disabled" placeholder="Disabled input" disabled></label>
<label>Readonly input <input type="text" name="my-readonly" value="Readonly input" readonly></label>
<button type="button" id="later" disabled>Later</button>
</form>
</body>"""


def value_of(mcp, name, document=True):
    els = mcp.call("elements", name=name, role="entry", document=document).get("elements", [])
    field = next((e for e in els if e.get("name") == name), None)
    return None if field is None else field.get("text", "")


def focus(mcp):
    """set_text, focus_element and what types after them never act on another field than the one asked for: a disabled
    field is refused with disabled, one that takes no focus with not_focusable, and no key is sent (round 5: set_text
    on the disabled field replaced the text of the field before it, and said it succeeded)."""
    print("== focus: a disabled field, by name, by id, pinned, and what types after focus_element")
    win = r5.open_page(mcp, WEB_FORM, "Web form", "Text input")
    r = mcp.call("set_text", name="Text input", text="Strażnik 123", document=True)
    check("set_text into the text input", r.get("success"), True)
    check("it has the text", mcp.call("wait_for_value", name="Text input", equals="Strażnik 123", timeout=5).get("success"),
          True)

    def unchanged(what):
        time.sleep(0.3)
        check(f"{what}: the text input still has its text", value_of(mcp, "Text input"), "Strażnik 123")
        check(f"{what}: the disabled input is still empty", value_of(mcp, "Disabled input") in ("", None), True)

    t0 = time.monotonic()
    r = mcp.call("set_text", name="Disabled input", text="Próba 456")
    took = (time.monotonic() - t0) * 1000
    print(f"     set_text by name: {took:.0f} ms {r}")
    check("set_text on the disabled input by name: refused with disabled", (r.get("success"), r.get("code")),
          (False, "disabled"))
    check("at once", took < 1000, True)
    unchanged("by name")
    els = mcp.call("elements", name="Disabled input", role="entry", document=True).get("elements", [])
    disabled = next((e for e in els if e.get("name") == "Disabled input"), None)
    check("the disabled input is listed", disabled is not None, True)
    if disabled:
        r = mcp.call("set_text", id=disabled["id"], text="Próba 456")
        check("by id: refused with disabled", (r.get("success"), r.get("code")), (False, "disabled"))
        unchanged("by id")
    r = mcp.call("batch", target_window_id=win, screenshot=False, actions=[
        {"action": "set_text", "name": "Disabled input", "text": "Próba 456"},
    ])
    check("in a batch pinned to the window: refused with disabled", (r.get("success"), r.get("code"), r.get("failed_at")),
          (False, "disabled", 0))
    unchanged("pinned")
    r = mcp.call("focus_element", name="Disabled input")
    check("focus_element on it: refused with disabled", (r.get("success"), r.get("code")), (False, "disabled"))
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "focus_element", "name": "Disabled input"},
        {"action": "type", "text": "Próba 456"},
        {"action": "key", "text": "Return"},
    ])
    check("focus_element and type in a batch: stops at focus_element, nothing typed",
          (r.get("success"), r.get("code"), r.get("failed_at"), r.get("done")), (False, "disabled", 0, 0))
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "focus_element", "role": "entry", "name": "Disabled input"},
        {"action": "type", "from_command": ["echo", "Sekret 789"], "expect_domain": "127.0.0.1",
         "allow_http_localhost": True},
    ])
    check("and before a secret", (r.get("success"), r.get("code"), r.get("failed_at")), (False, "disabled", 0))
    unchanged("focus_element and type")
    r = mcp.call("click_element", name="Disabled input")
    check("click_element on it: refused with disabled", (r.get("success"), r.get("code")), (False, "disabled"))
    r = mcp.call("click_element", role="button", name="Later")
    check("click_element on a disabled button: refused with disabled", (r.get("success"), r.get("code")),
          (False, "disabled"))

    r = mcp.call("focus_element", role="heading", name="Web form")
    print(f"     focus_element on a heading: {r}")
    check("focus_element on a heading, which takes no focus: not_focusable", (r.get("success"), r.get("code")),
          (False, "not_focusable"))
    # What may take the focus still does, and says so only once it has it.
    r = mcp.call("focus_element", name="Readonly input")
    check("focus_element on the read-only input (not disabled)", r.get("success"), True)
    # focus_element confirmed it; the wait only reads it back, and a busy machine took longer than half a second to find
    # the element by name (focus_element on the heading before it took 1.1 s).
    check("which has the focus then",
          mcp.call("wait_for_state", name="Readonly input", state="focused", timeout=5).get("success"), True)
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "focus_element", "name": "Text input"},
        {"action": "key", "text": "End"},
        {"action": "type", "text": " ok"},
        {"action": "wait_for_value", "name": "Text input", "equals": "Strażnik 123 ok", "timeout": 5},
    ])
    check("focus_element and type into the text input", r.get("success"), True)
    r = mcp.call("set_text", name="Textarea", text="line")
    check("set_text into the textarea", (r.get("success"), value_of(mcp, "Text input")), (True, "Strażnik 123 ok"))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="Web form") is None, 10)


def wiki_page():
    """Like Wikipedia: the whole page in a box as high as the window (Chromium takes `showing` from it, at the top of
    the page, while what overflows it is on the screen), a long article in it, External links near its end. Opens
    scrolled to the end. The box listens to clicks, else Chromium leaves it out of the tree (Wikipedia's is in it)."""
    page = r5.article_page().replace("<title>article-test</title>", "<title>wiki-test</title>")
    page = page.replace('<body style="margin:0;font:14px sans-serif">',
                        '<body style="margin:0;font:14px sans-serif">'
                        '<div class="mw-page-container" style="height:100vh" onclick="void 0">')
    page = page.replace("<script>", "</div><script>")
    assert "mw-page-container" in page and page.count("</div><script>") == 1
    return page


def wiki(mcp):
    """The heading at the end of a long article on the screen is found where the page's content overflows a box that is
    not on the screen (round 5 on Wikipedia: elements gave six headings from the start, wait_for_element ran out of
    time, if element and if absent were both skipped). A condition that cannot be checked is not false."""
    print("== wiki: a heading on the screen in content that overflows a box off the screen")
    win = r5.open_page(mcp, wiki_page(), "wiki-test", "Main page")
    time.sleep(0.5)
    t0 = time.monotonic()
    r = mcp.call("elements", role="heading", name="External links")
    took = (time.monotonic() - t0) * 1000
    found = [e for e in r.get("elements", []) if e.get("name") == "External links"]
    print(f"     elements: {took:.0f} ms truncated={r.get('truncated')} found={found}")
    check("elements finds the heading", len(found), 1)
    rect = (found or [{}])[0].get("rect") or [0, -1, 0, 0]
    check("on the screen", 0 <= rect[1] < 800, True)
    r = mcp.call("elements", role="heading")
    names = [e.get("name") for e in r.get("elements", [])]
    check("a list of all headings has it first", names[:1], ["External links"])
    t0 = time.monotonic()
    r = mcp.call("wait_for_element", role="heading", name="External links", timeout=4)
    took = (time.monotonic() - t0) * 1000
    check("wait_for_element finds it within its 4 s", r.get("success"), True)
    print(f"     wait_for_element: {took:.0f} ms")
    for action in ("scroll_into_view", "click_element"):
        r = mcp.call(action, role="heading", name="External links")
        check(f"{action} finds it", r.get("success"), True)
    r = mcp.call("batch", compact=False, screenshot=False, actions=[
        {"action": "key", "text": "shift", "if": {"element": {"role": "heading", "name": "External links"}}},
        {"action": "key", "text": "shift", "if": {"absent": {"role": "heading", "name": "External links"}}},
        # By name alone the tree is walked (with a role a browser gives all of that role at once, agent-mcp8).
        {"action": "key", "text": "shift", "if": {"element": {"name": "No such heading"}}},
        {"action": "key", "text": "shift", "if": {"absent": {"name": "No such heading"}}},
        {"action": "key", "text": "shift", "if": {"window": {"title": "No such window"}}},
    ])
    results = r.get("results", [])
    print(f"     conditions: {results}")
    check("if element of the heading: runs", (r.get("success"), (results or [{}])[0].get("skipped")), (True, None))
    check("if absent of the heading: skipped, condition_false",
          [(x.get("skipped"), x.get("if"), x.get("reason")) for x in results[1:2]], [(True, False, "condition_false")])
    check("if element and if absent of one that may be in what was not read: skipped as tree_incomplete, not false",
          [(x.get("skipped"), x.get("if"), x.get("reason")) for x in results[2:4]],
          [(True, "unknown", "tree_incomplete")] * 2)
    check("if window: condition_false", [(x.get("if"), x.get("reason")) for x in results[4:5]], [(False, "condition_false")])
    r = mcp.call("wait_for_element", name="No such heading", timeout=0.5)
    check("wait_for_element says tree_incomplete as well", (r.get("code"), r.get("tree_incomplete")), ("timeout", True))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="wiki-test") is None, 10)


INCOGNITO_PAGE = """<!doctype html><meta charset=utf-8><title>{title}</title>
<label>field <input aria-label="field"></label>"""


def incognito(mcp):
    """A batch pinned to an Incognito window: Chromium names its AT-SPI frame "TITLE (Incognito)" (round 5:
    ambiguous_window even with one window). Each of two such windows gets what is meant for it."""
    print("== incognito: pinned batches in Incognito windows")
    ids = []
    for title in ("ri3 · Text", "ri3 · Text 2"):
        url = base.serve(INCOGNITO_PAGE.format(title=title))
        base.launch_chromium(mcp, f"--incognito --new-window {url}")
        check(f"{title} opens", wait_for(lambda t=title: find_win(mcp, title=f"{t} - Chromium") is not None, 30), True)
        ids.append((find_win(mcp, title=f"{title} - Chromium") or {}).get("id"))
    check("two windows", len(set(ids)), 2)
    for n, win in enumerate(ids):
        mcp.call("i3_command", command=f"[con_id={win}] focus")
        r = mcp.call("batch", target_window_id=win, screenshot=False, actions=[
            {"action": "wait_for_element", "name": "field", "document": True, "timeout": 15},
            {"action": "set_text", "name": "field", "text": f"pinned {n}"},
            {"action": "wait_for_value", "name": "field", "equals": f"pinned {n}", "timeout": 5},
        ])
        print(f"     window {n}: {r.get('success')} {r.get('code')} {r.get('error', '')[:100]}")
        check(f"pinned to Incognito window {n}: set_text and wait_for_value", (r.get("success"), r.get("code")), (True, None))
    for n, win in enumerate(ids):
        # A window behind another tab shows no elements: in front, each has its own text.
        mcp.call("i3_command", command=f"[con_id={win}] focus")
        r = mcp.call("wait_for_value", name="field", window=win, equals=f"pinned {n}", timeout=5)
        check(f"window {n} has its own text", r.get("success"), True)
    for win in ids:
        mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="ri3 · Text") is None, 10)


PAGE_A = """<!doctype html><meta charset=utf-8><title>page-a</title>
<input aria-label="search" style="width:300px">"""
PAGE_B = """<!doctype html><meta charset=utf-8><title>page-b</title><p>Arrived</p>"""
# A field that does not keep what is typed, and a form whose Return says it was submitted.
PAGE_LOSE = """<!doctype html><meta charset=utf-8><title>page-lose</title>
<input aria-label="lossy" oninput="this.value = ''"
       onkeydown="if (event.key === 'Enter') document.title = 'submitted'" style="width:300px">"""


def navigate(mcp):
    """Ctrl+L, typing an address and Return go to it every time (round 5: all said success and the browser stayed: the
    text went into the page, as Chromium gives the address bar the focus only once the page let Ctrl+L pass). Return
    right after typing into a browser's text field that does not show it is not pressed (text_unconfirmed)."""
    print("== navigate: Ctrl+L, an address, Return")
    url_a, url_b = base.serve(PAGE_A), base.serve(PAGE_B)
    base.launch_chromium(mcp, url_a)
    check("page A opens", wait_for(lambda: find_win(mcp, title="page-a - Chromium") is not None, 30), True)
    win = find_win(mcp, title="page-a - Chromium")["id"]
    mcp.call("i3_command", command=f"[con_id={win}] focus")
    r = mcp.call("wait_for_element", name="search", document=True, timeout=15)
    check("its search field is in the tree", r.get("success"), True)
    x, y, w, h = (r.get("element") or {}).get("rect") or [10, 117, 300, 20]
    search = [x + w // 2, y + h // 2]
    arrived = 0
    for i in range(6):
        # Into the page's field with a click, which Chromium takes as the user's (a fresh Chromium in the test's
        # session takes keys only after one).
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "left_click", "coordinate": search},
            {"action": "wait_for_state", "name": "search", "document": True, "state": "focused", "timeout": 5},
            {"action": "key", "text": "ctrl+l"},
            {"action": "type", "text": url_b},
            {"action": "key", "text": "Return"},
            {"action": "wait_for_window", "title": "page-b - Chromium", "timeout": 5},
        ])
        ok = r.get("success") is True
        arrived += ok
        if not ok:
            print(f"     {i}: {r}")
            print(f"     fields: {mcp.call('elements', role='entry')}")
        searched = value_of(mcp, "search") if not ok else ""
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "key", "text": "ctrl+l"},
            {"action": "type", "text": url_a + "\n"},
            {"action": "wait_for_window", "title": "page-a - Chromium", "timeout": 5},
            {"action": "wait_for_element", "name": "search", "document": True, "timeout": 5},
        ])
        check(f"back to page A ({i})", (r.get("success"), searched in ("", None)), (True, True))
    check("Ctrl+L, the address and Return arrived every time", arrived, 6)

    url_lose = base.serve(PAGE_LOSE)
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+l"},
        {"action": "type", "text": url_lose + "\n"},
        {"action": "wait_for_window", "title": "page-lose - Chromium", "timeout": 5},
        {"action": "wait_for_element", "name": "lossy", "document": True, "timeout": 5},
        {"action": "left_click", "coordinate": search},
        {"action": "type", "text": "abc"},
        {"action": "key", "text": "Return"},
    ])
    print(f"     a field that drops the text: {r}")
    check("Return after typing into a field that does not show it: text_unconfirmed at Return",
          (r.get("success"), r.get("code"), r.get("failed_at")), (False, "text_unconfirmed", 6))
    time.sleep(0.3)
    check("and Return was not pressed", base.title_of(mcp, win), "page-lose - Chromium")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "abc\n"}])
    check("nor with a line end at the end of the text", (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
    check("still not submitted", base.title_of(mcp, win), "page-lose - Chromium")
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="page-") is None, 10)


def confirm(mcp):
    """Only a wait whose condition did not hold when it began confirms the renderer (round 5: equals on another field
    that the keys did not change, and length 5 of a counter from 13000 to 18000, said settled at 427 of 5000 and 14185
    of 18000). confirm_renderer: true says what is waited for is the final result."""
    print("== confirm: what confirms a browser's renderer")
    win = r5.open_page(mcp, r5.R5_PAGE, "round5", "Go")
    # Another field, not changed by the keys: its value holds at once.
    r5.counter_reset(mcp, heavy=True)
    raw = mcp.call_raw("batch", actions=r5.arrows(2000) + [
        {"action": "wait_for_value", "name": "price", "equals": "Free price", "timeout": 5}], screenshot=True,
        settle="input")
    r = raw["structuredContent"]
    shown = decode_bits(raw)
    print(f"     equals on another field: settled={r.get('settled')} reason={r.get('settle_reason')} shown={shown}")
    check("equals on a field the keys did not change confirms nothing", (r.get("settled"), r.get("settle_reason")),
          (False, "renderer_unconfirmed"))
    check("the page got them all", mcp.call("wait_for_value", role="status", equals="K2000", timeout=20).get("success"),
          True)
    # The counter is K1000 (length 5) before and K2000 after.
    r5.counter_reset(mcp, heavy=True)
    r = mcp.call("batch", actions=r5.arrows(1000) + [
        {"action": "wait_for_value", "role": "status", "equals": "K1000", "timeout": 10}])
    check("the counter at 1000", r.get("success"), True)
    raw = mcp.call_raw("batch", actions=r5.arrows(1000) + [
        {"action": "wait_for_value", "role": "status", "length": 5, "timeout": 5}], screenshot=True, settle="input")
    r = raw["structuredContent"]
    shown = decode_bits(raw)
    print(f"     length 5 from K1000: settled={r.get('settled')} reason={r.get('settle_reason')} shown={shown}")
    check("length that held before the keys confirms nothing", (r.get("settled"), r.get("settle_reason")),
          (False, "renderer_unconfirmed"))
    check("the page got them all", mcp.call("wait_for_value", role="status", equals="K2000", timeout=20).get("success"),
          True)
    # The agent says it is the final result.
    raw = mcp.call_raw("batch", actions=[
        {"action": "wait_for_value", "role": "status", "equals": "K2000", "timeout": 5, "confirm_renderer": True}],
        screenshot=True, settle="input")
    r = raw["structuredContent"]
    check("confirm_renderer: true confirms what held at once", (r.get("settled"), decode_bits(raw)), (True, 2000))
    # A wait that saw the result come still confirms by itself.
    r5.counter_reset(mcp, heavy=True)
    raw = mcp.call_raw("batch", actions=r5.arrows(2000) + [
        {"action": "wait_for_value", "role": "status", "equals": "K2000", "timeout": 20}], screenshot=True,
        settle="input")
    r = raw["structuredContent"]
    check("equals that came while waiting confirms: settled, showing 2000", (r.get("settled"), decode_bits(raw)),
          (True, 2000))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="round5") is None, 10)


def x11_dialog(mcp):
    """An X11 dialog larger than the screen is on the screen, its name field too (round 5: Mousepad's Save As on X11,
    1203x936 from a larger monitor, was 46 px above the 800 px of the session: GTK centers such a dialog)."""
    print("== x11_dialog: a Save As larger than the screen")
    out = os.path.join(WORK, "editor6")
    mcp.call("launch", command=f"env GDK_BACKEND=x11 RI3_DIALOG_SIZE=1203x936 python3 /src/tests/e2e/editor_gtk.py "
                               f"'notes.txt - Editor' {out}")
    check("the editor opens", wait_for(lambda: find_win(mcp, title="notes.txt - Editor") is not None, 15), True)
    editor = find_win(mcp, title="notes.txt - Editor")
    check("on X11", editor.get("x11"), True)
    mcp.call("i3_command", command=f"[con_id={editor['id']}] focus")
    check("its text view is in the tree",
          mcp.call("wait_for_value", role="text", equals="DOCUMENT CONTENT", timeout=15).get("success"), True)
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+shift+s"},
        {"action": "wait_for_window", "title": "Save As", "focused": True, "timeout": 15},
    ])
    check("Save As opens", r.get("success"), True)
    if not r.get("success"):
        print(f"     {r}")
    mcp.call("wait_for_idle", timeout=3)
    dialog = find_win(mcp, title="Save As") or {}
    x, y, w, h = dialog.get("rect", [0, -1, 0, 0])
    print(f"     Save As: {dialog.get('rect')} x11={dialog.get('x11')}")
    check("the dialog is on the screen", (x >= 0, y >= 0, x + w <= 1280, y + h <= 800), (True, True, True, True))
    r = mcp.call("wait_for_value", role="text", equals="untitled.txt", timeout=10)
    rect = (r.get("element") or {}).get("rect") or [0, -1, 0, 0]
    check("its name field is on the screen", (r.get("success"), rect[1] >= 0), (True, True))
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "Escape"},
        {"action": "wait_for_window", "title": "notes.txt - Editor", "focused": True, "timeout": 5},
    ])
    check("the dialog closes", (r.get("success"), find_win(mcp, title="Save As")), (True, None))
    mcp.call("i3_command", command=f"[con_id={editor['id']}] kill")
    check("and the editor", wait_for(lambda: not any(w.get("x11") for w in base.windows(mcp)), 10), True)


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("x11_dialog", x11_dialog), ("focus", focus), ("wiki", wiki), ("navigate", navigate),
                              ("confirm", confirm), ("incognito", incognito)]:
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
