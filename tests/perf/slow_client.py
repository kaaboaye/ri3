#!/usr/bin/env python3
"""A window that takes its time to draw a new size (MILLISECONDS, 150 if not given), like a big Electron app does.
Runs on Wayland and X11 alike."""
import sys
import time

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

delay = float(sys.argv[1] if len(sys.argv) > 1 else 150) / 1000
drawn = None


def resized(_, area):
    global drawn
    if (area.width, area.height) != drawn:
        drawn = (area.width, area.height)
        time.sleep(delay)


# No transitions, which would change the picture long after the window got its size or the focus.
style = Gtk.CssProvider()
style.load_from_data(b"* { transition: none; } window { background: #223860; color: #ddd; }")
Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), style, Gtk.STYLE_PROVIDER_PRIORITY_USER)
window = Gtk.Window(title="slow")
text = Gtk.Label(label="Text that wraps differently at every width. " * 150, wrap=True, xalign=0, yalign=0)
# Like an app that has no smallest size worth mentioning.
scrolled = Gtk.ScrolledWindow()
scrolled.add(text)
scrolled.connect("size-allocate", resized)
window.add(scrolled)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
