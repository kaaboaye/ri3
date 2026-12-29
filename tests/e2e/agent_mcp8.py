#!/usr/bin/env python3
"""End-to-end tests for ri3-agent MCP round 8 (agent-mcp8.sh), what GPT Astra found in round 7.
RI3_SECTIONS=verify,… runs only those sections. Helpers come from agent_mcp4.py and agent_mcp5.py."""

import json
import os
import shutil
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import agent_mcp4 as base  # noqa: E402
import agent_mcp5 as r5  # noqa: E402
import agent_mcp6 as r6  # noqa: E402
from agent_mcp4 import Mcp, check, find_win, wait_for, wanted  # noqa: E402

SESSION = "agent-mcp8"
WORK = base.WORK

# Astra's form of round 7: a field that takes digits only, up to 12, one whose page stops every key but Enter, one that
# takes everything, one that formats a phone number; Enters are counted in the title.
VERIFY_PAGE = """<!doctype html><meta charset=utf-8><title>verify-test 0</title>
<body style="font:16px sans-serif">
<p>Enters: <span id=count>0</span></p>
<p><input aria-label="digits" maxlength="12" inputmode="numeric" style="width:300px"
   oninput="this.value = this.value.replace(/\\D/g, '')"></p>
<p><input aria-label="blocked" style="width:300px" onkeydown="if (event.key !== 'Enter') event.preventDefault()"></p>
<p><input aria-label="free" style="width:300px"></p>
<p><input aria-label="phone" style="width:300px"
   oninput="var d = this.value.replace(/\\D/g, '').slice(0, 10);
            this.value = d.length > 6 ? '(' + d.slice(0, 3) + ') ' + d.slice(3, 6) + '-' + d.slice(6) : d"></p>
<script>
document.addEventListener('keydown', function (e) {
  if (e.key !== 'Enter') return;
  var c = document.getElementById('count');
  c.textContent = String(+c.textContent + 1);
  document.title = 'verify-test ' + c.textContent;
});
</script>"""


def verify(mcp):
    """Return after text, and set_text, check that the field shows exactly the text, unless verify: "formatted" lets a
    field format it (round 7: letters and digits alone were compared, so 12,34 passed for 1234, -27.50 for 2750, a
    character past maxlength for nothing, and !?! for an empty field, and Enter was pressed). Every check says how it
    came out (verified)."""
    print("== verify: exact by default, formatted when asked, said in verified")
    win = r5.open_page(mcp, VERIFY_PAGE, "verify-test", "digits")
    enters = {"n": 0}

    def title():
        return base.title_of(mcp, win)

    def no_enter(what):
        time.sleep(0.3)
        check(f"{what}: no Enter", title(), f"verify-test {enters['n']} - Chromium")

    def one_enter(what):
        enters["n"] += 1
        want = f"verify-test {enters['n']} - Chromium"
        check(f"{what}: Enter", wait_for(lambda: title() == want, 5) or title(), True)

    def emptied(name):
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "focus_element", "name": name, "document": True}, {"action": "key", "text": "ctrl+a"},
            {"action": "key", "text": "BackSpace"},
            {"action": "wait_for_value", "name": name, "document": True, "equals": "", "timeout": 5}])
        check(f"{name} emptied", r.get("success"), True)

    # type and Return into the field of digits: what it dropped changes the value.
    for typed, shows in (("12,34", "1234"), ("-27.50", "2750"), ("123456789012!", "123456789012")):
        for mode in (None, "formatted"):
            emptied("digits")
            step = {"action": "type", "text": typed}
            if mode:
                step["verify"] = mode
            r = mcp.call("batch", screenshot=False, actions=[step, {"action": "key", "text": "Return"}])
            print(f"     {typed} ({mode or 'default'}): {r.get('code')} {r.get('error', '')[:160]}")
            check(f"type {typed} ({mode or 'default'}) and Return: text_unconfirmed at Return",
                  (r.get("code"), r.get("failed_at")), ("text_unconfirmed", 1))
            check(f"the field has {shows}",
                  mcp.call("wait_for_value", name="digits", document=True, equals=shows, timeout=2).get("success"), True)
            no_enter(f"{typed} ({mode or 'default'})")
        emptied("digits")
        r = mcp.call("type", text=typed + "\n")
        check(f"{typed} with a line end: text_unconfirmed", (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
        no_enter(f"{typed} with a line end")
    # What the field takes as it is.
    emptied("digits")
    r = mcp.call("type", text="2750\n")
    check("2750 with a line end into the field of digits: verified exact", (r.get("success"), r.get("verified")),
          (True, "exact"))
    one_enter("2750")

    # set_text !?! into a field whose page stops the keys: empty, which has the same letters and digits as !?!.
    for mode in (None, "formatted"):
        extra = {"verify": mode} if mode else {}
        r = mcp.call("set_text", name="blocked", text="!?!", document=True, **extra)
        print(f"     set_text !?! ({mode or 'default'}): {r}")
        check(f"set_text !?! into the blocked field ({mode or 'default'}): text_unconfirmed",
              (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
        r = mcp.call("key", text="Return")
        check("Return after it: text_unconfirmed", r.get("code"), "text_unconfirmed")
        no_enter(f"set_text !?! ({mode or 'default'})")
        r = mcp.call("batch", screenshot=False, actions=[
            {"action": "set_text", "name": "blocked", "text": "!?!", "document": True, **extra},
            {"action": "key", "text": "Return"}])
        check("in a batch: stops at set_text", (r.get("code"), r.get("failed_at")), ("text_unconfirmed", 0))
        no_enter(f"batch set_text !?! ({mode or 'default'})")

    # A field that formats a phone number: only with verify: "formatted".
    r = mcp.call("set_text", name="phone", text="1234567890", document=True)
    check("set_text into the phone field, by default: text_unconfirmed", (r.get("success"), r.get("code")),
          (False, "text_unconfirmed"))
    check("which says what the field shows", "(123) 456-7890" in r.get("error", ""), True)
    r = mcp.call("set_text", name="phone", text="1234567890", document=True, verify="formatted")
    check("with verify: formatted: verified formatted", (r.get("success"), r.get("verified")), (True, "formatted"))
    r = mcp.call("key", text="Return")
    check("Return after it: verified formatted", (r.get("success"), r.get("verified")), (True, "formatted"))
    one_enter("set_text into the phone field, formatted")
    emptied("phone")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "9876543210"},
                                                     {"action": "key", "text": "Return"}])
    check("type into the phone field and Return, by default: text_unconfirmed", (r.get("code"), r.get("failed_at")),
          ("text_unconfirmed", 1))
    no_enter("type into the phone field")
    emptied("phone")
    r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "9876543210", "verify": "formatted"},
                                                     {"action": "key", "text": "Return"}])
    check("with verify: formatted", (r.get("success"), r.get("code")), (True, None))
    check("and a compact batch keeps what was not exact",
          [(x.get("action"), x.get("verified")) for x in r.get("results", [])], [("key", "formatted")])
    one_enter("type into the phone field, formatted")

    # What takes the text as it is says so.
    r = mcp.call("set_text", name="free", text="Zażółć 123", document=True)
    check("set_text into the free field: verified exact", (r.get("success"), r.get("verified")), (True, "exact"))
    r = mcp.call("key", text="Return")
    check("Return after it: verified exact", (r.get("success"), r.get("verified")), (True, "exact"))
    one_enter("set_text into the free field")
    r = mcp.call("batch", screenshot=False, compact=False, actions=[
        {"action": "focus_element", "name": "free", "document": True}, {"action": "key", "text": "End"},
        {"action": "type", "text": ", -27.50!"}, {"action": "key", "text": "Return"}])
    check("type and Return into it: verified exact",
          (r.get("success"), (r.get("results") or [{}])[-1].get("verified")), (True, "exact"))
    one_enter("type into the free field")
    check("which has it all",
          mcp.call("wait_for_value", name="free", equals="Zażółć 123, -27.50!", timeout=5).get("success"), True)

    # verify: false checks nothing and says so.
    r = mcp.call("set_text", name="digits", text="12,34", document=True, verify=False)
    check("set_text with verify: false: verified skipped", (r.get("success"), r.get("verified")), (True, "skipped"))
    emptied("digits")
    r = mcp.call("type", text="12,34\n", verify=False)
    check("type with verify: false and a line end: verified skipped", (r.get("success"), r.get("verified")),
          (True, "skipped"))
    one_enter("type with verify: false")
    for bad in ("loose", 1):
        r = mcp.call("set_text", name="free", text="x", document=True, verify=bad)
        check(f"verify {bad!r}: invalid_params", r.get("code"), "invalid_params")
        r = mcp.call("batch", screenshot=False, actions=[{"action": "type", "text": "x", "verify": bad}])
        check(f"type in a batch with verify {bad!r}: invalid_params, nothing done", (r.get("code"), r.get("done")),
              ("invalid_params", 0))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="verify-test") is None, 10)


PAGE_ONE = "<!doctype html><meta charset=utf-8><title>address-one</title><p>one</p>"
PAGE_KEEPS = """<!doctype html><meta charset=utf-8><title>address-keeps</title><p>keeps</p><script>
onkeydown = e => { if (e.ctrlKey) e.preventDefault(); if (e.key == 'Enter') document.title = 'address-return' }
</script>"""
PAGE_TWO = "<!doctype html><meta charset=utf-8><title>address-two</title><p>two</p>"


def address(mcp):
    """The address bar completes what is typed with a suggestion after it, selected: Return takes it, as it does for a
    person, and that counts as exact (round 7 let any field do that; now only the browser's own controls)."""
    print("== address: the address bar's completion")
    url_one = base.serve(PAGE_ONE)
    win = r5.open_page(mcp, PAGE_TWO, "address-two", "two")
    # Typed once, so that Chromium completes it. No click before it: a fresh Chromium 159 took no keys without one.
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+l"}, {"action": "type", "text": url_one + "\n"},
        {"action": "wait_for_window", "title": "address-one - Chromium", "timeout": 10}])
    check("to page one by its address", (r.get("success"), r.get("code")), (True, None))
    # Part of its port: only the completion makes it an address that opens.
    prefix = url_one.removeprefix("http://")[:-3]
    completed = 0
    for i in range(3):
        mcp.call("batch", screenshot=False, actions=[{"action": "key", "text": "ctrl+l"},
                                                     {"action": "type", "text": "about:blank\n"}])
        r = mcp.call("batch", screenshot=False, actions=[{"action": "key", "text": "ctrl+l"},
                                                         {"action": "type", "text": prefix}])
        check(f"{i}: Ctrl+L and part of the address", r.get("success"), True)
        bar = [e.get("text") or e.get("value") for e in mcp.call("elements", role="entry").get("elements", [])]
        r = mcp.call("key", text="Return")
        print(f"     {i}: {prefix!r} shows {bar}: {r}")
        check(f"{i}: Return after the completed address: verified exact", (r.get("success"), r.get("verified")),
              (True, "exact"))
        completed += wait_for(lambda: find_win(mcp, title="address-one - Chromium") is not None, 10)
    check("and it went to page one", completed, 3)
    # A page that keeps Ctrl+L for itself: the text went nowhere, which was `success` with `verified: unreadable`.
    keeps = base.serve(PAGE_KEEPS)
    mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+l"}, {"action": "type", "text": keeps + "\n"},
        {"action": "wait_for_window", "title": "address-keeps - Chromium", "timeout": 10},
        {"action": "wait_for_idle"}, {"action": "left_click", "coordinate": [640, 500]}, {"action": "wait_for_idle"}])
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+l"}, {"action": "type", "text": url_one + "\n"}])
    print(f"     {r}")
    check("no address bar after Ctrl+L: refused", (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
    check("and no Return", find_win(mcp, title="address-keeps - Chromium") is not None, True)
    r = mcp.call("type", text="ls")
    r = mcp.call("key", text="Return")
    check("also with Return on its own", (r.get("success"), r.get("code")), (False, "text_unconfirmed"))
    r = mcp.call("batch", screenshot=False, actions=[
        {"action": "key", "text": "ctrl+l"}, {"action": "type", "text": "ls\n", "verify": False}])
    check("verify: false lets it through", r.get("success"), True)
    wait_for(lambda: find_win(mcp, title="address-return - Chromium") is not None, 5)
    check("and the page got Return", find_win(mcp, title="address-return - Chromium") is not None, True)
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="address-") is None, 10)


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
        {"action": "focus_element", "name": "user", "document": True},
        {"action": "type", "text": "alice", "verify": False},
        {"action": "focus_element", "role": "password text", "document": True},
        {"action": "type", "from_command": ["printf", "Sekret-8"], "expect_domain": "127.0.0.1",
         "allow_http_localhost": True, "expect_password": True}])
    check("a secret is typed", (r.get("success"), r.get("code")), (True, None))
    r = mcp.call("key", text="Return")
    check("Return after it: not skipped by the verify: false of the text before",
          (r.get("success"), r.get("verified") != "skipped"), (True, True))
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


def timings(mcp):
    """timings: "summary" gives sums by action and the slowest steps instead of one record a step (round 7: 5000 keys
    gave 5003 records, nearly 200 KB)."""
    print("== timings: a summary")
    win = r5.open_page(mcp, VERIFY_PAGE, "verify-test", "digits")
    keys = [{"action": "key", "text": "Right" if i % 2 else "Left"} for i in range(400)]
    actions = [{"action": "focus_element", "name": "free", "document": True}] + keys + [
        {"action": "wait", "duration": 0.1}, {"action": "wait", "duration": 0.02, "if": {"window": {"title": "none"}}}]
    raw = mcp.call_raw("batch", actions=actions, timings="summary")
    r = raw["structuredContent"]
    t = r.get("timings") or {}
    size = len(raw["content"][-1]["text"])
    print(f"     summary: {json.dumps(t)[:600]} ({size} bytes of text)")
    check("the batch", (r.get("success"), r.get("done"), r.get("skipped")), (True, len(actions) - 1, 1))
    check("a summary, not a list", isinstance(t, dict), True)
    if not isinstance(t, dict):
        t = {}
    by = t.get("by_action") or {}
    check("steps by action", sorted((k, v.get("count")) for k, v in by.items()),
          [("focus_element", 1), ("key", 400), ("wait", 2)])
    check("the wait took its 100 ms, the skipped one nothing", 95 <= (by.get("wait") or {}).get("ms", 0) < 1000, True)
    slowest = t.get("slowest") or []
    check("the five slowest steps, slowest first",
          (len(slowest), [s.get("ms") for s in slowest] == sorted((s.get("ms") for s in slowest), reverse=True)),
          (5, True))
    check("the wait among them", any(s.get("index") == 401 and s.get("action") == "wait" for s in slowest), True)
    check("all steps, and the wait for the apps at the end",
          (t.get("steps"), (t.get("end") or {}).get("action")), (len(actions), "sync"))
    check("they add up to no more than the call", sum(v.get("ms", 0) for v in by.values()) <= r.get("elapsed_ms", 0),
          True)
    check("small", size < 2000, True)
    r = mcp.call("batch", actions=keys[:3], timings=True)
    check("timings: true still gives each step", [x.get("index") for x in r.get("timings", [])], [0, 1, 2, None])
    r = mcp.call("batch", actions=keys[:3], timings="all")
    check("another string: invalid_params", (r.get("code"), r.get("done")), ("invalid_params", 0))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="verify-test") is None, 10)


def toc_page():
    """Like Wikipedia's article "Wrocław" (round 6's page of a long article): its table of contents beside the article
    has a link for each section, External links last, all on the screen."""
    page = r6.wiki_page()
    toc_start, toc_end = page.index("<ul><li><a href=\"#s0\">"), page.index("</ul></nav>")
    toc = "".join(f'<li><a href="#s{i}">Section {i}</a></li>' for i in range(14))
    return page[:toc_start] + "<ul>" + toc + '<li><a href="#external">External links</a></li>' + page[toc_end:]


def median_ms(mcp, action, args, times=3):
    """The median of elapsed_ms of `times` calls, and the last reply."""
    took, r = [], {}
    for _ in range(times):
        r = mcp.call(action, **args)
        took.append(r.get("elapsed_ms", 1e9))
    return sorted(took)[len(took) // 2], r


def speed(mcp):
    """Finding and clicking an element at the end of a long article (round 7 on Wikipedia's "Wrocław": click_element on
    External links 1621 ms, finding the heading 300 ms). The search went on through the whole tree up to the bounds of
    a walk (2000 nodes) after it had found the best there is; a search with a role now asks a browser for all elements
    of the role at once, so that it also knows that there is none (round 6: tree_incomplete)."""
    print("== speed: elements at the end of a long article")
    heading = dict(role="heading", name="External links")
    win = r5.open_page(mcp, r6.wiki_page(), "wiki-test", "Main page")
    time.sleep(0.5)
    for action, args in (("wait_for_element", dict(heading, timeout=5)), ("scroll_into_view", heading),
                         ("click_element", heading)):
        ms, r = median_ms(mcp, action, args)
        rect = (r.get("element") or {}).get("rect") or [0, -1, 0, 0]
        print(f"     {action} {args}: {ms} ms {r.get('success')} {r.get('code')} {rect}")
        check(f"{action} by role finds the heading on the screen", (r.get("success"), r.get("element", {}).get("role"),
                                                                   0 <= rect[1] < 800), (True, "heading", True))
        check(f"{action} by role: under 300 ms", ms < 300, True)
    ms, r = median_ms(mcp, "elements", heading)
    found = r.get("elements") or [{}]
    print(f"     elements {heading}: {ms} ms {found} truncated={r.get('truncated')} url={r.get('url')}")
    check("elements by role lists the heading, as a walk does", ([e.get("name") for e in found], r.get("truncated"),
          isinstance(found[0].get("depth"), int), (r.get("url") or "").startswith("http")),
          (["External links"], False, True, True))
    check("elements by role: under 250 ms", ms < 250, True)
    r = mcp.call("elements", role="heading")
    names = [e.get("name") for e in r.get("elements", [])]
    check("all headings of the article, the one on the screen first, none left out",
          (len(names), names[:2], r.get("truncated")), (29, ["External links", "Section 0"], False))
    r = mcp.call("elements", role="heading", max_depth=3)
    check("max_depth as a walk", (r.get("count"), r.get("truncated")), (0, False))
    ms, r = median_ms(mcp, "focus_element", dict(role="link"))
    print(f"     focus_element role=link: {ms} ms {r.get('element')}")
    check("by role alone, of thousands of links (walked): one on the screen, at once",
          (r.get("success"), 0 <= ((r.get("element") or {}).get("rect") or [0, -1])[1] < 800, ms < 300),
          (True, True, True))
    r = mcp.call("click_element", role="link", name="External site 3")
    check("a role with more elements than are asked for at once (links): walked, found", (r.get("success"),
          (r.get("element") or {}).get("name")), (True, "External site 3"))
    # That there is none is known.
    t0 = time.monotonic()
    r = mcp.call("wait_for_element", role="heading", name="No such heading", absent=True, timeout=3)
    check("absent by role: at once, the whole page searched", (r.get("success"), r.get("absent"),
                                                               time.monotonic() - t0 < 1.5), (True, True, True))
    r = mcp.call("batch", compact=False, screenshot=False, actions=[
        {"action": "key", "text": "shift", "if": {"element": {"role": "heading", "name": "No such heading"}}},
        {"action": "key", "text": "shift", "if": {"absent": {"role": "heading", "name": "No such heading"}}},
        {"action": "key", "text": "shift", "if": {"absent": {"role": "heading", "name": "External links"}}}])
    check("if element and if absent by role: false and true, not tree_incomplete",
          [(x.get("skipped"), x.get("if"), x.get("reason")) for x in r.get("results", [])],
          [(True, False, "condition_false"), (None, None, None), (True, False, "condition_false")])
    r = mcp.call("wait_for_element", role="heading", name="No such heading", timeout=0.5)
    check("wait_for_element by role: a timeout that knows", (r.get("code"), r.get("tree_incomplete")), ("timeout", None))
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="wiki-test") is None, 10)

    # As on Wikipedia, a link of the table of contents beside the article is named so too: the best there is.
    win = r5.open_page(mcp, toc_page(), "wiki-test", "Main page")
    time.sleep(0.5)
    ms, r = median_ms(mcp, "click_element", dict(name="External links"))
    print(f"     click_element by name: {ms} ms {r.get('element')}")
    check("click_element by name alone takes the link on the screen", ((r.get("element") or {}).get("role"),
                                                                       (r.get("element") or {}).get("name")),
          ("link", "External links"))
    check("and ends its search there: under 600 ms", ms < 600, True)
    mcp.call("i3_command", command=f"[con_id={win}] kill")
    wait_for(lambda: find_win(mcp, contains="wiki-test") is None, 10)


def main():
    mcp = Mcp()
    try:
        started = mcp.call("session_start", name=SESSION)
        check("session starts", started.get("success"), True)
        if not started.get("success"):
            return
        for name, section in [("verify", verify), ("address", address), ("settled", settled), ("timings", timings),
                              ("speed", speed)]:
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
