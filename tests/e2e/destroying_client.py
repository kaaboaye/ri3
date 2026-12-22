#!/usr/bin/env python3
"""A window that destroys each of its buffers as soon as the compositor gives it back, as a client may, and draws every
new size into a new buffer: the first in COLOR, the others in LATER, so a test sees which one is on the screen. Prints
`drew WIDTHxHEIGHT` for each buffer it attached and `destroyed WIDTHxHEIGHT` for each it destroyed.

    destroying_client.py TITLE COLOR LATER
"""
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fuzz"))
from wl import Toplevel, Wayland  # noqa: E402


class Destroying(Toplevel):
    later = None

    def attach(self, buffer):
        self.buffer = buffer
        self.surface.attach(buffer.wl, 0, 0)
        self.surface.damage(0, 0, buffer.width, buffer.height)
        self.color = self.later
        print(f"drew {buffer.width}x{buffer.height}", flush=True)

        def released():
            buffer.destroy()
            print(f"destroyed {buffer.width}x{buffer.height}", flush=True)

        buffer.wl.on["release"] = released


def main():
    conn = Wayland(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
    Destroying.later = int(sys.argv[3], 16)
    window = Destroying(conn, app_id="destroying", title=sys.argv[1], color=int(sys.argv[2], 16))
    while not window.closed:
        conn.dispatch(1.0)


main()
