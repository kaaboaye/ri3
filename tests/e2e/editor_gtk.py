#!/usr/bin/env python3
"""An editor like Mousepad for tests/e2e/agent_mcp4.py and agent_mcp5.py: a document in a text view, Ctrl+Shift+S
opens GTK's Save As (a file chooser, transient for its window), Ctrl+D writes the document to OUT.doc, Ctrl+Shift+N
opens another document window in the same process ("untitled N - Editor", whose files are OUT-N.*). Saving writes the
name it was saved as to OUT.saved; a name that exists asks whether to replace it (a dialog of the Save As).
RI3_DIALOG_SIZE=WxH gives the Save As that size, as GTK keeps a file chooser's size from a larger monitor.
Usage: editor_gtk.py TITLE OUT"""

import os
import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

title, out = sys.argv[1], sys.argv[2]
windows = []


def document(win_title, win_out):
    win = Gtk.Window(title=win_title)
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
        dialog.set_do_overwrite_confirmation(True)
        dialog.set_current_folder("/tmp")
        dialog.set_current_name("untitled.txt")
        if os.environ.get("RI3_DIALOG_SIZE"):
            dialog.set_default_size(*(int(n) for n in os.environ["RI3_DIALOG_SIZE"].split("x")))
        if dialog.run() == Gtk.ResponseType.ACCEPT:
            with open(win_out + ".saved", "w") as f:
                f.write(dialog.get_filename() or "")
        dialog.destroy()

    def on_key(_, ev):
        ctrl = ev.state & Gdk.ModifierType.CONTROL_MASK
        shift = ev.state & Gdk.ModifierType.SHIFT_MASK
        if ctrl and shift and ev.keyval in (Gdk.KEY_s, Gdk.KEY_S):
            save_as()
            return True
        if ctrl and shift and ev.keyval in (Gdk.KEY_n, Gdk.KEY_N):
            n = len(windows) + 1
            document(f"untitled {n} - Editor", f"{out}-{n}")
            return True
        if ctrl and ev.keyval in (Gdk.KEY_d, Gdk.KEY_D):
            with open(win_out + ".doc", "w") as f:
                f.write(text())
            return True
        return False

    def on_destroy(_):
        windows.remove(win)
        if not windows:
            Gtk.main_quit()

    win.connect("key-press-event", on_key)
    win.connect("destroy", on_destroy)
    windows.append(win)
    win.show_all()
    view.grab_focus()


document(title, out)
Gtk.main()
