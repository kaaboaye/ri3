#!/usr/bin/env python3
"""A GTK 3 window to drag from and drop on, for the `drag` scenario; GDK_BACKEND=x11 makes it an X11 app.

    drag_gtk.py TITLE       prints `drag`, `failed` and `end` as the source, `over`, `leave` and `got 'TEXT'` as
                            the target. What it drags is the text `from TITLE`.

While the file DRAG_GTK_SLOW names exists, it answers a drag that comes over it only half a second later, as a busy
app does.
"""
import os
import sys
import time

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

title = sys.argv[1]


def say(text):
    print(text, flush=True)


state = {"over": False}
window = Gtk.Window(title=title)
area = Gtk.EventBox()
window.add(area)
area.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY)
area.drag_source_add_text_targets()
area.drag_dest_set(Gtk.DestDefaults.ALL, [], Gdk.DragAction.COPY)
area.drag_dest_add_text_targets()
area.connect("drag-begin", lambda *_: say("drag"))
area.connect("drag-end", lambda *_: say("end"))
area.connect("drag-failed", lambda *_: say("failed") or False)
area.connect("drag-data-get", lambda _w, _c, data, *_: data.set_text("from " + title, -1))


def motion(*_):
    if not state["over"]:
        state["over"] = True
        say("over")
        # GTK has said whether it takes the drag (gdk_drag_status) before this handler; it goes out after it.
        slow = os.environ.get("DRAG_GTK_SLOW")
        if slow and os.path.exists(slow):
            time.sleep(0.5)
    return False


def leave(*_):
    state["over"] = False
    say("leave")


area.connect("drag-motion", motion)
area.connect("drag-leave", leave)
area.connect("drag-data-received", lambda _w, _c, _x, _y, data, *_: say("got '%s'" % (data.get_text() or "")))
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
