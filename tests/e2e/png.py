#!/usr/bin/env python3
"""Reads 8-bit RGB(A) PNGs (what ri3 and grim write) with the standard library only.

    png.py FILE              size and the most common colors, e.g. `1280x720 ff00ff:100%`
    png.py FILE X Y          the color of one pixel
    png.py FILE row Y COLOR  the first x in row Y with that color, -1 if there is none
    png.py FILE box COLOR    the smallest rectangle around everything in that color, as `x,y WxH`, or `none`
"""
import struct
import sys
import zlib
from collections import Counter


def read(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, idat = 8, b""
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos : pos + 8])
        body = data[pos + 8 : pos + 8 + length]
        if kind == b"IHDR":
            width, height, depth, color, _, _, interlace = struct.unpack(">IIBBBBB", body)
            assert depth == 8 and color in (2, 6) and interlace == 0, "only 8-bit RGB/RGBA, not interlaced"
        elif kind == b"IDAT":
            idat += body
        pos += 12 + length
    bpp = 4 if color == 6 else 3
    raw = zlib.decompress(idat)
    stride = width * bpp
    rows, prev = [], bytearray(stride)
    for y in range(height):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if f == 1:
                line[i] = (line[i] + a) & 0xFF
            elif f == 2:
                line[i] = (line[i] + b) & 0xFF
            elif f == 3:
                line[i] = (line[i] + (a + b) // 2) & 0xFF
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if pa <= pb and pa <= pc else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 0xFF
        rows.append(line)
        prev = line
    return width, height, bpp, rows


def main():
    width, height, bpp, rows = read(sys.argv[1])
    if len(sys.argv) == 4 and sys.argv[2] == "box":
        color = bytes.fromhex(sys.argv[3])
        found = [(x, y) for y, row in enumerate(rows) if color in row
                 for x in range(width) if row[x * bpp : x * bpp + 3] == color]
        if not found:
            print("none")
            return
        (xs, ys) = zip(*found)
        print("%d,%d %dx%d" % (min(xs), min(ys), max(xs) - min(xs) + 1, max(ys) - min(ys) + 1))
        return
    if len(sys.argv) == 4:
        x, y = int(sys.argv[2]), int(sys.argv[3])
        print("%02x%02x%02x" % tuple(rows[y][x * bpp : x * bpp + 3]))
        return
    if len(sys.argv) == 5:
        row, color = rows[int(sys.argv[3])], bytes.fromhex(sys.argv[4])
        print(next((x for x in range(width) if row[x * bpp : x * bpp + 3] == color), -1))
        return
    counts = Counter()
    for row in rows:
        for x in range(0, width * bpp, bpp * 4):  # every 4th pixel is plenty
            counts[bytes(row[x : x + 3])] += 1
    total = sum(counts.values())
    top = ", ".join("%s:%d%%" % (c.hex(), round(100 * n / total)) for c, n in counts.most_common(3))
    print("%dx%d %s" % (width, height, top))


if __name__ == "__main__":
    main()
