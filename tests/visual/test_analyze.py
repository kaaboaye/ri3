#!/usr/bin/env python3
"""The findings, on a made-up recording: ./dev python3 tests/visual/test_analyze.py"""
import random
import tempfile
import unittest

from PIL import Image, ImageDraw

import analyze

SIZE = (320, 192)


def screen(*windows):
    """A picture with a window per (x, y, width, height, color) on ri3's black."""
    image = Image.new("RGB", SIZE)
    draw = ImageDraw.Draw(image)
    for x, y, width, height, color in windows:
        draw.rectangle((x, y, x + width - 1, y + height - 1), fill=color)
    return image


def stripes():
    """One row of colors, stretched down: what a window's last row looks like over the place it has not drawn yet."""
    random.seed(1)
    row = Image.frombytes("RGB", (160, 1), random.randbytes(160 * 3))
    image = screen((0, 0, 160, 192, (30, 40, 60)))
    image.paste(row.resize((160, 192), Image.Resampling.NEAREST), (160, 0))
    return image


class Findings(unittest.TestCase):
    def analyze(self, *pictures):
        """One operation: the first picture is on the screen when the command is sent, the rest follow 10 ms apart."""
        with tempfile.TemporaryDirectory() as directory:
            path = f"{directory}/HEADLESS-1.rec"
            with open(path, "wb") as file:
                for i, picture in enumerate(pictures):
                    file.write(analyze.HEADER.pack((i + 1) * 10_000_000, *SIZE, SIZE[0] * 4))
                    file.write(picture.tobytes("raw", "BGRX"))
                file.write(b"cut off")
            marks = [{"operation": "test", "commands": ["x"], "sent": 15_000_000},
                     {"operation": None, "commands": [], "sent": 10**12}]
            recording = analyze.Recording(path)
            self.assertEqual(len(recording.times), len(pictures))
            self.assertEqual(recording.image(0).tobytes(), pictures[0].tobytes())
            found = analyze.operations(recording, marks)[0]
            recording.file.close()
            return found

    def test_a_change_in_one_step_is_nothing(self):
        found = self.analyze(screen((0, 0, 160, 192, "red")), screen((160, 0, 160, 192, "red")))
        self.assertEqual((found["frames"], found["ms"]), ([1], [5.0]))
        self.assertFalse(found["intermediate"] or found["flash"] or found["flicker"] or found["stretched"])

    def test_background_where_neither_end_shows_it_is_a_flash(self):
        whole = screen((0, 0, 320, 192, "red"))
        found = self.analyze(whole, screen((0, 0, 160, 192, "red")), screen((0, 0, 320, 192, "blue")))
        self.assertEqual(found["flash"], {1: [[160, 0, 160, 192]]})
        self.assertEqual(found["intermediate"], [1])

    def test_going_back_is_flicker(self):
        red, blue = screen((0, 0, 320, 192, "red")), screen((0, 0, 320, 192, "red"), (0, 0, 64, 64, "blue"))
        found = self.analyze(red, blue, red)
        self.assertEqual(found["flicker"], {2: [[0, 0, 64, 64]]})

    def test_a_stretched_row_is_found(self):
        start = screen((0, 0, 160, 192, (30, 40, 60)))
        end = screen((0, 0, 160, 192, (30, 40, 60)), (160, 0, 160, 192, (60, 40, 30)))
        found = self.analyze(start, stripes(), end)
        self.assertEqual(found["stretched"], {1: [[160, 0, 160, 192]]})


if __name__ == "__main__":
    unittest.main()
