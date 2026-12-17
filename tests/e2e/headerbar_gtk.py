#!/usr/bin/env python3
"""A GTK 3 window with a header bar, which the window itself draws: dragging it asks the window manager to move the
window (`xdg_toplevel.move`, or `_NET_WM_MOVERESIZE` with GDK_BACKEND=x11).

    headerbar_gtk.py TITLE
"""
import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk  # noqa: E402

window = Gtk.Window()
bar = Gtk.HeaderBar(title=sys.argv[1], show_close_button=False)
window.set_titlebar(bar)
window.set_title(sys.argv[1])
window.set_default_size(400, 300)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
