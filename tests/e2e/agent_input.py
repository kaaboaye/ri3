#!/usr/bin/env python3
"""The agent's input goes at the pace of the apps (agent-input.sh).

- A batch of 1000 keys leaves a GTK editor alive, and it gets every key.
- A window that goes away in a batch (its app crashes) stops it with window_gone, with and without a picture, and
  names the window: also where the app ends in the same turn of ri3 as the next key is read, and where the app
  closes its window and goes on.
- Return right after typing a name into GTK's file dialog saves the file.
- Text beyond U+FFFF typed right after a click arrives intact, in Chromium (whose renderer enables the field a moment
  later) and in GTK.
- settle "input" gives the picture after what the app drew at once; wait_for_idle waits for a window that stops drawing.
"""

import http.server
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

AGENT = ["/src/target/debug/ri3-agent", "--session", "agent-input"]
E2E = "/src/target/e2e"
WORK = tempfile.mkdtemp(prefix="ri3-agent-input.", dir="/tmp")
fails = 0


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}: {got}")
    else:
        fails += 1
        print(f"FAIL {description}: got {got!r}, want {want!r}")


def agent(*args, stdin=None):
    reply = subprocess.run([*AGENT, *args], input=stdin, capture_output=True, text=True)
    try:
        return json.loads(reply.stdout)
    except json.JSONDecodeError:
        return {"success": False, "error": reply.stdout + reply.stderr}


def batch(actions, *options, **extra):
    return agent("batch", *options, stdin=json.dumps({"actions": actions, **extra}))


def titles():
    return [w["title"] for w in agent("windows").get("windows", [])]


def wait_for(condition, seconds=10):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if condition():
            return True
        time.sleep(0.05)
    return condition()


def gtk_app(name, code):
    path = os.path.join(WORK, name + ".py")
    with open(path, "w") as f:
        f.write("import gi, os, sys\ngi.require_version('Gdk', '3.0')\ngi.require_version('Gtk', '3.0')\n"
                "from gi.repository import Gdk, GLib, Gtk\n" + code)
    return path


def launch(command, title):
    agent("launch", command)
    if not wait_for(lambda: title in titles()):
        check(f"{title} opens", titles(), [title])
    agent("i3_command", f'[title="^{title}$"] focus')


def close(title):
    agent("i3_command", f'[title="^{title}$"] kill')
    wait_for(lambda: title not in titles(), 5)


def keys(n):
    return [{"action": "key", "text": "Right" if i % 2 == 0 else "Left"} for i in range(n)]


# An editor that counts the keys it gets and says how many on F5, and closes its window on F2 (the app goes on). With a
# number, it crashes on that key.
EDITOR = gtk_app("editor", r"""
title = sys.argv[1]
crash = int(sys.argv[2]) if len(sys.argv) > 2 else 0
win = Gtk.Window(title=title)
view = Gtk.TextView()
view.set_wrap_mode(Gtk.WrapMode.WORD)
view.get_buffer().set_text(("The quick brown fox jumps over the lazy dog. " * 40 + "\n") * 200)
scroll = Gtk.ScrolledWindow()
scroll.add(view)
win.add(scroll)
count = 0
def pressed(_, event):
    global count
    if event.keyval == Gdk.KEY_F5:
        win.set_title(f"{title}: {count} keys")
        return True
    if event.keyval == Gdk.KEY_F2:
        win.hide()
        return True
    count += 1
    if count == crash:
        os._exit(1)
    return False
# The window sees every key first, whichever of its widgets has the focus.
win.connect("key-press-event", pressed)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")

print("== a big batch at the pace of the app")
launch(f"python3 {EDITOR} editor", "editor")
started = time.monotonic()
reply = batch(keys(1000))
took = time.monotonic() - started
check("1000 keys to a GTK editor", (reply.get("success"), reply.get("done"), reply.get("code")), (True, 1000, None))
print(f"     they took {took * 1000:.0f} ms", file=sys.stderr)
check("it is still there", "editor" in titles(), True)
agent("key", "F5")
check("and got every key", wait_for(lambda: "editor: 1000 keys" in titles(), 5), True)
close("editor: 1000 keys")

print("== a window that goes away")
launch(f"python3 {EDITOR} fragile 50", "fragile")
reply = batch(keys(300), "-o", f"{E2E}/agent-input-gone.png", screenshot=True)
check("a batch stops where the window went away", (reply.get("success"), reply.get("code")), (False, "window_gone"))
if reply.get("code") != "window_gone":
    print(f"     {({k: v for k, v in reply.items() if k != 'results'})} windows: {titles()}")
check("  after the key that crashed it", 50 <= (reply.get("failed_at") or 0) < 300, True)
check("  with a picture of what is left", "file" in reply, True)
check("  and says which window", "fragile" in (reply.get("error") or ""), True)
if "fragile" not in (reply.get("error") or ""):
    print(f"     error: {reply.get('error')!r} windows: {titles()}")
check("the next batch goes on", batch(keys(2)).get("success"), True)
launch(f"python3 {EDITOR} fragile 30", "fragile")
reply = batch(keys(300))
check("without a picture too", (reply.get("success"), reply.get("code")), (False, "window_gone"))
check("  after the key that crashed it", 30 <= (reply.get("failed_at") or 0) < 300, True)


def ri3_pid():
    """The ri3 this scenario runs in: the first ri3 among the parents of this script."""
    pid = os.getpid()
    while pid > 1:
        with open(f"/proc/{pid}/stat") as f:
            stat = f.read()
        if stat[stat.index("(") + 1:stat.rindex(")")] == "ri3":
            return pid
        pid = int(stat[stat.rindex(")") + 2:].split()[1])
    sys.exit("no ri3 among the parents")


# In full runs the app's end and the agent's next key now and then came in the same turn of ri3's event loop, the end
# first: the key found the window gone before ri3 had noted how it went, and the batch failed without naming it. Here
# that order is forced: ri3 is stopped while the app is killed and the agent sends its next key.
print("== an app that ends right before the next key, in the same turn of ri3")
launch(f"python3 {EDITOR} doomed", "doomed")
app = next(w["pid"] for w in agent("windows")["windows"] if w["title"] == "doomed")
ri3 = ri3_pid()
pending = subprocess.Popen([*AGENT, "batch"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
pending.stdin.write(json.dumps({"actions": [{"action": "key", "text": "Right"}, {"action": "wait", "duration": 0.6},
                                            {"action": "key", "text": "Left"}]}))
pending.stdin.close()
time.sleep(0.3)  # the first key is long done: the batch waits
os.kill(ri3, signal.SIGSTOP)
try:
    os.kill(app, signal.SIGKILL)
    time.sleep(0.7)  # the second key is in ri3's socket
finally:
    os.kill(ri3, signal.SIGCONT)
reply = json.loads(pending.stdout.read())
pending.wait()
check("the batch stops at the next key", (reply.get("success"), reply.get("code"), reply.get("failed_at")),
      (False, "window_gone", 2))
check("  and says which window, and that its app went away",
      ("doomed" in (reply.get("error") or ""), "with its app" in (reply.get("error") or "")), (True, True))
if "with its app" not in (reply.get("error") or ""):
    print(f"     error: {reply.get('error')!r}")

# A window its app closes, while the app goes on: the batch stops at the next key, and names the window.
launch(f"python3 {EDITOR} closing", "closing")
app = next(w["pid"] for w in agent("windows")["windows"] if w["title"] == "closing")
reply = batch([{"action": "key", "text": "Right"}, {"action": "key", "text": "F2"}, {"action": "wait", "duration": 1},
               {"action": "key", "text": "Left"}])
check("a window its app closed stops the batch", (reply.get("success"), reply.get("code")), (False, "window_gone"))
check("  and says which window", "closing" in (reply.get("error") or ""), True)
if "closing" not in (reply.get("error") or ""):
    print(f"     error: {reply.get('error')!r}")
os.kill(app, signal.SIGTERM)

# A window a secret was typed into has a placeholder as its title in the tree: the note of its going names it so too,
# not by the title it had when the agent first gave it input.
print("== a window with a secret that goes away with its app")
launch(f"python3 {EDITOR} guarded 6", "guarded")
app_id = next(w["app_id"] for w in agent("windows")["windows"] if w["title"] == "guarded")
check("it gets input before", batch(keys(1)).get("success"), True)
typed = agent("type", "--command", "--expect-app-id", app_id, "printf", "abc")
check("a secret typed into it", (typed.get("success"), typed.get("code")), (True, None))
check("hides its title", [w["title"] for w in agent("windows")["windows"] if w["app_id"] == app_id], [None])
reply = batch(keys(10))
error = reply.get("error") or ""
check("a batch stops where it went away", (reply.get("success"), reply.get("code")), (False, "window_gone"))
check("  and names it as the tree does", ("hidden: a secret was typed" in error, "with its app" in error, "guarded" in error),
      (True, True, False))
if "hidden: a secret was typed" not in error:
    print(f"     error: {error!r}")
agent("unlock_screenshots")

print("== submitting in a file dialog")
docs = os.path.join(WORK, "docs")
os.makedirs(docs)
for name in ["out-old.txt", *(f"file{i:02d}.txt" for i in range(20))]:
    open(os.path.join(docs, name), "w").close()
SAVER = gtk_app("saver", r"""
win = Gtk.Window(title="saver")
win.add(Gtk.TextView())
def save():
    dialog = Gtk.FileChooserDialog(title="Save As", parent=win, action=Gtk.FileChooserAction.SAVE)
    dialog.add_buttons("_Cancel", Gtk.ResponseType.CANCEL, "_Save", Gtk.ResponseType.ACCEPT)
    dialog.set_default_response(Gtk.ResponseType.ACCEPT)
    dialog.set_current_folder(sys.argv[1])
    if dialog.run() == Gtk.ResponseType.ACCEPT:
        open(dialog.get_filename(), "w").close()
    dialog.destroy()
def key(_, event):
    if event.keyval == Gdk.KEY_s and event.state & Gdk.ModifierType.CONTROL_MASK:
        save()
        return True
    return False
win.connect("key-press-event", key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
launch(f"python3 {SAVER} {docs}", "saver")
open_dialog = [{"action": "key", "text": "ctrl+s"}, {"action": "wait_for_window", "title": "Save As", "focused": True}]
submits = {
    "a line end in type": [{"action": "type", "text": "out1.txt\n"}],
    "Return after type": [{"action": "type", "text": "out2.txt"}, {"action": "key", "text": "Return"}],
    "wait_for_idle before Return": [{"action": "type", "text": "out3.txt"}, {"action": "wait_for_idle"},
                                    {"action": "key", "text": "Return"}],
}
for n, (how, actions) in enumerate(submits.items(), 1):
    started = time.monotonic()
    reply = batch(open_dialog + actions)
    took = time.monotonic() - started
    saved = wait_for(lambda: os.path.exists(os.path.join(docs, f"out{n}.txt")), 2)
    check(f"{how} saves", (reply.get("success"), saved), (True, True))
    print(f"     in {took * 1000:.0f} ms", file=sys.stderr)
    if "Save As" in titles():
        agent("key", "Escape")
        wait_for(lambda: "Save As" not in titles(), 2)
close("saver")

print("== text beyond U+FFFF right after a click")
text = "🚀 lis 🦊, 𝄞 i 𐍈 — x"
# The text field is slow to take the focus, like on a heavy page: the click is long done when the field is ready.
PAGE = """<!doctype html><meta charset=utf-8><title>loading</title><body style="margin:0">
<textarea id=text spellcheck=false style="position:absolute;top:0;height:300px;width:100%"></textarea>
<button id=away style="position:fixed;bottom:0;height:200px;width:100%">away</button><script>
const text = document.getElementById('text')
const report = () => fetch('/', { method: 'POST', body: text.value })
text.oninput = report
text.onfocus = () => { const t = performance.now(); while (performance.now() - t < 60); }
onload = () => requestAnimationFrame(() => setTimeout(() => { document.title = 'ready'; report() }, 300))
</script>"""
state = {"value": None}


class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(PAGE.encode())

    def do_POST(self):
        state["value"] = self.rfile.read(int(self.headers["Content-Length"])).decode()
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
threading.Thread(target=server.serve_forever, daemon=True).start()
profile = tempfile.mkdtemp(prefix="ri3-agent-input.", dir="/dev/shm")
log = open(f"{E2E}/agent-input-chromium.log", "w")
browser = subprocess.Popen(["chromium", "--no-sandbox", "--test-type", "--no-first-run", f"--user-data-dir={profile}",
                            f"http://127.0.0.1:{server.server_port}/"], stdout=log, stderr=log)
check("the page opens", wait_for(lambda: state["value"] is not None, 30), True)
for round in range(3):
    agent("left_click", "640", "700")  # the button: the text field loses the focus
    time.sleep(0.3)
    reply = batch([{"action": "left_click", "coordinate": [640, 250]}, {"action": "key", "text": "ctrl+a"},
                   {"action": "type", "text": text}])
    wait_for(lambda: state["value"] == text, 5)
    check(f"in Chromium, round {round + 1}", (reply.get("success"), state["value"]), (True, text))
browser.terminate()
browser.wait()
shutil.rmtree(profile, ignore_errors=True)

ENTRY = gtk_app("entry", r"""
win = Gtk.Window(title="entry")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
entry = Gtk.Entry()
box.pack_start(entry, False, False, 0)
box.pack_start(Gtk.Button(label="away"), True, True, 0)
win.add(box)
entry.connect("changed", lambda _: win.set_title("entry: " + entry.get_text()))
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
launch(f"python3 {ENTRY}", "entry")
for round in range(3):
    agent("left_click", "640", "500")  # the button
    time.sleep(0.2)
    reply = batch([{"action": "left_click", "coordinate": [640, 37]}, {"action": "key", "text": "ctrl+a"},
                   {"action": "type", "text": text}])
    wait_for(lambda: f"entry: {text}" in titles(), 5)
    got = next((t for t in titles() if t.startswith("entry")), None)
    check(f"in GTK, round {round + 1}", (reply.get("success"), got), (True, f"entry: {text}"))
close(f"entry: {text}")

print("== settling")
# A key shows at once (blue), and 200 ms later what it led to (green).
COLORS = gtk_app("colors", r"""
css = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
def color(c):
    css.load_from_data(f"window {{ background: {c}; }}".encode())
    return False
def key(_, event):
    if event.keyval == Gdk.KEY_a:
        color("#1e1edc")
        GLib.timeout_add(200, color, "#1edc1e")
    elif event.keyval == Gdk.KEY_r:
        color("#dc1e1e")
    return False
color("#dc1e1e")
win = Gtk.Window(title="colors")
win.connect("key-press-event", key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")


def color(png):
    from PIL import Image
    r, g, b = Image.open(png).convert("RGB").getpixel((640, 400))
    return "blue" if b > 180 and r < 80 else "green" if g > 180 and r < 80 else "red" if r > 180 and g < 80 else (r, g, b)


launch(f"python3 {COLORS}", "colors")
for settle, want in ("input", "blue"), ("reaction", "green"):
    batch([{"action": "key", "text": "r"}], settle="reaction", screenshot=True)
    started = time.monotonic()
    reply = batch([{"action": "key", "text": "a"}], "-o", f"{E2E}/agent-input-{settle}.png", screenshot=True, settle=settle)
    took = time.monotonic() - started
    check(f"settle {settle}", (reply.get("settled"), color(f"{E2E}/agent-input-{settle}.png")), (True, want))
    print(f"     in {took * 1000:.0f} ms", file=sys.stderr)
reply = agent("wait_for_idle")
check("an idle window", (reply.get("success"), reply.get("waited_ms", 999) < 1000), (True, True))
close("colors")
SPINNER = gtk_app("spinner", r"""
win = Gtk.Window(title="spinner")
spinner = Gtk.Spinner()
spinner.start()
win.add(spinner)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
launch(f"python3 {SPINNER}", "spinner")
check("one that keeps drawing", agent("wait_for_idle", "--timeout", "0.5").get("code"), "timeout")
close("spinner")

shutil.rmtree(WORK, ignore_errors=True)
print(f"== {fails} failures")
