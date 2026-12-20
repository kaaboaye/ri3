#!/usr/bin/env python3
"""A GTK 3 or GTK 4 window with a text entry, for the input method and restart scenarios.

    entry_gtk.py TITLE [dialog|gtk4]   prints the entry's text whenever it changes; with `dialog`, when the entry says
                                  `dialog`, opens a modal dialog `TITLE dialog` with an entry of its own, whose text it
                                  prints as `dialog '…'`
"""
import sys

import gi

gtk4 = "gtk4" in sys.argv[2:]
gi.require_version("Gtk", "4.0" if gtk4 else "3.0")
from gi.repository import Gtk  # noqa: E402

window = Gtk.Window(title=sys.argv[1])
entry = Gtk.Entry(valign=Gtk.Align.START)


def say(text):
    print(text, flush=True)


def changed(_):
    say("'%s'" % entry.get_text())
    if "dialog" in sys.argv[2:] and entry.get_text() == "dialog":
        dialog = Gtk.Dialog(title=f"{sys.argv[1]} dialog", transient_for=window, modal=True)
        field = Gtk.Entry()
        field.connect("changed", lambda _: say("dialog '%s'" % field.get_text()))
        dialog.get_content_area().add(field)
        dialog.show_all()


entry.connect("changed", changed)
if gtk4:
    from gi.repository import GLib

    loop = GLib.MainLoop()
    window.set_child(entry)
    window.connect("close-request", lambda _: loop.quit())
    window.present()
    loop.run()
else:
    box = Gtk.Box()
    box.add(entry)
    window.add(box)
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    Gtk.main()
