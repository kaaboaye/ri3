#!/usr/bin/env python3
"""The agent's waits leave no calloop complaint in the log (agent-timers.sh).

Each wait_for_idle, wait_for_change and settled screenshot has a timer for when it is due, which is moved while the wait
goes on and disarmed when it is over. calloop logs `Received an event for non-existent source` when a timer is taken
out of the loop while its event is already queued in the same turn: an app's answer to the question whether it took
the input ends a wait_for_idle in the turn its timer fired. That happened once per round below, in this ri3 (an agent
session, frames on a timer) and in a session started from it (frames when the host asks), and was the most frequent
warning in the log of a desktop where agents work.
"""

import json
import os
import subprocess
import sys
import tempfile

AGENT = "/src/target/debug/ri3-agent"
LOG = "/src/target/e2e/agent-timers.log"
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


def waits(session):
    """Waits of every kind, ended by a timer and by an event, after input and without, on a still window and on one
    that keeps drawing."""
    for title, path in ("still", STILL), ("spinner", SPINNER):
        agent(session, "launch", f"python3 {path}")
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


print("== in this ri3 (frames on a timer)")
before = complaints()
waits("agent-timers")
check("no event for a timer that is gone", complaints() - before, 0)

print("== in a session (frames when the host asks)")
started = subprocess.run([AGENT, "session", "start", "inner"], capture_output=True, text=True).stdout
check("the session starts", json.loads(started or "{}").get("success"), True)
before = complaints()
waits("inner")
check("no event for a timer that is gone", complaints() - before, 0)
subprocess.run([AGENT, "session", "stop", "inner"], capture_output=True)

print(f"== {fails} failures")
sys.exit(1 if fails else 0)
