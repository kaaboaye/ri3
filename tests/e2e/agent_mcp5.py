#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 5 (agent-mcp5.sh), what GPT Astra found in round 4.
RI3_SECTIONS=dialogs,… runs only those sections. Helpers come from agent_mcp4.py."""

import os
import shutil
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
from agent_mcp4 import Mcp, check, decode_bits, find_win, picture, read, wait_for, wanted  # noqa: E402
from PIL import ImageChops  # noqa: E402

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


# Round 4's form (a counter drawn at the top left, a <select>, a text area) and what round 5 needs besides.
SPINNER = '<div id="spinner" role="progressbar" aria-label="Loading">loading</div>'
R5_EXTRA = """
<label>Plan<select id="plan" onchange="document.getElementById('price').value = this.value + ' price'">
<option>Free</option><option disabled>Pro</option><option>Team</option></select></label>
<input id="price" aria-label="price" value="Free price" style="width:200px">
"""
R5_PAGE = base.FORM_PAGE.replace("<title>form-test</title>", "<title>round5</title>").replace(SPINNER, SPINNER + R5_EXTRA)
assert R5_EXTRA in R5_PAGE


def open_page(mcp, page, title, ready):
    """Opens `page` in Chromium (a new window of the one running, if any) and gives the window's id."""
    url = base.serve(page)
    base.launch_chromium(mcp, url)
    check(f"Chromium opens {title}", wait_for(lambda: find_win(mcp, contains=title) is not None, 30), True)
    win = find_win(mcp, contains=title)
    mcp.call("i3_command", command=f"[con_id={win['id']}] focus")
    check(f"{title} is in the accessibility tree",
          mcp.call("wait_for_element", name=ready, timeout=15).get("success"), True)
    return win["id"]


def choices(mcp, chromium):
    """select_option never chooses a disabled option (<option disabled>): it refuses at once and changes nothing."""
    print("== choices: a disabled option")
    t0 = time.monotonic()
    r = mcp.call("select_option", name="Plan", option="Pro")
    took = (time.monotonic() - t0) * 1000
    print(f"     disabled option: {took:.0f} ms {r}")
    check("select_option of a disabled option: refused with the code disabled", (r.get("success"), r.get("code")),
          (False, "disabled"))
    check("at once", took < 500, True)
    check("the list still shows Free", mcp.call("wait_for_value", name="Plan", equals="Free", timeout=2).get("success"),
          True)
    time.sleep(0.3)
    check("onchange did not run", mcp.call("wait_for_value", name="price", equals="Free price", timeout=1).get("success"),
          True)
    r = mcp.call("batch", actions=[
        {"action": "select_option", "name": "Plan", "option_index": 1},
    ])
    check("by index in a batch too", (r.get("success"), r.get("code")), (False, "disabled"))
    r = mcp.call("select_option", name="Plan", option="Team")
    check("an enabled option of the same list is chosen", (r.get("success"), r.get("option")), (True, "Team"))
    check("and its onchange ran", mcp.call("wait_for_value", name="price", equals="Team price", timeout=5).get("success"),
          True)


def conditions(mcp, chromium):
    """A batch step with `if` runs only if an element is there, is not, or a window is open; else it is skipped. It is
    no optional step: one whose condition holds and that fails stops the batch. `document: true` keeps every selector
    to the web page."""
    print("== conditions: if element / absent / window, and document in every selector")
    r = mcp.call("batch", compact=False, actions=[
        {"action": "click_element", "role": "button", "name": "Accept cookies",
         "if": {"element": {"role": "button", "name": "Accept cookies"}}},
        {"action": "click_element", "role": "button", "name": "Go", "if": {"element": {"role": "button", "name": "Go"}}},
        {"action": "key", "text": "Escape", "if": {"absent": {"role": "progress bar", "name": "Loading"}}},
        {"action": "key", "text": "Escape", "if": {"window": {"title": "Save As"}}},
    ])
    print(f"     {r}")
    check("steps whose condition does not hold are skipped, the batch goes on",
          (r.get("success"), r.get("done"), r.get("skipped"), [x.get("skipped") for x in r.get("results", [])]),
          (True, 1, 3, [True, None, True, True]))
    check("the one whose condition holds ran", wait_for(lambda: base.title_of(mcp, chromium) == "clicked - Chromium", 5),
          True)
    # A condition that comes within its timeout: x takes the spinner away after 0.3 s.
    t0 = time.monotonic()
    r = mcp.call("batch", actions=[
        {"action": "left_click", "coordinate": [1100, 700]},
        {"action": "key", "text": "x"},
        {"action": "click_element", "role": "check box", "name": "Agree",
         "if": {"absent": {"role": "progress bar", "name": "Loading"}, "timeout": 3}},
    ])
    took = (time.monotonic() - t0) * 1000
    check("a condition waited for runs its step", (r.get("success"), r.get("skipped"), r.get("done")), (True, None, 3))
    check("after the spinner went", took > 250, True)
    r = mcp.call("wait_for_state", role="check box", name="Agree", state="checked", value=False, timeout=3)
    check("the check box x checked was clicked again", r.get("success"), True)
    # No optional in disguise: a step that runs and fails stops the batch.
    r = mcp.call("batch", actions=[
        {"action": "set_text", "role": "button", "name": "Go", "text": "no", "if": {"element": {"role": "button", "name": "Go"}}},
        {"action": "key", "text": "r"},
    ])
    check("a step whose condition holds and fails stops the batch", (r.get("success"), r.get("failed_at"), r.get("done")),
          (False, 0, 0))

    # document: true in the selectors of every tool: the page, not the browser's own controls.
    r = mcp.call("wait_for_element", role="button", name="Reload", timeout=2)
    check("the browser's Reload button is found without document", r.get("success"), True)
    for action, extra in [("wait_for_element", {"timeout": 0.3}), ("click_element", {}), ("focus_element", {}),
                          ("scroll_into_view", {}), ("wait_for_state", {"state": "enabled", "timeout": 0.3})]:
        r = mcp.call(action, role="button", name="Reload", document=True, **extra)
        check(f"{action} with document: true does not find it", (r.get("success"), r.get("code")),
              (False, "timeout" if "timeout" in extra else "not_found"))
    r = mcp.call("wait_for_value", name="price", equals="Team price", document=True, timeout=3)
    check("wait_for_value with document: true reads the page", r.get("success"), True)
    r = mcp.call("set_text", role="entry", name="price", text="Set in the page", document=True)
    check("set_text with document: true", r.get("success"), True)
    r = mcp.call("batch", actions=[
        {"action": "select_option", "name": "Plan", "option": "Free", "document": True},
        {"action": "wait_for_value", "name": "price", "equals": "Free price", "document": True, "timeout": 3},
        {"action": "key", "text": "Escape", "if": {"element": {"role": "button", "name": "Reload", "document": True}}},
    ])
    check("select_option and a condition with document: true",
          (r.get("success"), r.get("skipped")), (True, 1))
    els = mcp.call("elements", role="button", name="Go", document=True)
    go = next((e for e in els.get("elements", []) if e.get("name") == "Go"), None)
    reload_el = next((e for e in mcp.call("elements", role="button", name="Reload").get("elements", [])), None)
    if go and reload_el:
        r = mcp.call("click_element", id=go["id"], document=True)
        check("an element of the page by id with document: true", r.get("success"), True)
        r = mcp.call("wait_for_element", id=reload_el["id"], document=True, timeout=0.3)
        check("one of the browser's by id is not in the page", (r.get("success"), r.get("code")), (False, "timeout"))


def emoji(mcp, _chromium):
    """Typing over a selection with characters beyond U+FFFF in the field is confirmed (round 4: text_unconfirmed with
    the right value). Chromium gives the ends of such a selection wrongly through AT-SPI."""
    print("== emoji: a selection with characters beyond U+FFFF replaced")
    field = {"role": "entry", "name": "editor"}
    cases = [
        # (what the field has, keys that select, what is typed, what it has then)
        ("ab🚀cd", ["End", "shift+Left", "shift+Left", "shift+Left"], "XYZ0123456", "abXYZ0123456"),
        ("ab🚀cd", ["End", "Left", "Left", "shift+Left"], "0123456789X", "ab0123456789Xcd"),
        ("ab🚀cd", ["Home", "shift+Right", "shift+Right", "shift+Right"], "🛰 satellite 🌍 earth", "🛰 satellite 🌍 earthcd"),
        ("🚀 rocket 🚀 launch 🚀!", ["End", "shift+Left", "shift+Left", "shift+Left"], "abcdefghijk", "🚀 rocket 🚀 launchabcdefghijk"),
        ("𝔘𝔫𝔦𝔠𝔬𝔡𝔢 text", ["ctrl+a"], "plain text again", "plain text again"),
        ("plain text", ["End", "shift+Left", "shift+Left"], "🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀", "plain te🚀🚀🚀🚀🚀🚀🚀🚀🚀🚀"),
    ]
    for before, keys, typed, after in cases:
        r = mcp.call("set_text", **field, text=before)
        check(f"the field has {before!r}", mcp.call("wait_for_value", **field, equals=before, timeout=5).get("success"),
              True)
        r = mcp.call("batch", actions=[{"action": "key", "text": k} for k in keys] + [{"action": "type", "text": typed}],
                     screenshot=True, settle="input")
        print(f"     {before!r} {keys} {typed!r}: settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')}")
        check(f"{typed!r} over a selection of {before!r}: settled", (r.get("success"), r.get("settled"), r.get("settle_reason")),
              (True, True, None))
        check(f"and the field has {after!r}", mcp.call("wait_for_value", **field, equals=after, timeout=5).get("success"), True)


def article_page():
    """Like a long Wikipedia article: a header, a table of contents beside it, 700 paragraphs with links straight in one
    container, the heading External links near its end, and navigation boxes after it. Opens scrolled to the end."""
    toc = "".join(f'<li><a href="#s{i}">Section {i}</a></li>' for i in range(80))
    body = []
    for i in range(700):
        if i % 25 == 0:
            body.append(f'<h2 id="s{i // 25}">Section {i // 25}</h2>')
        links = " ".join(f'<a href="#p{i}-{k}">link {i}.{k}</a>' for k in range(4))
        body.append(f"<p>Paragraph {i} of the article, with {links} in it.</p>")
    body.append('<h2 id="external">External links</h2><ul>'
                + "".join(f'<li><a href="#e{k}">External site {k}</a></li>' for k in range(5)) + "</ul>")
    navbox = "".join(f'<a href="#n{k}">Navbox entry {k}</a> ' for k in range(60))
    return f"""<!doctype html><meta charset=utf-8><title>article-test</title>
<body style="margin:0;font:14px sans-serif">
<header><a href="#">Main page</a> <a href="#">Contents</a> <a href="#">Random</a> <input aria-label="Search"></header>
<div style="display:flex">
<nav style="position:sticky;top:0;align-self:flex-start;width:200px;height:100vh;overflow:auto"><ul>{toc}</ul></nav>
<main id="content" style="flex:1">{"".join(body)}<div style="font-size:11px">{navbox}</div></main>
</div>
<script>addEventListener('load', () => scrollTo(0, document.body.scrollHeight));</script>
</body>"""


def big_tree(mcp, _chromium):
    """A heading on the screen at the end of a long page is found, by every tool, also where the whole tree is too large
    to be read (round 4: truncated, not there)."""
    print("== big_tree: the end of a long article")
    win = open_page(mcp, article_page(), "article-test", "Main page")
    time.sleep(0.5)
    t0 = time.monotonic()
    r = mcp.call("elements", role="heading", name="External links")
    took = (time.monotonic() - t0) * 1000
    found = [e for e in r.get("elements", []) if e.get("name") == "External links"]
    print(f"     elements: {took:.0f} ms truncated={r.get('truncated')} found={found}")
    check("elements finds the heading on the screen", len(found), 1)
    rect = (found or [{}])[0].get("rect") or [0, -1, 0, 0]
    check("where the picture shows it", 0 <= rect[1] < 800, True)
    r = mcp.call("elements", name="External site 3")
    check("and a link below it by name alone",
          "link" in [e.get("role") for e in r.get("elements", []) if e.get("name") == "External site 3"], True)
    for action in ("wait_for_element", "scroll_into_view", "click_element"):
        t0 = time.monotonic()
        r = mcp.call(action, role="heading", name="External links", **({"timeout": 5} if action == "wait_for_element" else {}))
        print(f"     {action}: {(time.monotonic() - t0) * 1000:.0f} ms {r.get('success')} {r.get('code')} {r.get('error', '')[:100]}")
        check(f"{action} finds it", r.get("success"), True)
    r = mcp.call("elements", document=True, interactive=True, max_elements=300)
    names = [e.get("name") for e in r.get("elements", [])]
    print(f"     elements interactive (300): truncated={r.get('truncated')} {names[:8]} … {names[-8:]}")
    check("a listing that is cut short has what is on the screen, the table of contents beside the article too",
          (r.get("truncated"), "External site 0" in names, "Navbox entry 59" in names, "Section 3" in names),
          (True, True, True, True))
    check("what is on the screen comes first", names.index("External site 0") < names.index("link 0.0"), True)
    mcp.call("i3_command", command=f"[con_id={win}] kill")


def arrows(n):
    return [{"action": "key", "text": "Right" if i % 2 else "Left"} for i in range(n)]


def counter_reset(mcp, heavy):
    """Keys go to the page body: `h` makes each arrow take 1.5 ms, `r` only counts from 0 again."""
    r = mcp.call("batch", actions=[{"action": "left_click", "coordinate": [1100, 700]},
                                   {"action": "key", "text": "h" if heavy else "r"},
                                   {"action": "wait_for_value", "role": "status", "equals": "K0", "timeout": 5}])
    check("the counter starts at 0", r.get("success"), True)


def bursts(mcp, chromium):
    """Many keys into a browser: wait_for_idle keeps what is known about its renderer, the wait for it grows without a
    step, and a wait for the result confirms it."""
    print("== bursts: wait_for_idle, no step at 400 keys, explicit confirmation")
    # Astra: 5000 arrows, wait_for_idle, then a picture with settled: true that showed 267 of them. 2000 to a page that
    # takes 1.5 ms for each: 3 s for the renderer, 10 s by the rule.
    counter_reset(mcp, heavy=True)
    t0 = time.monotonic()
    raw = mcp.call_raw("batch", actions=arrows(2000) + [{"action": "wait_for_idle"}], screenshot=True, settle="input")
    took = (time.monotonic() - t0) * 1000
    r = raw["structuredContent"]
    idle = next((x for x in r.get("results", []) if x.get("action") == "wait_for_idle"), {})
    shown = decode_bits(raw)
    print(f"     2000 + wait_for_idle: {took:.0f} ms idle={idle} settled={r.get('settled')} reason={r.get('settle_reason')} shown={shown}")
    check("wait_for_idle after 2000 keys says the renderer is unconfirmed", idle.get("renderer_unconfirmed"), True)
    check("and the picture after it too", (r.get("settled"), r.get("settle_reason")), (False, "renderer_unconfirmed"))
    check("the page got them all", mcp.call("wait_for_value", role="status", equals="K2000", timeout=20).get("success"),
          True)

    # Round 4: 398 arrows waited 2060 ms for a settled picture, 402 arrows 262 ms for renderer_unconfirmed.
    waited = {}
    for n in (398, 402):
        counter_reset(mcp, heavy=False)
        raw = mcp.call_raw("batch", actions=arrows(n), screenshot=True, settle="input")
        r = raw["structuredContent"]
        waited[n] = r.get("waited_ms") or 0
        print(f"     {n} keys: settled={r.get('settled')} reason={r.get('settle_reason')} waited={waited[n]} shown={decode_bits(raw)}")
        check(f"{n} keys: the page got them all",
              mcp.call("wait_for_value", role="status", equals=f"K{n}", timeout=10).get("success"), True)
    check("398 and 402 keys wait about as long", abs(waited[398] - waited[402]) < 500, True)
    check("and not more than about 2 s", max(waited.values()) < 2600, True)

    # Astra: after 2000 arrows wait_for_value saw K2000 and the picture was right, but said renderer_unconfirmed.
    counter_reset(mcp, heavy=True)
    raw = mcp.call_raw("batch", actions=arrows(2000) + [
        {"action": "wait_for_value", "role": "status", "equals": "K2000", "timeout": 20}], screenshot=True, settle="input")
    r = raw["structuredContent"]
    shown = decode_bits(raw)
    print(f"     2000 + wait_for_value equals: settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')} shown={shown}")
    check("a wait for the result (equals) confirms the renderer: settled, showing 2000",
          (r.get("success"), r.get("settled"), shown), (True, True, 2000))
    # What holds on the way there proves nothing.
    counter_reset(mcp, heavy=True)
    raw = mcp.call_raw("batch", actions=arrows(2000) + [
        {"action": "wait_for_value", "role": "status", "contains": "K", "timeout": 5}], screenshot=True, settle="input")
    r = raw["structuredContent"]
    check("a wait with contains does not: renderer_unconfirmed", (r.get("settled"), r.get("settle_reason")),
          (False, "renderer_unconfirmed"))
    check("the page got them all", mcp.call("wait_for_value", role="status", equals="K2000", timeout=20).get("success"),
          True)


def everyday(mcp):
    """tests/perf/agent.py --browser: ten everyday steps (20 key presses into a text field) and a picture. Round 4 took
    3 s for the first and 6 s (its deadline, renderer_busy) for each after it: more than 16 keys took the path for a
    renderer that answers late, which waits for a frame after the last input. The steps click into the page's field:
    at (640, 20), the GTK benchmark window's entry, they clicked Chromium's tab strip, and their keys went nowhere.

    Then keys that draw nothing right after the browser drew a few frames. So went the keys of those steps in a new
    window while its tab's loading spinner drew, and in full runs the first picture waited for a frame after them until
    Chromium happened to redraw its page (waited 3.6–3.9 s), or 6 s (renderer_busy). A scroll draws such frames at will."""
    print("== everyday: ten steps into a browser and a picture")
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "perf"))
    import agent as bench  # tests/perf/agent.py

    win = open_page(mcp, bench.BENCH_PAGE, "Agent Benchmark Page", "search")
    field = bench.middle(mcp.call("wait_for_element", name="search", document=True, timeout=5)["element"])
    steps = bench.in_field(bench.TEN, field)
    mcp.call("left_click", coordinate=field)
    for i in range(3):
        t0 = time.monotonic()
        r = mcp.call("batch", actions=steps, screenshot=True, settle="input")
        took = (time.monotonic() - t0) * 1000
        print(f"     ten steps: {took:.0f} ms settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')}")
        check(f"ten everyday steps and a picture ({i + 1}): settled in under a second",
              (r.get("success"), r.get("settled"), took < 1000), (True, True, True))
    check("they typed into the page's field",
          mcp.call("wait_for_value", name="search", equals="search term!", timeout=5).get("success"), True)

    # Off the field, so that no caret blinks: Shift then draws nothing.
    mcp.call("left_click", coordinate=[640, 500])
    for i, direction in enumerate(("down", "up", "down")):
        r = mcp.call("batch", screenshot=True, settle="input", actions=[
            {"action": "scroll", "coordinate": [640, 400], "scroll_direction": direction, "scroll_amount": 5},
            {"action": "wait", "duration": 0.15},
            {"action": "key", "text": "shift"},
            {"action": "wait", "duration": 0.15},
            {"action": "key", "text": "shift"},
        ])
        print(f"     scroll, Shift: settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')}")
        check(f"keys that draw nothing after a scroll ({i + 1}): the picture settled in under a second",
              (r.get("success"), r.get("settled"), (r.get("waited_ms") or 0) < 1000), (True, True, True))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="Agent Benchmark Page") is None, 10)


# A long page of rows that each look different, so that a picture tells how far it is scrolled, with a search field at
# its top: what is typed there draws its length at the top left as 16 cyan (1) and magenta (0) squares (decode_bits),
# and 120 ms after the last key, as a search box asks for them after a pause, its suggestions and 0x8000 with how many.
# Chromium now and then empties a canvas that a page drew before Chromium showed its new window: the page is hidden for
# a moment (visibilitychange to hidden and back within a millisecond, while ri3 tells the window nothing), and the
# canvas comes back empty half a second later (contextlost, contextrestored). The page draws it again then.
PACE_ROWS = "".join(f'<div style="height:24px;background:hsl({i * 37 % 360},60%,75%)">row {i}</div>' for i in range(1000))
PACE_PAGE = """<!doctype html><meta charset=utf-8><title>pace-test</title>
<body style="margin:0;font:16px sans-serif;background:#fff">
<canvas id="bits" width="320" height="20" style="display:block"></canvas>
<input id="query" aria-label="query" style="margin:10px;width:400px">
<ul id="suggestions" role="listbox" aria-label="suggestions"></ul>
""" + PACE_ROWS + """
<script>
const bits = document.getElementById('bits'), ctx = bits.getContext('2d');
let shown = 0;
function drawBits(n) { shown = n; for (let i = 0; i < 16; i++) { ctx.fillStyle = ((n >> i) & 1) ? '#00ffff' : '#ff00ff'; ctx.fillRect(i * 20, 0, 20, 20); } }
bits.addEventListener('contextrestored', () => drawBits(shown));
drawBits(0);
const query = document.getElementById('query'), list = document.getElementById('suggestions');
let timer = 0;
query.addEventListener('input', () => {
  clearTimeout(timer);
  list.replaceChildren();
  drawBits(query.value.length);
  timer = setTimeout(() => {
    for (const word of query.value.split(' ').filter((w) => w)) {
      const item = document.createElement('li');
      item.setAttribute('role', 'option');
      item.textContent = word + ' suggestion';
      list.append(item);
    }
    drawBits(0x8000 | list.children.length);
  }, 120);
});
</script></body>"""


def same(a, b):
    """Whether two pictures are the same, pixel for pixel."""
    return a is not None and b is not None and a.size == b.size and ImageChops.difference(a, b).getbbox() is None


def pace(mcp):
    """What a picture right after keys into a browser shows, now that frames alone no longer give it a window of 250 ms
    and a quiet of 220 (`settle: "input"` says 50 and 40): keys that scroll the page with an animation, and a page that
    answers a moment later. A picture that says settled shows where the page ends up; the default one waits for the
    answer of a search box, `settle: "input"` for what the keys draw at once."""
    print("== pace: keys that scroll a page, a page that answers later")
    win = open_page(mcp, PACE_PAGE, "pace-test", "query")
    # Into the page, off the field: the keys scroll it, and no text cursor blinks.
    mcp.call("left_click", coordinate=[900, 500])
    before = picture(mcp.call_raw("screenshot", settle="input"))
    for keys in (["Down"] * 3, ["Page_Down"], ["Up", "Up"], ["Page_Down"] * 3, ["End"], ["Home"]):
        t0 = time.monotonic()
        raw = mcp.call_raw("batch", actions=[{"action": "key", "text": k} for k in keys], screenshot=True, settle="input")
        took = (time.monotonic() - t0) * 1000
        r = raw["structuredContent"]
        shown = picture(raw)
        time.sleep(1.0)
        final = picture(mcp.call_raw("screenshot", settle="input"))
        print(f"     {keys}: {took:.0f} ms settled={r.get('settled')} reason={r.get('settle_reason')} "
              f"waited={r.get('waited_ms')} the same as a second later={same(shown, final)}")
        check(f"{keys} scrolled the page", final is not None and not same(final, before), True)
        check(f"{keys}: settled only if the picture shows where the page ended up",
              (not r.get("settled")) or same(shown, final), True)
        before = final

    focused = mcp.call("focus_element", name="query", document=True)
    seen = []

    def number():
        seen[:] = [mcp.call_raw("screenshot", settle="input")]
        return decode_bits(seen[-1]) == 0

    drawn = wait_for(number, 5)
    if not drawn:
        print(f"     focus_element: {focused}; the number shown last: {decode_bits(seen[-1]) if seen else None}"
              " (picture: target/e2e/agent-mcp5-number.png)")
        if seen and picture(seen[-1]):
            picture(seen[-1]).save("/src/target/e2e/agent-mcp5-number.png")
    check("the page draws its number", drawn, True)
    for mode, words in (("reaction", "red green blue"), ("input", "one two"), ("reaction", "alpha beta gamma delta"),
                        ("input", "x y z")):
        raw = mcp.call_raw("batch", screenshot=True, settle=mode, actions=[
            {"action": "key", "text": "ctrl+a"}, {"action": "key", "text": "BackSpace"}, {"action": "type", "text": words}])
        r = raw["structuredContent"]
        shown = decode_bits(raw)
        answer = 0x8000 | len(words.split())
        print(f"     {words!r} ({mode}): settled={r.get('settled')} reason={r.get('settle_reason')} "
              f"waited={r.get('waited_ms')} shown={shown if shown is None else hex(shown)}")
        if mode == "reaction":
            check(f"{words!r}, the default picture: settled, with the suggestions", (r.get("settled"), shown),
                  (True, answer))
        else:
            check(f"{words!r}, settle input: settled, with all of the text",
                  (r.get("settled"), shown in (len(words), answer)), (True, True))
        check("the suggestions came", mcp.call("wait_for_element", name=f"{words.split()[-1]} suggestion", document=True,
                                               timeout=5).get("success"), True)
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="pace-test") is None, 10)


def chromium_sections(mcp):
    # First, in a browser of its own: with another window of it open the steps never took 6 s.
    if wanted("everyday"):
        everyday(mcp)
    if wanted("pace"):
        pace(mcp)
    sections = [("choices", choices), ("conditions", conditions), ("emoji", emoji), ("bursts", bursts), ("big_tree", big_tree)]
    if not any(wanted(name) for name, _ in sections):
        return
    chromium = open_page(mcp, R5_PAGE, "round5", "Go")
    for name, section in sections:
        if wanted(name):
            section(mcp, chromium)
    mcp.call("i3_command", command=f"[con_id={chromium}] kill")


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
        chromium_sections(mcp)
        mcp.call("session_stop", name=SESSION)
    finally:
        mcp.close()
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"== {base.fails} failures")
        sys.exit(1 if base.fails else 0)


if __name__ == "__main__":
    main()
