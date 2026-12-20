#!/usr/bin/env python3
"""Send an XDND drop from a different X11 client during a real drag."""
import os
import struct
import sys

sys.path.insert(0, "/src/tests/fuzz")
from x11 import X11  # noqa: E402

x = X11(os.environ["DISPLAY"])
try:
    reply = x.reply(x.request(15, 0, struct.pack("<I", x.root)))
    count = struct.unpack_from("<H", reply, 16)[0]
    children = struct.unpack_from(f"<{count}I", reply, 32)
    proxy = next((window for window in children if x.get_property(window, "XdndAware")), None)
    if proxy is None:
        raise AssertionError("XWM XDND proxy window not found")
    x.message(proxy, "XdndDrop", 0xffffffff, 0, 0, to_root=False)
    x.sync()
finally:
    x.close()
