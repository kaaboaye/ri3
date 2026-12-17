#!/bin/sh
# Large pastes from Wayland into X11 apps: X11 sends them in pieces (INCR) and smithay used to stop after the first one
# when the app asked from a window it had not selected PropertyChange on, which GTK 3 does.
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
paste_len() { # bytes: the length of what an X11 GTK 3 app gets
    head -c "$1" /dev/zero | tr '\0' x | wl-copy
    sleep 0.3
    # X11 apps may read the clipboard while one of their windows has the focus.
    GDK_BACKEND=x11 timeout 10 python3 -c '
import gi
gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, GLib, Gtk
window = Gtk.Window(title="paste")
window.show_all()
def paste():
    Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).request_text(lambda _, text: (print(len(text or "")), Gtk.main_quit()))
GLib.timeout_add(700, paste)
Gtk.main()' 2>/dev/null || echo "timed out"
}
check "a small paste into GTK 3 on X11" "$(paste_len 1000)" 1000
check "a paste of 70 KB" "$(paste_len 70000)" 70000
check "a paste of 1 MB" "$(paste_len 1000000)" 1000000
echo "== $fails failures"
/src/target/debug/ri3-msg exit >/dev/null
