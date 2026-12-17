#!/usr/bin/env python3
"""Types into a page in Chromium with ri3-agent and checks what the page got, and from which keys (agent-typing.sh)."""

import http.server
import json
import os
import re
import shutil
import subprocess
import tempfile
import threading
import time

AGENT = ["/src/target/debug/ri3-agent", "--session", "agent-typing"]
# Everything on a keyboard that types something, and Shift.
TYPING_KEYS = re.compile(
    r"^(Key[A-Z]|Digit\d|Minus|Equal|BracketLeft|BracketRight|Semicolon|Quote|Backquote|Backslash|IntlBackslash|Comma"
    r"|Period|Slash|Space|ShiftLeft)$")
PAGE = """<!doctype html><meta charset=utf-8><title>loading</title><body style="margin:0">
<textarea id=text autofocus spellcheck=false style="width:100%;height:600px"></textarea><script>
const text = document.getElementById('text'), codes = {}
let timer
const report = () => { timer = 0; fetch('/', { method: 'POST', body: JSON.stringify({ value: text.value, codes }) }) }
const changed = () => { timer ||= setTimeout(report, 50) }
text.oninput = changed
text.onkeydown = e => {
    codes[e.code] = (codes[e.code] || 0) + 1
    if (e.key == 'Tab') { e.preventDefault(); text.setRangeText('\\t', text.selectionStart, text.selectionEnd, 'end') }
    changed()
}
onload = () => requestAnimationFrame(() => setTimeout(() => { text.focus(); report() }, 300))
</script>"""

keys_only = False
state = {"value": None, "codes": {}, "changed": 0.0, "deleted": None}
fails = 0


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(PAGE.encode())

    def do_POST(self):
        state.update(json.loads(self.rfile.read(int(self.headers["Content-Length"]))), changed=time.monotonic())
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}")
        return
    fails += 1
    at = next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), min(len(got), len(want)))
    print(f"FAIL {description}: {len(got)} characters, want {len(want)}; from {at} on"
          f" got {got[at:at + 40]!r}, want {want[at:at + 40]!r}")


def wait_for(condition, seconds):
    end = time.monotonic() + seconds
    while not condition() and time.monotonic() < end:
        time.sleep(0.05)


def types(description, text, allowed=(), known=None):
    """Types `text` into the empty field. `known` is what arrives instead."""
    for key in "ctrl+a", "Delete":
        subprocess.run([*AGENT, "key", key], stdout=subprocess.DEVNULL)
    wait_for(lambda: not state["value"] and state["codes"].get("Delete") != state["deleted"], 5)
    state["deleted"], codes = state["codes"].get("Delete"), dict(state["codes"])
    reply = subprocess.run([*AGENT, "type", "--stdin"], input=text.encode(), capture_output=True)
    state["changed"] = time.monotonic()
    if reply.returncode != 0:
        check(description, (reply.stdout + reply.stderr).decode(), "")
        return
    text = known or text
    while state["value"] != text and time.monotonic() - state["changed"] < 20:
        time.sleep(0.02)
    check(description, state["value"], text)
    used = [code for code, n in state["codes"].items() if n > codes.get(code, 0)]
    wrong = sorted(code for code in used if not TYPING_KEYS.match(code) and code not in allowed)
    check(f"  only keys that type ({len(text)} characters)", " ".join(wrong), "")
    if keys_only:
        check("  and they did", bool(used), True)


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
profile = tempfile.mkdtemp(prefix="ri3-typing.", dir="/dev/shm")
log = open("/src/target/e2e/agent-typing-chromium.log", "w")
def browse(*flags):
    """Opens the page in Chromium and clicks into the text field."""
    state.update(value=None, codes={}, deleted=None)
    browser = subprocess.Popen(["chromium", "--no-sandbox", "--test-type", "--no-first-run", f"--user-data-dir={profile}",
                                *flags, f"http://127.0.0.1:{server.server_port}/"], stdout=log, stderr=log)
    wait_for(lambda: state["value"] is not None, 30)
    check(f"the page opens {' '.join(flags)}", str(state["value"]), "")
    subprocess.run([*AGENT, "left_click", "600", "400"], stdout=subprocess.DEVNULL)
    return browser


def close(browser):
    browser.terminate()
    browser.wait()


characters = [chr(c) for c in [*range(0xa1, 0xad), *range(0xae, 0x180), *range(0x391, 0x3a2), *range(0x3b1, 0x3ca),
                               *range(0x410, 0x450), *range(0x3042, 0x3097), *range(0x4e00, 0x4e80)]]
mixed = "Zażółć gęślą jaźń 🦊👍🏽 日本語テキスト, Привет! „cudzysłów” – 10 €/h; path=/tmp/x?a=1&b=[2] "

# Chromium as an app without text-input (it would ask for version 1, which ri3 does not have): everything is typed with
# keys.
browser = browse("--enable-wayland-ime", "--wayland-text-input-version=1")
keys_only = True
types("Polish", "łódź żółw, zażółć gęślą jaźń")
types("every character of the keyboard", "".join(map(chr, range(0x20, 0x7f))))
types(f"{len(characters)} different characters", "".join(characters) + "„”–—…€‰™")
types("and in another order", "".join(sorted(characters, key=lambda c: ord(c) * 7919 % 1009)))
types("the order of many characters", "A" + "".join(chr(0x4e00 + i) for i in range(199)) + "BABA")
types("59 characters, one of them foreign", "ąabcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ123456")
types("newlines and tabs", "jeden\tdwa\n\ttrzy\nłąka\n\n", ("Enter", "Tab"))
# Chromium cuts characters beyond U+FFFF to 16 bits when they come as keys. That must not disturb what comes after.
types("around an emoji", "lis 🦊!", known="lis \uf98a!")
types("a long text", "Pchnąć w tę łódź jeża lub ośm skrzyń fig. ZAŻÓŁĆ GĘŚLĄ JAŹŃ! 0123456789 (ok?) " * 120)
types("a long text in the layout", "The quick brown fox jumps over the lazy dog. 0123456789 {}[]()! " * 120)
close(browser)

# Chromium as it is, with text-input: the text goes in as a whole, emoji included; line ends and tabs are keys.
browser = browse()
keys_only = False
types("with text-input: emoji", "lis 🦊! 👍🏽 🇵🇱 family: 👨‍👩‍👧")
types("Polish", "łódź żółw, zażółć gęślą jaźń")
types("every character of the keyboard", "".join(map(chr, range(0x20, 0x7f))))
types(f"{len(characters)} different characters", "".join(characters))
types("newlines and tabs", "jeden\tdwa 🦊\n\ttrzy\nłąka\n\n", ("Enter", "Tab"))
types("a long mixed text", (mixed + "\n") * 40, ("Enter",))
close(browser)

# A terminal (with text-input) takes everything.
typed = f"{profile}/typed.txt"
terminal = subprocess.Popen(["foot", "-T", "typing", "sh", "-c", f"cat >{typed}"])
wait_for(lambda: b"typing" in subprocess.run([*AGENT, "windows"], capture_output=True).stdout, 10)
time.sleep(0.5)
text = "".join(mixed + "A" + "".join(map(chr, range(0x4e00 + n, 0x4e00 + n + 70))) + "BABA\n" for n in range(0, 700, 70))
subprocess.run([*AGENT, "type", "--stdin"], input=text.encode(), stdout=subprocess.DEVNULL)
got = lambda: open(typed, encoding="utf-8", errors="replace").read() if os.path.exists(typed) else ""
wait_for(lambda: len(got()) >= len(text), 10)
check(f"a mixed text in a terminal ({len(text)} characters)", got(), text)
terminal.terminate()
shutil.rmtree(profile, ignore_errors=True)
print(f"== {fails} failures")
