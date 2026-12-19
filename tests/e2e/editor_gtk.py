#!/usr/bin/env python3
"""An editor like Mousepad for tests/e2e/agent_mcp4.py: a document in a text view, Ctrl+Shift+S opens GTK's Save As
(a file chooser), Ctrl+D writes the document to OUT.doc. Saving writes the name it was saved as to OUT.saved.
Usage: editor_gtk.py TITLE OUT"""

import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

title, out = sys.argv[1], sys.argv[2]
win = Gtk.Window(title=title)
win.set_default_size(800, 600)
view = Gtk.TextView()
view.get_buffer().set_text("DOCUMENT CONTENT")
win.add(view)


def text():
    buf = view.get_buffer()
    return buf.get_text(buf.get_start_iter(), buf.get_end_iter(), True)


def save_as():
    dialog = Gtk.FileChooserDialog(title="Save As", transient_for=win, action=Gtk.FileChooserAction.SAVE)
    dialog.add_buttons("_Cancel", Gtk.ResponseType.CANCEL, "_Save", Gtk.ResponseType.ACCEPT)
    dialog.set_current_folder("/tmp")
    dialog.set_current_name("untitled.txt")
    if dialog.run() == Gtk.ResponseType.ACCEPT:
        with open(out + ".saved", "w") as f:
            f.write(dialog.get_filename() or "")
    dialog.destroy()


def on_key(_, ev):
    ctrl = ev.state & Gdk.ModifierType.CONTROL_MASK
    shift = ev.state & Gdk.ModifierType.SHIFT_MASK
    if ctrl and shift and ev.keyval in (Gdk.KEY_s, Gdk.KEY_S):
        save_as()
        return True
    if ctrl and ev.keyval in (Gdk.KEY_d, Gdk.KEY_D):
        with open(out + ".doc", "w") as f:
            f.write(text())
        return True
    return False


win.connect("key-press-event", on_key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
view.grab_focus()
Gtk.main()
