#!/usr/bin/env python3
"""An X11 window that supports _NET_WM_SYNC_REQUEST (like GTK, Qt, Chromium and Firefox do) and says it has drawn a
new size when it is told to, on the wire (tests/fuzz/x11.py). The X server paints its background, so it never draws
anything itself.

    x11_sync.py TITLE [never | MS]

`never` (the default) never answers a sync request; a number answers each that many milliseconds after it came.
Commands on stdin, one a line: `never`, `delay MS`, and `answer`, which answers the last request now (late). Prints
`request N` for every request and `answered N` for every answer.
"""
import os
import select
import struct
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fuzz"))
from x11 import CLIENT_MESSAGE, STRUCTURE, X11  # noqa: E402


def main():
    title = sys.argv[1]
    delay = None if len(sys.argv) < 3 or sys.argv[2] == "never" else float(sys.argv[2]) / 1000
    x = X11(os.environ["DISPLAY"])
    name = b"SYNC"
    reply = x.reply(x.request(98, 0, struct.pack("<Hxx", len(name)) + name))
    if not reply or not reply[8]:
        sys.exit("the X server has no SYNC extension")
    sync = reply[9]
    x.reply(x.request(sync, 0, struct.pack("<BBxx", 3, 1)))  # Initialize
    counter = x.base | next(x.ids)
    x.request(sync, 2, struct.pack("<IiI", counter, 0, 0))  # CreateCounter

    window = x.create(width=400, height=300, color=0x2E7D32, events=STRUCTURE)
    x.text(window, "WM_NAME", title, "STRING")
    x.text(window, "_NET_WM_NAME", title)
    x.property(window, "WM_CLASS", "STRING", 8, b"x11sync\0X11sync\0")
    x.atoms_property(window, "WM_PROTOCOLS", ["WM_DELETE_WINDOW", "_NET_WM_SYNC_REQUEST"])
    x.numbers(window, "_NET_WM_SYNC_REQUEST_COUNTER", "CARDINAL", counter)
    x.map(window)
    x.sync()
    print(f"window {window}", flush=True)

    protocols, request = x.atom("WM_PROTOCOLS"), x.atom("_NET_WM_SYNC_REQUEST")
    last = None  # the value of the last request
    due = []  # (when, value)
    commands = b""

    def answer(value):
        x.request(sync, 3, struct.pack("<IiI", counter, value >> 32, value & 0xFFFFFFFF))  # SetCounter
        x.sync()
        print(f"answered {value}", flush=True)

    while True:
        now = time.monotonic()
        while due and due[0][0] <= now:
            answer(due.pop(0)[1])
        timeout = max(0.0, due[0][0] - now) if due else None
        ready, _, _ = select.select([x.sock, sys.stdin.fileno()], [], [], timeout)
        if sys.stdin.fileno() in ready:
            data = os.read(sys.stdin.fileno(), 4096)
            if not data:
                return
            commands += data
            while b"\n" in commands:
                line, commands = commands.split(b"\n", 1)
                words = line.decode().split()
                if words == ["never"]:
                    delay = None
                elif words[:1] == ["delay"]:
                    delay = float(words[1]) / 1000
                elif words == ["answer"] and last is not None:
                    answer(last)
        if x.sock in ready:
            for event in x.poll():
                kind = event[0] & 127
                if kind == CLIENT_MESSAGE and struct.unpack_from("<I", event, 8)[0] == protocols:
                    data = struct.unpack_from("<5I", event, 12)
                    if data[0] == request:
                        last = data[2] | data[3] << 32
                        print(f"request {last}", flush=True)
                        if delay is not None:
                            due.append((time.monotonic() + delay, last))


if __name__ == "__main__":
    main()
