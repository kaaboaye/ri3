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


FORM_PAGE = """<!doctype html><meta charset=utf-8><title>form-test</title>
<body style="margin:0;font:16px sans-serif;background:#fff">
<canvas id="bits" width="320" height="20" style="display:block"></canvas>
<div id="status" role="status" aria-label="counter">0</div>
<div style="display:flex;gap:20px;margin:20px 0 0 20px">
<div style="width:420px;display:flex;flex-direction:column;gap:12px;align-items:flex-start">
<label>Dropdown (select)<select id="fruit"><option>Apple</option><option>Banana</option><option>Cherry</option></select></label>
<label><input type="checkbox" id="agree"> Agree</label>
<button id="later" disabled>Later</button>
<button id="go" style="width:200px;height:60px;background:#00ff00;border:0;color:#00ff00">Go</button>
<div id="spinner" role="progressbar" aria-label="Loading">loading</div>
</div>
<textarea id="area" aria-label="editor" spellcheck="false" style="width:600px;height:200px;font:14px monospace"></textarea>
</div>
<div style="height:3000px"></div>
<button id="far">Far away</button>
<script>
const bits = document.getElementById('bits'), ctx = bits.getContext('2d');
const area = document.getElementById('area');
let shown = 0;
function drawBits(n) { shown = n; for (let i = 0; i < 16; i++) { ctx.fillStyle = ((n >> i) & 1) ? '#00ffff' : '#ff00ff'; ctx.fillRect(i * 20, 0, 20, 20); } }
// Chromium empties the canvas of a page it hid for a moment (agent_mcp5.py, PACE_PAGE): draw it again.
bits.addEventListener('contextrestored', () => drawBits(shown));
drawBits(0);
let keys = 0, heavy = 0;
document.getElementById('fruit').addEventListener('change', (e) => { document.title = 'fruit:' + e.target.value; });
document.getElementById('go').addEventListener('click', () => { document.title = 'clicked'; });
document.getElementById('far').addEventListener('click', () => { document.title = 'far clicked'; });
area.addEventListener('input', () => drawBits(area.value.length));
// Letters on the page (not in the text area): x changes things a moment later, h makes keys take 1.5 ms each, r
// counts keys from 0 again. (Function keys are the browser's: F6 moves the focus, F7 asks about caret browsing.)
document.addEventListener('keydown', (e) => {
  if (e.target === area) {
    return;
  } else if (e.key === 'x') {
    setTimeout(() => {
      document.getElementById('later').disabled = false;
      document.getElementById('agree').checked = true;
      document.getElementById('spinner').remove();
    }, 300);
  } else if (e.key === 'h' || e.key === 'r') {
    heavy = e.key === 'h' ? 1.5 : heavy; keys = 0; drawBits(0); document.getElementById('status').textContent = 'K0';
  } else if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
    keys++; drawBits(keys); document.getElementById('status').textContent = 'K' + keys;
    const t = performance.now(); while (performance.now() - t < heavy) {}
  }
});
</script></body>"""


def decode_bits(raw):
    """The number the page draws as 16 cyan (1) and magenta (0) squares at its top left, as the picture shows it."""
    img = next((c for c in raw.get("content", []) if c.get("type") == "image"), None)
    if not img:
        return None
    im = Image.open(io.BytesIO(base64.b64decode(img["data"]))).convert("RGB")
    strip = None
    for y in range(0, min(im.height, 300)):
        r, g, b = im.getpixel((12, y))
        if (r < 40 and g > 200 and b > 200) or (r > 200 and g < 40 and b > 200):
            strip = y + 8
            break
    if strip is None:
        return None
    x0 = next((x for x in range(0, 100) if (lambda p: (p[0] < 40 and p[1] > 200 and p[2] > 200) or (p[0] > 200 and p[1] < 40 and p[2] > 200))(im.getpixel((x, strip)))), 0)
    value = 0
    for i in range(16):
        r, g, b = im.getpixel((x0 + i * 20 + 10, strip))
        if r < 80 and g > 180 and b > 180:
            value |= 1 << i
    return value


def picture(raw):
    img = next((c for c in raw.get("content", []) if c.get("type") == "image"), None)
    return Image.open(io.BytesIO(base64.b64decode(img["data"]))).convert("RGB") if img else None


def title_of(mcp, wid):
    return next((w.get("title") for w in windows(mcp) if w["id"] == wid), None)


CHROMIUM = "chromium --no-sandbox --test-type --no-first-run --force-renderer-accessibility"


def chromium_profile(mcp):
    """The session's Chromium profile: ri3 gives each agent session its own (CHROME_CONFIG_HOME)."""
    if getattr(mcp, "chromium_profile", None) is None:
        home = mcp.call("launch", command='echo "$CHROME_CONFIG_HOME"').get("output", "").strip()
        assert home, "the session gives Chromium no CHROME_CONFIG_HOME"
        mcp.chromium_profile = os.path.join(home, "chromium")
    return mcp.chromium_profile


def chromium_running(profile):
    """Whether the Chromium that holds the profile (its SingletonLock says "host-pid") still runs, told as Chromium
    tells it: by the program of that process (none once it has ended)."""
    try:
        pid = int(os.readlink(os.path.join(profile, "SingletonLock")).rsplit("-", 1)[1])
        return os.path.basename(os.readlink(f"/proc/{pid}/exe")).removesuffix(" (deleted)") == "chromium"
    except (OSError, ValueError, IndexError):
        return False


def launch_chromium(mcp, args):
    """Opens `args` in the session's Chromium, in a new window of the one running if it has a window. If it has none,
    the last one may still be closing: it would take the page and drop it, or say it is shutting down, and the new one
    gives up (`SingletonLock: File exists`). So that one has to have ended first."""
    if not any(w.get("app_id") == "chromium" for w in windows(mcp)):
        profile = chromium_profile(mcp)
        if chromium_running(profile):
            t0 = time.monotonic()
            ended = wait_for(lambda: not chromium_running(profile), 15)
            print(f"     the Chromium before was still closing: {(time.monotonic() - t0) * 1000:.0f} ms")
            check("the Chromium before has ended", ended, True)
    mcp.call("launch", command=f"{CHROMIUM} {args}")


def open_form(mcp):
    url = serve(FORM_PAGE)
    launch_chromium(mcp, url)
    check("Chromium opens the form", wait_for(lambda: find_win(mcp, contains="form-test") is not None, 30), True)
    win = find_win(mcp, contains="form-test")
    mcp.call("i3_command", command=f"[con_id={win['id']}] focus")
    check("the form is in the accessibility tree",
          mcp.call("wait_for_element", role="button", name="Go", timeout=15).get("success"), True)
    return win["id"]


def coordinates(mcp, chromium):
    """Page elements are where the picture shows them, also when the session is drawn at a scale."""
    print("== coordinates: Chromium page elements in screenshot pixels")
    go = next((e for e in mcp.call("elements", role="button", name="Go").get("elements", []) if e["name"] == "Go"), None)
    check("the Go button is listed", go is not None, True)
    if not go:
        return
    x, y, w, h = go["rect"]
    print(f"     Go rect {go['rect']}")
    check("its size is the page's 200x60", (abs(w - 200) <= 3, abs(h - 60) <= 3), (True, True))
    center = [x + w // 2, y + h // 2]
    shot = picture(mcp.call_raw("screenshot", settle="input"))
    px = shot.getpixel(tuple(center)) if shot else None
    check("the picture shows the button at its middle", bool(px) and px[0] < 60 and px[1] > 200 and px[2] < 60, True)
    r = mcp.call("left_click", coordinate=center)
    check("clicking its middle works", r.get("success"), True)
    check("the page got the click", wait_for(lambda: title_of(mcp, chromium) == "clicked - Chromium", 5), True)


def choices(mcp, chromium):
    """<select>: its value, select_option, wait_for_state, wait_for_element absent, scroll_into_view, document."""
    print("== choices: select value and select_option, states, absent, scroll_into_view, document")
    r = mcp.call("wait_for_value", name="Dropdown (select)", equals="Apple", timeout=5)
    check("wait_for_value by name reads the <select>, not its label",
          (r.get("success"), (r.get("element") or {}).get("role")), (True, "combo box"))
    combo = next((e for e in mcp.call("elements", role="combo box").get("elements", [])), None)
    if combo:
        r = mcp.call("wait_for_value", id=combo["id"], equals="Apple", timeout=5)
        check("wait_for_value by id of the <select>", (r.get("success"), r.get("value")), (True, "Apple"))
    r = mcp.call("select_option", name="Dropdown (select)", option="cherry")
    check("select_option chooses Cherry", (r.get("success"), r.get("option")), (True, "Cherry"))
    check("the page saw the change", wait_for(lambda: title_of(mcp, chromium) == "fruit:Cherry - Chromium", 5), True)
    r = mcp.call("batch", actions=[
        {"action": "select_option", "role": "combo box", "name": "Dropdown", "option_index": 1},
        {"action": "wait_for_value", "role": "combo box", "name": "Dropdown", "equals": "Banana", "timeout": 5},
    ])
    check("select_option by index in a batch, then wait_for_value", r.get("success"), True)
    r = mcp.call("select_option", name="Dropdown (select)", option="Durian")
    check("select_option of a missing option: not_found with the options",
          (r.get("code"), "Apple" in (r.get("error") or "")), ("not_found", True))

    r = mcp.call("wait_for_state", role="check box", name="Agree", state="checked", value=False, timeout=1)
    check("wait_for_state: not checked yet", r.get("success"), True)
    r = mcp.call("batch", actions=[
        {"action": "left_click", "coordinate": [1100, 700]},
        {"action": "key", "text": "x"},
        {"action": "wait_for_state", "role": "button", "name": "Later", "state": "enabled", "timeout": 5},
        {"action": "wait_for_state", "role": "check box", "name": "Agree", "state": "checked", "timeout": 5},
        {"action": "wait_for_element", "role": "progress bar", "name": "Loading", "absent": True, "timeout": 5},
    ])
    check("wait_for_state enabled and checked, wait_for_element absent", (r.get("success"), r.get("code")), (True, None))
    states = [x for x in r.get("results", []) if x.get("action") == "wait_for_state"]
    check("their waits are in the compact results", [x.get("state") for x in states], ["enabled", "checked"])
    check("the click and key are not", [x.get("action") for x in r.get("results", [])],
          ["wait_for_state", "wait_for_state", "wait_for_element"])
    r = mcp.call("wait_for_element", role="button", name="Go", absent=True, timeout=0.3)
    check("absent: an element that stays fails with timeout", (r.get("success"), r.get("code")), (False, "timeout"))
    r = mcp.call("wait_for_state", role="button", name="Go", state="focused", timeout=0.2)
    check("wait_for_state that never comes: timeout with the states", (r.get("code"), "states" in (r.get("error") or "")),
          ("timeout", True))

    far = next((e for e in mcp.call("elements", role="button", name="Far away").get("elements", [])), None)
    check("the button below the page is off the screen", bool(far) and (far.get("rect") or [0, 9999])[1] > 800, True)
    r = mcp.call("scroll_into_view", role="button", name="Far away")
    rect = (r.get("element") or {}).get("rect") or [0, 0, 0, 0]
    check("scroll_into_view brings it on the screen", (r.get("success"), 0 <= rect[1] + rect[3] // 2 < 800), (True, True))
    mcp.call("left_click", coordinate=[rect[0] + rect[2] // 2, rect[1] + rect[3] // 2])
    check("and it is where it says", wait_for(lambda: title_of(mcp, chromium) == "far clicked - Chromium", 5), True)
    mcp.call("key", text="ctrl+Home")

    page = mcp.call("elements", document=True, role="button")
    names = [e["name"] for e in page.get("elements", [])]
    check("elements document: the page's buttons only", ("Go" in names, "Reload" in names), (True, False))
    all_names = [e["name"] for e in mcp.call("elements", role="button").get("elements", [])]
    check("elements without document: also the browser's", "Reload" in all_names, True)

    form_out = os.path.join(WORK, "form")
    mcp.call("launch", command=f"python3 /src/tests/e2e/form_gtk.py gtk-form {form_out}")
    check("GTK form opens", wait_for(lambda: find_win(mcp, title="gtk-form") is not None), True)
    mcp.call("i3_command", command='[title="^gtk-form$"] focus')
    r = mcp.call("select_option", role="combo box", option="Banana")
    check("select_option in a GTK combo box", (r.get("success"), r.get("option")), (True, "Banana"))
    check("GTK took it", wait_for(lambda: (read(form_out) or "").startswith("Banana"), 5), True)
    r = mcp.call("wait_for_value", role="combo box", equals="Banana", timeout=5)
    check("wait_for_value reads the GTK combo box", r.get("success"), True)
    mcp.call("i3_command", command='[title="^gtk-form$"] kill')
    mcp.call("i3_command", command=f"[con_id={chromium}] focus")


def typing(mcp, chromium):
    """Text that replaces a selection is confirmed; many keys into a browser never claim settled: true too early."""
    print("== typing: selection replaced, key bursts into a busy page")
    mcp.call("batch", actions=[
        {"action": "focus_element", "role": "entry", "name": "editor"},
        {"action": "key", "text": "ctrl+a"},
        {"action": "type", "text": "a" * 2000},
        {"action": "wait_for_value", "role": "entry", "name": "editor", "length": 2000, "timeout": 10},
    ])
    t0 = time.monotonic()
    raw = mcp.call_raw("batch", actions=[{"action": "key", "text": "ctrl+a"}, {"action": "type", "text": "b" * 1000}],
                       screenshot=True, settle="input")
    took = (time.monotonic() - t0) * 1000
    r = raw["structuredContent"]
    shown = decode_bits(raw)
    print(f"     1000 over a selection of 2000: {took:.0f} ms settled={r.get('settled')} reason={r.get('settle_reason')} shown={shown}")
    check("1000 characters over a selection of 2000: settled, showing 1000, under 1.2 s",
          (r.get("settled"), shown, took < 1200), (True, 1000, True))
    raw = mcp.call_raw("batch", actions=[
        {"action": "key", "text": "shift+Left", "repeat": 10}, {"action": "type", "text": "0123456789"},
    ], screenshot=True, settle="input")
    r = raw["structuredContent"]
    check("10 characters over a selection of 10: settled, showing 1000",
          (r.get("settled"), decode_bits(raw)), (True, 1000))

    # Keys go to the page body: a busy page (1.5 ms a key) draws nothing while its renderer works through them.
    mcp.call("left_click", coordinate=[1100, 700])
    for n, mode in [(10, "input"), (1000, "input"), (1000, "reaction")]:
        mcp.call("batch", actions=[{"action": "key", "text": "h"},
                                   {"action": "wait_for_value", "role": "status", "equals": "K0", "timeout": 5}])
        raw = mcp.call_raw("batch", actions=[{"action": "key", "text": "Right" if i % 2 else "Left"} for i in range(n)],
                           screenshot=True, settle=mode)
        r = raw["structuredContent"]
        shown = decode_bits(raw)
        print(f"     {n} keys {mode}: settled={r.get('settled')} reason={r.get('settle_reason')} waited={r.get('waited_ms')} shown={shown}")
        check(f"{n} keys into a busy page ({mode}): settled only if the picture shows {n}",
              (not r.get("settled")) or shown == n, True)
        if n > 16:
            check(f"{n} keys ({mode}): renderer_unconfirmed", (r.get("settled"), r.get("settle_reason")),
                  (False, "renderer_unconfirmed"))
        else:
            check(f"{n} keys ({mode}): settled", r.get("settled"), True)
        check(f"{n} keys: the page got them all",
              mcp.call("wait_for_value", role="status", equals=f"K{n}", timeout=20).get("success"), True)


def batches(mcp, chromium):
    """Compact results by default, optional steps."""
    print("== batches: compact by default, optional steps")
    r = mcp.call("batch", actions=[
        {"action": "key", "text": "r"},
        {"action": "wait_for_value", "role": "status", "equals": "K0", "timeout": 5},
        {"action": "expect_focus", "window_id": chromium},
        {"action": "i3_command", "command": "nop"},
    ])
    check("compact by default: only the wait's result",
          (r.get("success"), r.get("compact"), r.get("done"), [x.get("action") for x in r.get("results", [])]),
          (True, True, 4, ["wait_for_value"]))
    r = mcp.call("batch", compact=False, actions=[{"action": "key", "text": "r"}, {"action": "i3_command", "command": "nop"}])
    check("compact: false lists every step", (r.get("success"), len(r.get("results", []))), (True, 2))
    r = mcp.call("batch", actions=[
        {"action": "click_element", "role": "button", "name": "Accept cookies", "optional": True},
        {"action": "wait_for_element", "role": "dialog", "name": "Cookies", "timeout": 0.2, "optional": True},
        {"action": "key", "text": "r"},
    ])
    check("optional steps that find nothing are skipped",
          (r.get("success"), r.get("done"), r.get("skipped"), [x.get("skipped") for x in r.get("results", [])]),
          (True, 1, 2, [True, True]))
    r = mcp.call("batch", actions=[
        {"action": "click_element", "role": "button", "name": "Accept cookies"},
        {"action": "key", "text": "r"},
    ])
    check("the same step without optional stops the batch", (r.get("success"), r.get("code"), r.get("failed_at")),
          (False, "not_found", 0))
    r = mcp.call("batch", actions=[{"action": "key", "text": "r", "optional": "yes"}])
    check("optional must be a boolean", r.get("code"), "invalid_params")


def chromium_sections(mcp):
    if not any(wanted(s) for s in ("coordinates", "choices", "typing", "batches")):
        return
    chromium = open_form(mcp)
    for name, section in [("coordinates", coordinates), ("choices", choices), ("typing", typing), ("batches", batches)]:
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
        if wanted("dialogs"):
            dialogs(mcp)
        chromium_sections(mcp)
        mcp.call("session_stop", name=SESSION)
    finally:
        mcp.close()
        shutil.rmtree(WORK, ignore_errors=True)
        print(f"== {fails} failures")
        sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
