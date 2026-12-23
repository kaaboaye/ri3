#!/usr/bin/env python3
"""Prints who manages XSETTINGS on $DISPLAY, as GTK finds out: the owner of `_XSETTINGS_S0` and the settings in its
`_XSETTINGS_SETTINGS` (https://specifications.freedesktop.org/xsettings-spec/), on the wire (tests/fuzz/x11.py).

    xsettings.py    ->    owner 0x400001 Net/ThemeName=Adwaita-dark    (or: owner none)
"""
import os
import struct
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fuzz"))
from x11 import X11  # noqa: E402


def settings(data):
    order = "<" if data[0] == 0 else ">"
    count = struct.unpack_from(order + "I", data, 8)[0]
    at, found = 12, []
    for _ in range(count):
        kind, length = struct.unpack_from(order + "BxH", data, at)
        name = data[at + 4 : at + 4 + length].decode()
        at += 4 + length + (-length % 4) + 4  # the name, its padding and the serial it last changed in
        if kind == 0:
            value = str(struct.unpack_from(order + "i", data, at)[0])
            at += 4
        elif kind == 1:
            size = struct.unpack_from(order + "I", data, at)[0]
            value = data[at + 4 : at + 4 + size].decode()
            at += 4 + size + (-size % 4)
        else:
            value = "#%04x%04x%04x%04x" % struct.unpack_from(order + "4H", data, at)
            at += 8
        found.append(f"{name}={value}")
    return sorted(found)


def main():
    x = X11(os.environ["DISPLAY"])
    owner = struct.unpack_from("<I", x.reply(x.request(23, 0, struct.pack("<I", x.atom("_XSETTINGS_S0")))), 8)[0]
    if not owner:
        print("owner none")
        return
    data = x.get_property(owner, "_XSETTINGS_SETTINGS")
    print(f"owner {owner:#x}", *(settings(bytes(data)) if data else []) or ["(no settings)"])


main()
