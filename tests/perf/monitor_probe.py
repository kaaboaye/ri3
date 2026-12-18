#!/usr/bin/env python3
"""Presses keys and watches a monitor, inside the virtual machine of tests/vm (as root). Started by monitor.py.

The keys come from a keyboard of its own (uinput), so the time of each press is known exactly. The monitor is one of
the kernel's vkms: it has a vblank like a real one, and the kernel tells for every frame a checksum (CRC) of the
picture it showed. Whoever draws (ri3 through KMS, Xorg into the front buffer, a compositor), the picture counts once
it is on the monitor.

    monitor_probe.py PLAN    PLAN: JSON, {"crtc": DEBUGFS_DIR, "card": DEVICE, "front": BOOL, "steps": [...]}
    steps: {"keys": "meta+j", "name": "focus", "quiet": 0.3}    measured (without "name": only waited for)
           {"sleep": 1.5}
Prints one JSON line per measured step: {"name", "first", "last", "frames", "rows"}: in ms from the press to the
vblank of the first and the last frame that changed (null if nothing changed), and when the top, middle and bottom row
of the monitor showed them. With "front", the picture on the monitor is drawn into directly (X without a compositor): a
row shows a change when scanning reaches it next, which is watched in that picture itself.
"""
import ctypes
import fcntl
import json
import mmap
import os
import random
import re
import struct
import sys
import threading
import time

# linux/input-event-codes.h
EV_SYN, EV_KEY = 0, 1
KEYS = {"esc": 1, "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9, "9": 10, "0": 11, "q": 16, "w": 17,
        "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25, "ret": 28, "ctrl": 29, "a": 30, "s": 31,
        "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38, "shift": 42, "z": 44, "x": 45, "c": 46, "v": 47,
        "b": 48, "n": 49, "m": 50, "alt": 56, "space": 57, "meta": 125}
# linux/uinput.h
UI_SET_EVBIT, UI_SET_KEYBIT, UI_DEV_SETUP, UI_DEV_CREATE, UI_DEV_DESTROY = 0x40045564, 0x40045565, 0x405C5503, 0x5501, 0x5502
# drm.h: DRM_IOCTL_WAIT_VBLANK, union drm_wait_vblank, _DRM_VBLANK_RELATIVE; DRM_IOCTL_MODE_GETFB2 and
# DRM_IOCTL_MODE_MAP_DUMB with struct drm_mode_fb_cmd2 and struct drm_mode_map_dumb
WAIT_VBLANK, RELATIVE = 0xC018643A, 1
GETFB2, FB_CMD2 = 0xC06864CE, "=5I4I4I4I4x4Q"
MAP_DUMB, MAP = 0xC01064B3, "=IIQ"


class Keyboard:
    def __init__(self):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_KEY)
        for code in KEYS.values():
            fcntl.ioctl(self.fd, UI_SET_KEYBIT, code)
        setup = struct.pack("=4H80sI", 0x03, 0x1234, 0x5678, 1, b"monitor probe keyboard", 0)
        fcntl.ioctl(self.fd, UI_DEV_SETUP, setup)
        fcntl.ioctl(self.fd, UI_DEV_CREATE)

    def send(self, code, down):
        """Returns when the kernel got it (CLOCK_MONOTONIC, ns): input events carry the time they were written."""
        at = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
        os.write(self.fd, struct.pack("=qqHHi", 0, 0, EV_KEY, code, down) + struct.pack("=qqHHi", 0, 0, EV_SYN, 0, 0))
        return at

    def press(self, combination):
        """Modifiers first, the key last; returns when the last key went down."""
        codes = [KEYS[k] for k in combination.split("+")]
        for code in codes:
            at = self.send(code, 1)
        time.sleep(0.02)
        for code in reversed(codes):
            self.send(code, 0)
        return at

    def close(self):
        fcntl.ioctl(self.fd, UI_DEV_DESTROY)
        os.close(self.fd)


class Monitor:
    """The checksum of every frame, and when it was on the monitor."""

    def __init__(self, crtc, card):
        with open(f"{crtc}/crc/control", "w") as control:
            control.write("auto")
        self.data = os.open(f"{crtc}/crc/data", os.O_RDONLY)
        self.frames = []  # (sequence, crc)
        self.delays = []  # How long after its vblank the checksum of a frame came, in ns.
        self.lock = threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()
        self.card = os.open(card, os.O_RDWR)
        self.pipe = int(re.search(r"crtc-(\d+)$", crtc).group(1))
        self.state = os.path.join(os.path.dirname(crtc), "state")
        # The rows of the picture and of the whole refresh, which includes the vertical blanking.
        mode = re.search(rf"crtc-{self.pipe}\n(?:\t.*\n)*?\tmode: .*", open(self.state).read())[0].split()
        self.rows, self.lines = int(mode[-6]), int(mode[-3])
        # The monitor's clock: one vblank, and the time between two.
        first = self.next_vblank()
        time.sleep(1)
        last = self.next_vblank()
        self.anchor = last
        self.period = (last[1] - first[1]) / (last[0] - first[0])

    def next_vblank(self):
        """Waits for the next vblank: its number and time. (Asking for the last one can give an old one.)"""
        request = bytearray(struct.pack("=IIQQ", RELATIVE | self.pipe << 1, 1, 0, 0))
        fcntl.ioctl(self.card, WAIT_VBLANK, request)
        _, sequence, seconds, microseconds = struct.unpack("=IIqq", request)
        return sequence, seconds * 1_000_000_000 + microseconds * 1000

    def read(self):
        rest = b""
        while True:
            rest += os.read(self.data, 4096).replace(b"\0", b"")
            *lines, rest = rest.split(b"\n")
            now = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
            with self.lock:
                for line in lines:
                    frame, crc = (int(v, 16) for v in line.split()[:2])
                    self.frames.append((frame, crc))
                    if hasattr(self, "anchor"):
                        self.delays.append(now - self.time_of(frame))
                self.lock.notify_all()

    def time_of(self, frame):
        """When a frame started on the monitor (ns). The CRC's frame number has 32 bits."""
        sequence, ns = self.anchor
        frame += (sequence - frame + (1 << 31)) // (1 << 32) * (1 << 32)
        return ns + (frame - sequence) * self.period

    def row_shows(self, at, row):
        """When the monitor shows a row next, from `at` on (ns): scanning goes from the top after each vblank."""
        sequence, ns = self.anchor
        offset = ns + row / self.lines * self.period
        return offset + -(-(at - offset) // self.period) * self.period

    def picture_at(self, at):
        """The checksum of the frame on the monitor at `at`."""
        with self.lock:
            while not self.frames or self.time_of(self.frames[-1][0]) < at:
                self.lock.wait()
            return next(crc for frame, crc in reversed(self.frames) if self.time_of(frame) <= at)

    def changes(self, since, quiet, limit=3.0):
        """When the picture changed after `since`: the frames that differ from the one before, once nothing changed
        for `quiet` seconds, or nothing at all for `limit`."""
        before = self.picture_at(since)
        with self.lock:
            del self.frames[:-120]
        while True:
            time.sleep(0.02)
            now = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
            with self.lock:
                # A checksum left from before the capture started can have any frame number.
                frames = [(at, crc) for f, crc in self.frames if since < (at := self.time_of(f)) < now + self.period]
            changes, last = [], before
            for at, crc in frames:
                if crc != last:
                    changes.append(at)
                last = crc
            seen = frames[-1][0] if frames else since
            if seen - max(changes, default=since) > (quiet if changes else limit) * 1e9:
                return changes


class FrontBuffer:
    """The picture the monitor shows, drawn into directly (X without a compositor): when it changed, to the 0.2 ms."""

    def __init__(self, monitor):
        state = open(monitor.state).read()
        fb = int(re.search(rf"\tcrtc=crtc-{monitor.pipe}\n\tfb=(\d+)", state)[1])
        request = bytearray(struct.pack(FB_CMD2, fb, *[0] * 20))
        fcntl.ioctl(monitor.card, GETFB2, request)
        _, width, height, _, _, handle, *rest = struct.unpack(FB_CMD2, request)
        pitch = rest[3]
        request = bytearray(struct.pack(MAP, handle, 0, 0))
        fcntl.ioctl(monitor.card, MAP_DUMB, request)
        offset = struct.unpack(MAP, request)[2]
        self.memory = mmap.mmap(monitor.card, pitch * height, mmap.MAP_SHARED, mmap.PROT_READ, offset=offset)
        self.rows = [slice(y * pitch, y * pitch + width * 4) for y in range(3, height, 8)]

    def look(self):
        return [self.memory[row] for row in self.rows]

    def start(self):
        self.watching, self.drawn = True, []
        self.thread = threading.Thread(target=self.watch)
        self.thread.start()

    def watch(self):
        picture = self.look()
        while self.watching:
            new = self.look()
            if new != picture:
                picture = new
                self.drawn.append(time.clock_gettime_ns(time.CLOCK_MONOTONIC))
            time.sleep(0.0001)

    def stop(self):
        """When it changed since `start`."""
        self.watching = False
        self.thread.join()
        return self.drawn


def main():
    plan = json.load(open(sys.argv[1]))
    keyboard = Keyboard()
    monitor = Monitor(plan["crtc"], plan["card"])
    front = FrontBuffer(monitor) if plan.get("front") else None
    time.sleep(0.5)  # Until the window manager has found the keyboard.
    try:
        for step in plan["steps"]:
            if "sleep" in step:
                time.sleep(step["sleep"])
                continue
            # A random moment within the monitor's refresh, so that all are equally likely.
            time.sleep(random.uniform(0, monitor.period / 1e9))
            if front:
                front.start()
            pressed = keyboard.press(step["keys"])
            changes = monitor.changes(pressed, step.get("quiet", 0.3), step.get("limit", 3.0))
            drawn = front.stop() if front else []
            if "name" not in step:
                continue
            ms = [(at - pressed) / 1e6 for at in changes]
            result = {"name": step["name"], "first": ms[0] if ms else None, "last": ms[-1] if ms else None,
                      "frames": len(ms)}
            # When the monitor shows the first and the last change at the top, in the middle and at the bottom of
            # the picture: drawn into the picture on the monitor, a row shows it when scanning reaches it next;
            # in a new frame, from the vblank on, row after row.
            if changes and (not front or drawn):
                rows = {"top": 0, "middle": monitor.rows // 2, "bottom": monitor.rows - 1}
                times = (drawn[0], drawn[-1]) if front else (changes[0], changes[-1])
                show = monitor.row_shows if front else lambda at, row: at + row / monitor.lines * monitor.period
                result["rows"] = {name: [(show(at, row) - pressed) / 1e6 for at in times] for name, row in rows.items()}
            print(json.dumps(result), flush=True)
        # vkms puts a frame together after its vblank. Until it is done, what is drawn into the picture on the monitor
        # (X without a compositor) can still make it into that frame, as on a real monitor into the rows below the
        # one being shown. If it takes longer than a refresh, it is behind and the times are wrong.
        delays = sorted(monitor.delays)
        late = sum(delay > monitor.period for delay in delays)
        print(json.dumps({"checksum_delay": delays[len(delays) // 2] / 1e6, "late_checksums": late / len(delays)}))
    finally:
        keyboard.close()


if __name__ == "__main__":
    main()
