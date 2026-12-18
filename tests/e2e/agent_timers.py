#!/usr/bin/env python3
"""The agent's waits leave no calloop complaint in the log (agent-timers.sh).

Each wait_for_idle, wait_for_change and settled screenshot has a timer for when it is due, which is moved while the wait
goes on and disarmed when it is over. calloop logs `Received an event for non-existent source` when a timer is taken
out of the loop while its event is already queued in the same turn: an app's answer to the question whether it took
the input ends a wait_for_idle in the turn its timer fired. That happened once per round below, in this ri3 (an agent
session, frames on a timer) and in a session started from it (frames when the host asks), and was the most frequent
warning in the log of a desktop where agents work.

A wait that has nothing left but an app's answer does not keep ri3's event loop turning: wait_for_idle on an app that is
stopped for a while once made it turn some 50000 times a second, a whole core, until the app answered.
"""

import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time

AGENT = "/src/target/debug/ri3-agent"
MSG = "/src/target/debug/ri3-msg"
LOG = "/src/target/e2e/agent-timers.log"
# Turns of the event loop a second that a wait for an answer may cost: a window that keeps still costs a few.
TURNS = 50
WORK = tempfile.mkdtemp(prefix="ri3-agent-timers.", dir="/tmp")
ROUNDS = 3
fails = 0


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}: {got}")
    else:
        fails += 1
        print(f"FAIL {description}: got {got!r}, want {want!r}")


def agent(session, *args, stdin=None):
    reply = subprocess.run([AGENT, "--session", session, *args], input=stdin, capture_output=True, text=True)
    try:
        return json.loads(reply.stdout)
    except json.JSONDecodeError:
        return {"success": False, "error": reply.stdout + reply.stderr}


def turns(socket):
    reply = subprocess.run([MSG, "-s", socket, "-t", "frames"], capture_output=True, text=True)
    try:
        return json.loads(reply.stdout)["turns"]
    except (ValueError, KeyError):
        return None


def process_of(*words):
    """The process whose command line has all of these words."""
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            args = open(f"/proc/{pid}/cmdline", "rb").read().decode(errors="replace").split("\0")
        except OSError:
            continue
        if all(word in args for word in words):
            return int(pid)
    return None


def complaints():
    with open(LOG, errors="replace") as f:
        return sum("non-existent source" in line for line in f)


def gtk_app(name, code):
    path = os.path.join(WORK, name + ".py")
    with open(path, "w") as f:
        f.write("import gi\ngi.require_version('Gtk', '3.0')\nfrom gi.repository import Gtk\n" + code)
    return path


STILL = gtk_app("still", r"""
win = Gtk.Window(title="still")
win.add(Gtk.Label(label="still"))
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
SPINNER = gtk_app("spinner", r"""
win = Gtk.Window(title="spinner")
spinner = Gtk.Spinner()
spinner.start()
win.add(spinner)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")
# Says in its title when it got a key.
LATE = gtk_app("late", r"""
win = Gtk.Window(title="late")
win.add(Gtk.Label(label="late"))
win.connect("key-press-event", lambda *_: win.set_title("late: a key") or False)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
""")


def waits(session):
    """Waits of every kind, ended by a timer and by an event, after input and without, on a still window and on one
    that keeps drawing."""
    for title, path in ("still", STILL), ("spinner", SPINNER):
        agent(session, "launch", f"python3 {path} {session}")
        agent(session, "wait_for_window", "--title", title, "--timeout", "10")
    # Tabbed, so that the spinner draws only while it is shown.
    agent(session, "i3_command", "layout tabbed")
    windows = {w["title"]: w["rect"] for w in agent(session, "windows").get("windows", [])}
    check(f"{session}: both windows are there", sorted(windows), ["spinner", "still"])
    r = windows.get("spinner", [0, 0, 1280, 800])
    region = [round(v) for v in (r[0], r[1], r[0] + r[2], r[1] + r[3])]
    for _ in range(ROUNDS):
        agent(session, "i3_command", '[title="^still$"] focus')
        agent(session, "batch", stdin=json.dumps({"actions": [
            {"action": "key", "text": "a"}, {"action": "key", "text": "b"}, {"action": "wait_for_idle"},
        ], "screenshot": True}))
        agent(session, "type", "xy")
        agent(session, "wait_for_idle")
        agent(session, "left_click", "640", "400")
        agent(session, "screenshot", "-o", "/dev/null")
        agent(session, "wait_for_change", *map(str, region), "--timeout", "0.03")
        agent(session, "i3_command", '[title="^spinner$"] focus')
        agent(session, "wait_for_change", *map(str, region), "--timeout", "1")
        agent(session, "key", "a")
        agent(session, "wait_for_idle", "--timeout", "0.05")
        agent(session, "batch", stdin=json.dumps({"actions": [
            {"action": "key", "text": "b"},
            {"action": "wait_for_change", "region": region, "timeout": 1},
            {"action": "wait_for_idle", "timeout": 0.03},
        ]}))


def late_answer(session, socket):
    """wait_for_idle after input to an app that took it, and then answers the question whether it went through what it
    queued for itself only 1.5 s later."""
    agent(session, "launch", f"python3 {LATE} {session}")
    agent(session, "wait_for_window", "--title", "late", "--timeout", "10")
    agent(session, "i3_command", '[title="^late$"] focus')
    app = process_of(LATE, session)
    agent(session, "key", "a")
    # It answered the question about the key before it showed it.
    agent(session, "wait_for_window", "--title", "late: a key", "--timeout", "5")
    os.kill(app, signal.SIGSTOP)
    go_on = threading.Timer(1.5, os.kill, (app, signal.SIGCONT))
    go_on.start()
    try:
        before, started = turns(socket), time.monotonic()
        reply = agent(session, "wait_for_idle", "--timeout", "5")
        per_second = (turns(socket) - before) / (time.monotonic() - started)
    finally:
        go_on.join()
    check(f"{session}: waits for an app that answers late", (reply.get("success"), reply.get("waited_ms", 0) >= 1400),
          (True, True))
    check(f"{session}: and the event loop does not keep turning meanwhile",
          f"under {TURNS} a second" if per_second < TURNS else f"{per_second:.0f} a second", f"under {TURNS} a second")


print("== in this ri3 (frames on a timer)")
before = complaints()
waits("agent-timers")
late_answer("agent-timers", os.environ.get("I3SOCK", ""))
check("no event for a timer that is gone", complaints() - before, 0)

print("== in a session (frames when the host asks)")
started = json.loads(subprocess.run([AGENT, "session", "start", "inner"], capture_output=True, text=True).stdout or "{}")
check("the session starts", started.get("success"), True)
before = complaints()
waits("inner")
late_answer("inner", started.get("socket", ""))
check("no event for a timer that is gone", complaints() - before, 0)
subprocess.run([AGENT, "session", "stop", "inner"], capture_output=True)

print(f"== {fails} failures")
sys.exit(1 if fails else 0)
