#!/usr/bin/env python3
"""Looks at the frames a headless ri3 recorded (RI3_HEADLESS_RECORD, see crates/ri3/src/backend/record.rs).

    frames.py now                    the time on the clock of the recordings, to look only at what comes after it
    frames.py black RECORDING SINCE [SAVE]
                                     the frames since then that have black squares of 16 pixels: where nothing was
                                     drawn, if no window has black in it. Prints one line per frame, or "none". Those
                                     frames are saved as SAVE-N.png at a quarter of their size, with the frame before.
"""
import os
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../visual"))
from analyze import Recording, mask_of  # noqa: E402
from PIL import Image  # noqa: E402

TILE = 16


def black_squares(image):
    """The squares of TILE pixels that are black all over, as (x, y)."""
    small = mask_of(image, (0, 0, 0)).reduce(TILE)
    return [(x * TILE, y * TILE) for y in range(small.height) for x in range(small.width) if small.getpixel((x, y)) == 255]


def black(path, since, save=None):
    recording = Recording(path)
    found = 0
    for i, at in enumerate(recording.times):
        if at < since:
            continue
        squares = black_squares(recording.image(i))
        if squares:
            found += 1
            if save:
                frames = [recording.image(j) for j in (i - 1, i) if j >= 0]
                width, height = frames[0].width // 4, frames[0].height // 4
                sheet = Image.new("RGB", (width * len(frames), height))
                for n, frame in enumerate(frames):
                    sheet.paste(frame.resize((width, height)), (n * width, 0))
                sheet.save(f"{save}-{i}.png")
            xs, ys = [x for x, _ in squares], [y for _, y in squares]
            print(f"frame {i} +{(at - since) / 1e6:.0f} ms: {len(squares)} black squares in "
                  f"{min(xs)},{min(ys)} {max(xs) + TILE - min(xs)}x{max(ys) + TILE - min(ys)}")
    if not found:
        print("none")


if __name__ == "__main__":
    if sys.argv[1] == "now":
        print(time.monotonic_ns())
    elif sys.argv[1] == "black":
        black(sys.argv[2], int(sys.argv[3]), sys.argv[4] if len(sys.argv) > 4 else None)
    else:
        sys.exit(__doc__)
