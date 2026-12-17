#!/usr/bin/env python3
"""A GTK 3 window with a text entry, for the input method scenarios.

    entry_gtk.py TITLE [menu]   prints the entry's text whenever it changes, and with `menu` opens a menu that takes the
                                keyboard (a press of `a` or Escape closes it) when the entry says `menu`
"""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

window = Gtk.Window(title=sys.argv[1])
box = Gtk.Box()
entry = Gtk.Entry(valign=Gtk.Align.START)
box.add(entry)
window.add(box)


def say(text):
    print(text, flush=True)


def changed(_):
    say("'%s'" % entry.get_text())


entry.connect("changed", changed)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
