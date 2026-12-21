#!/usr/bin/env python3
"""Send malformed XDND messages from another X11 client with or without a drag."""
import os
import struct
import sys
import time

sys.path.insert(0, "/src/tests/fuzz")
from x11 import X11  # noqa: E402

x = X11(os.environ["DISPLAY"])
try:
    reply = x.reply(x.request(15, 0, struct.pack("<I", x.root)))
    count = struct.unpack_from("<H", reply, 16)[0]
    children = struct.unpack_from(f"<{count}I", reply, 32)
    idle = "--idle" in sys.argv
    if idle:
        proxies = [window for window in children if
                   x.get_property(window, "XdndAware") and not x.get_property(window, "WM_NAME")]
    else:
        proxies = [window for window in children if x.get_property(window, "WM_NAME") == b"Smithay XDND proxy"]
    if not proxies:
        raise AssertionError("XWM XDND proxy window not found")
    proxy = proxies[-1]
    if "--large-types" in sys.argv:
        owner_reply = x.reply(x.request(23, 0, struct.pack("<I", x.atom("XdndSelection"))))
        owner = struct.unpack_from("<I", owner_reply, 8)[0]
        if not owner:
            raise AssertionError("real drag has no XDND selection owner")
        # The real source's own list, which it does not set again for this drag: the forged one is put back half a
        # second later, once ri3 read it for the forged XdndEnter. Left in place, it also refused the real source's
        # XdndEnter where that came after (ri3 makes its proxy window, which the real source talks to, when it hears of
        # the drag: on a busy machine after the source looked for a target last), and the drag never reached ri3.
        real = x.get_property(owner, "XdndTypeList")
        x.atoms_property(owner, "XdndTypeList", ["RI3_INVALID_MIME"] * 257)
        x.message(proxy, "XdndEnter", owner, 5 << 24 | 1, 0, 0, 0, to_root=False)
        x.sync()
        time.sleep(0.5)
        if real is not None:
            x.property(owner, "XdndTypeList", "ATOM", 32, struct.pack(f"<{len(real)}I", *real))
        x.sync()
        sys.exit(0)
    foreign = x.create()
    x.text(foreign, "XdndTypeList", "not an ATOM list")
    for kind, data in (("XdndPosition", (foreign, 0, 0, 0, 0)),
                       ("XdndLeave", (foreign, 0, 0, 0, 0)),
                       ("XdndEnter", (foreign, 5 << 24 | 1, 0, 0, 0)),
                       ("XdndFinished", (foreign, 1, 0, 0, 0))):
        x.message(proxy, kind, *data, to_root=False)
        x.message(proxy, kind, *data, to_root=False)
    x.message(proxy, "XdndDrop", 0xffffffff, 0, 0, to_root=False)
    if idle:
        x.sync()
        sys.exit(0)
    owner_reply = x.reply(x.request(23, 0, struct.pack("<I", x.atom("XdndSelection"))))
    owner = struct.unpack_from("<I", owner_reply, 8)[0]
    if not owner:
        raise AssertionError("real drag has no XDND selection owner")
    # Send to the real proxy, but claim a different destination in the event.
    # An X11 client may fill the ClientMessage window field with any XID.
    event = struct.pack("<BBHII5I", 33, 32, 0, foreign, x.atom("XdndLeave"), owner, 0, 0, 0, 0)
    x.request(25, 0, struct.pack("<II", proxy, 0) + event)
    x.sync()
finally:
    x.close()
