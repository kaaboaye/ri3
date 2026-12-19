#!/usr/bin/env python3
"""A GTK form for tests/e2e/agent_mcp4.py: a combo box and a check button; what is chosen is written to OUT.
Usage: form_gtk.py TITLE OUT"""

import sys

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk  # noqa: E402

title, out = sys.argv[1], sys.argv[2]
win = Gtk.Window(title=title)
win.set_default_size(600, 400)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
combo = Gtk.ComboBoxText()
for fruit in ("Apple", "Banana", "Cherry"):
    combo.append_text(fruit)
combo.set_active(0)
combo.get_accessible().set_name("Fruit")
check = Gtk.CheckButton(label="Agree")
box.pack_start(combo, False, False, 0)
box.pack_start(check, False, False, 0)
win.add(box)


def save(*_):
    with open(out, "w") as f:
        f.write(f"{combo.get_active_text()} {check.get_active()}")


combo.connect("changed", save)
check.connect("toggled", save)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
