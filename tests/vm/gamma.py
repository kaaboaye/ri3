#!/usr/bin/env python3
"""The gamma ramps the kernel has for each display controller of a GPU (DRM's GETGAMMA, which needs no master). Runs
in the guest as root:

    gamma.py CARD     e.g. /dev/dri/card1; prints JSON: {crtc id: "linear", "none" or [red, green, blue] at full}
"""
import array
import fcntl
import json
import struct
import sys

def iowr(number, size):
    return (3 << 30) | (size << 16) | (ord("d") << 8) | number

GETRESOURCES, GETGAMMA = iowr(0xA0, 64), iowr(0xA4, 32)

card = open(sys.argv[1], "rb+", buffering=0)
# Twice: first the counts, then the ids.
resources = bytearray(64)
fcntl.ioctl(card, GETRESOURCES, resources)
crtc_count = struct.unpack_from("I", resources, 36)[0]
crtcs = array.array("I", [0] * crtc_count)
struct.pack_into("QQQQIIII", resources, 0, 0, crtcs.buffer_info()[0], 0, 0, 0, crtc_count, 0, 0)
fcntl.ioctl(card, GETRESOURCES, resources)

result = {}
for crtc in crtcs:
    # Its size: from GETCRTC's gamma_size field.
    get_crtc = bytearray(104)
    struct.pack_into("I", get_crtc, 12, crtc)
    fcntl.ioctl(card, iowr(0xA1, 104), get_crtc)
    size = struct.unpack_from("I", get_crtc, 28)[0]
    if size == 0:
        result[crtc] = "none"
        continue
    ramps = [array.array("H", [0] * size) for _ in range(3)]
    lut = struct.pack("IIQQQ", crtc, size, *(r.buffer_info()[0] for r in ramps))
    fcntl.ioctl(card, GETGAMMA, bytearray(lut))
    # Exactly, or the kernel's own start (i << 8 for 256 entries).
    linear = [round(i * 65535 / (size - 1)) for i in range(size)]
    if all(abs(a - b) <= 256 for r in ramps for a, b in zip(r, linear)):
        result[crtc] = "linear"
    else:
        result[crtc] = [r[-1] for r in ramps]
print(json.dumps(result))
