#!/usr/bin/env python3
"""A GTK 3 entry that selects part of its text, like a drag of the mouse does, and says after a moment whether it is
still selected: GTK 3 drops a selection that the compositor takes away. For selection.sh."""
import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402

window = Gtk.Window(title="select")
entry = Gtk.Entry(text="hello world")
window.add(entry)
window.connect("destroy", Gtk.main_quit)
window.show_all()


def select():
    entry.grab_focus()
    entry.select_region(0, 5)
    GLib.timeout_add(1000, report)
    return False


def report():
    print("selected" if entry.get_selection_bounds() else "not selected", flush=True)
    Gtk.main_quit()
    return False


GLib.timeout_add(1000, select)
Gtk.main()
