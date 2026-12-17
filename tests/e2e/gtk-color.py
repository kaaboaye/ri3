#!/usr/bin/env python3
"""GTK's color chooser, as GTK apps and Firefox open it: presses its "pick a color from the screen" button and prints the
color it ends up with."""
import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GLib, Gtk  # noqa: E402


def find(widget, kind):
    if isinstance(widget, kind):
        yield widget
    if isinstance(widget, Gtk.Container):
        children = []
        widget.forall(children.append)
        for child in children:
            yield from find(child, kind)


chooser = Gtk.ColorChooserWidget(show_editor=True)
window = Gtk.Window(title="gtk color")
window.add(chooser)
window.show_all()


def press():
    # The editor has no other button with an icon.
    picker = next(b for b in find(chooser, Gtk.Button) if any(find(b, Gtk.Image)))
    picker.clicked()
    print("asked", flush=True)


def changed(*_):
    color = chooser.get_rgba()
    print("picked %02x%02x%02x" % tuple(round(v * 255) for v in (color.red, color.green, color.blue)), flush=True)


GLib.timeout_add(500, press)
chooser.connect("notify::rgba", changed)
Gtk.main()
