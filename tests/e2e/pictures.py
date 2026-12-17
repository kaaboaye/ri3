#!/usr/bin/env python3
"""Compares large pictures quickly (png.py needs nothing but Python, but takes seconds for them).

    pictures.py PART WHOLE X Y    `same` if PART is what WHOLE shows from X,Y on, else how many pixels differ
    pictures.py FILE X Y          the color of a pixel, `rrggbb` or `clear`
    pictures.py FILE              the size
"""
import os
import sys

import gi

gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf  # noqa: E402


class Picture:
    def __init__(self, path):
        self.pixbuf = GdkPixbuf.Pixbuf.new_from_file(path).add_alpha(False, 0, 0, 0)
        self.width, self.height = self.pixbuf.get_width(), self.pixbuf.get_height()
        self.stride, self.bytes = self.pixbuf.get_rowstride(), self.pixbuf.get_pixels()

    def row(self, x, y, width):
        start = y * self.stride + x * 4
        return self.bytes[start : start + width * 4]


def main():
    if not os.path.exists(sys.argv[1]):
        return print("no picture")
    picture = Picture(sys.argv[1])
    if len(sys.argv) == 2:
        print(f"{picture.width}x{picture.height}")
    elif len(sys.argv) == 4:
        pixel = picture.row(int(sys.argv[2]), int(sys.argv[3]), 1)
        print(pixel[:3].hex() if pixel[3] else "clear")
    else:
        whole, x, y = Picture(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
        different = 0
        for row in range(picture.height):
            a, b = picture.row(0, row, picture.width), whole.row(x, y + row, picture.width)
            if a != b:
                different += sum(a[i : i + 4] != b[i : i + 4] for i in range(0, len(a), 4))
        print("same" if not different else f"{different} pixels differ")


main()
