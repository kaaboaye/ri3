#!/usr/bin/env python3
"""A GTK 3 window that grabs the keyboard while it has the focus, like Remmina and virt-manager do. GTK asks for that
with keyboard-shortcuts-inhibit on Wayland and with XGrabKeyboard on X11 (GDK_BACKEND=x11).

    grab_gtk.py TITLE       prints the name of every key pressed
"""
import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

window = Gtk.Window(title=sys.argv[1])


def say(text):
    print(text, flush=True)


def grab(*_):
    seat = Gdk.Display.get_default().get_default_seat()
    status = seat.grab(window.get_window(), Gdk.SeatCapabilities.KEYBOARD, True, None, None, None)
    say("grab %s" % status.value_nick)
    return False


window.connect("key-press-event", lambda _, event: say("key %s" % Gdk.keyval_name(event.keyval)))
window.connect("focus-in-event", lambda *_: GLib.timeout_add(100, grab) and False)
window.connect("focus-out-event", lambda *_: Gdk.Display.get_default().get_default_seat().ungrab())
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
