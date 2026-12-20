"""A small X11 client on the wire, with the standard library only: windows of any kind, pointer and keyboard through XTEST.

It knows just what the tests need, does nothing behind their back, and an error of the server is only noted.
"""
import itertools
import socket
import struct
import time

ATOMS = {"PRIMARY": 1, "ATOM": 4, "CARDINAL": 6, "STRING": 31, "WINDOW": 33, "WM_HINTS": 35, "WM_NORMAL_HINTS": 40,
         "WM_SIZE_HINTS": 41, "WM_NAME": 39, "WM_CLASS": 67, "WM_TRANSIENT_FOR": 68}
KEY_PRESS, KEY_RELEASE, BUTTON_PRESS, BUTTON_RELEASE, MOTION = 2, 3, 4, 5, 6
ENTER, LEAVE, FOCUS_IN, FOCUS_OUT = 7, 8, 9, 10
UNMAP_NOTIFY, MAP_NOTIFY, CONFIGURE_NOTIFY, CLIENT_MESSAGE = 18, 19, 22, 33
STRUCTURE, FOCUS_CHANGE, ENTER_MASK, POINTER, KEYS = 1 << 17, 1 << 21, 3 << 4, 0xC | 1 << 6, 3


def pad(data):
    return data + bytes(-len(data) % 4)


class X11:
    def __init__(self, display, timeout=10.0):
        number = int(str(display).lstrip(":").split(".")[0])
        end = time.monotonic() + timeout
        while True:
            self.sock = socket.socket(socket.AF_UNIX)
            try:
                self.sock.connect(f"/tmp/.X11-unix/X{number}")
                break
            except OSError:
                self.sock.close()
                if time.monotonic() > end:
                    raise
                time.sleep(0.01)
        self.sock.settimeout(timeout)
        self.buffer = b""
        self.sequence = 0
        self.replies, self.events, self.errors = {}, [], []
        self.sock.sendall(struct.pack("<BxHHHHxx", 0x6C, 11, 0, 0, 0))
        status, _, _, _, length = struct.unpack("<BBHHH", self._read(8))
        body = self._read(length * 4)
        if status != 1:
            raise OSError(f"X server refused: {body!r}")
        _, self.base, self.mask, _, vendor, _, _, formats = struct.unpack("<IIIIHHBB", body[:22])
        root = 32 + len(pad(bytes(vendor))) + formats * 8
        self.root = struct.unpack_from("<I", body, root)[0]
        self.width, self.height = struct.unpack_from("<HH", body, root + 20)
        self.ids = itertools.count(1)
        self.atoms = dict(ATOMS)
        self.xtest = None

    def close(self):
        self.sock.close()

    # ----- the wire -----

    def _read(self, size):
        while len(self.buffer) < size:
            data = self.sock.recv(65536)
            if not data:
                raise ConnectionError("the X server closed the connection")
            self.buffer += data
        data, self.buffer = self.buffer[:size], self.buffer[size:]
        return data

    def request(self, opcode, data=0, body=b""):
        body = pad(body)
        self.sequence = (self.sequence + 1) & 0xFFFF
        self.sock.sendall(struct.pack("<BBH", opcode, data, 1 + len(body) // 4) + body)
        return self.sequence

    def _next(self):
        packet = self._read(32)
        kind = packet[0]
        sequence = struct.unpack_from("<H", packet, 2)[0]
        if kind == 1:
            self.replies[sequence] = packet + self._read(struct.unpack_from("<I", packet, 4)[0] * 4)
        elif kind == 0:
            self.replies[sequence] = None
            self.errors.append((packet[1], packet[10]))
        else:
            if kind & 127 == 35:
                packet += self._read(struct.unpack_from("<I", packet, 4)[0] * 4)
            self.events.append(packet)

    def reply(self, sequence):
        while sequence not in self.replies:
            self._next()
        return self.replies.pop(sequence)

    def sync(self):
        """The server has done everything asked so far, and its events are here."""
        self.reply(self.request(43))

    def poll(self):
        """Takes in what the server sent without waiting."""
        self.sync()
        events, self.events = self.events, []
        return events

    def wait_event(self, matches, timeout=2.0):
        end = time.monotonic() + timeout
        while True:
            self.sync()
            for i, event in enumerate(self.events):
                if matches(event):
                    return self.events.pop(i)
            if time.monotonic() > end:
                return None
            time.sleep(0.001)

    def atom(self, name):
        if name not in self.atoms:
            raw = name.encode()
            reply = self.reply(self.request(16, 0, struct.pack("<Hxx", len(raw)) + raw))
            self.atoms[name] = struct.unpack_from("<I", reply, 8)[0]
        return self.atoms[name]

    # ----- windows -----

    def create(self, x=0, y=0, width=100, height=100, override=False, color=None, parent=None, events=None, xid=None):
        window = xid if xid is not None else self.base | next(self.ids)
        values, mask = b"", 0
        if color is not None:
            mask |= 1 << 1
            values += struct.pack("<I", color)
        if override:
            mask |= 1 << 9
            values += struct.pack("<I", 1)
        mask |= 1 << 11
        events = STRUCTURE | FOCUS_CHANGE | ENTER_MASK | POINTER | KEYS if events is None else events
        values += struct.pack("<I", events)
        body = struct.pack("<IIhhHHHHII", window, parent or self.root, x, y, max(width, 1), max(height, 1), 0, 1, 0, mask)
        self.request(1, 0, body + values)
        return window

    def property(self, window, name, kind, fmt, data):
        count = len(data) // (fmt // 8)
        self.request(18, 0, struct.pack("<IIIBxxxI", window, self.atom(name), self.atom(kind), fmt, count) + data)

    def delete_property(self, window, name):
        self.request(19, 0, struct.pack("<II", window, self.atom(name)))

    def get_property(self, window, name):
        """The values of a property of 32-bit numbers, None without it."""
        reply = self.reply(self.request(20, 0, struct.pack("<IIIII", window, self.atom(name), 0, 0, 1024)))
        if not reply or not reply[1]:
            return None
        count = struct.unpack_from("<I", reply, 16)[0]
        return list(struct.unpack_from(f"<{count}I", reply, 32)) if reply[1] == 32 else reply[32 : 32 + count]

    def text(self, window, name, value, kind="UTF8_STRING"):
        self.property(window, name, kind, 8, value.encode())

    def atoms_property(self, window, name, values):
        self.property(window, name, "ATOM", 32, struct.pack(f"<{len(values)}I", *(self.atom(v) for v in values)))

    def numbers(self, window, name, kind, *values):
        self.property(window, name, kind, 32, struct.pack(f"<{len(values)}I", *(v & 0xFFFFFFFF for v in values)))

    def size_hints(self, window, minimum=None, maximum=None, base=None, increment=None, aspect=None, place=None):
        """`place` is x, y, width and height as the user asked for them."""
        flags, values = 0, [0] * 18
        if place:
            flags |= 1 | 2
            values[1:5] = place
        for bit, at, pair in ((4, 5, minimum), (5, 7, maximum), (6, 9, increment), (8, 15, base)):
            if pair:
                flags |= 1 << bit
                values[at], values[at + 1] = pair
        if aspect:
            flags |= 1 << 7
            values[11:15] = [*aspect, *aspect]
        values[0] = flags
        self.numbers(window, "WM_NORMAL_HINTS", "WM_SIZE_HINTS", *values)

    def urgent(self, window, on):
        self.numbers(window, "WM_HINTS", "WM_HINTS", (1 << 8 if on else 0) | 1, 1, 0, 0, 0, 0, 0, 0, 0)

    def map(self, window):
        self.request(8, 0, struct.pack("<I", window))

    def unmap(self, window):
        self.request(10, 0, struct.pack("<I", window))

    def withdraw(self, window):
        """Unmaps a window the way toolkits do: the message is for a window manager that has it unmapped already."""
        self.unmap(window)
        # An event is 32 bytes: a shorter one makes the request too short, and the server drops it (BadLength).
        event = struct.pack("<BxHIIB19x", UNMAP_NOTIFY, 0, self.root, window, 0)
        self.request(25, 0, struct.pack("<II", self.root, 1 << 19 | 1 << 20) + event)

    def destroy(self, window):
        self.request(4, 0, struct.pack("<I", window))

    def configure(self, window, x=None, y=None, width=None, height=None):
        mask, values = 0, b""
        for bit, value in enumerate((x, y, width, height)):
            if value is not None:
                mask |= 1 << bit
                values += struct.pack("<i", value)
        self.request(12, 0, struct.pack("<IHxx", window, mask) + values)

    def geometry(self, window):
        """x, y, width, height in the root window, None if it is gone."""
        size = self.reply(self.request(14, 0, struct.pack("<I", window)))
        place = self.reply(self.request(40, 0, struct.pack("<IIhh", window, self.root, 0, 0)))
        if not size or not place:
            return None
        return (*struct.unpack_from("<hh", place, 12), *struct.unpack_from("<HH", size, 16))

    def message(self, window, kind, *data, to_root=True):
        """A client message about `window`, as EWMH wants them (to the window manager)."""
        values = [v & 0xFFFFFFFF for v in (*data, 0, 0, 0, 0, 0)[:5]]
        event = struct.pack("<BBHII5I", CLIENT_MESSAGE, 32, 0, window, self.atom(kind), *values)
        target, mask = (self.root, 1 << 19 | 1 << 20) if to_root else (window, 0)
        self.request(25, 0, struct.pack("<II", target, mask) + event)

    # ----- input (XTEST) -----

    def fake(self, kind, detail=0, x=0, y=0):
        if self.xtest is None:
            name = b"XTEST"
            reply = self.reply(self.request(98, 0, struct.pack("<Hxx", len(name)) + name))
            self.xtest = reply[9]
        body = struct.pack("<BBxxII8xhh7xB", kind, detail, 0, self.root if kind == MOTION else 0, x, y, 0)
        self.request(self.xtest, 2, body)

    def pointer(self, x, y):
        self.fake(MOTION, 0, x, y)

    def button(self, number, down):
        self.fake(BUTTON_PRESS if down else BUTTON_RELEASE, number)

    def key(self, code, down):
        self.fake(KEY_PRESS if down else KEY_RELEASE, code)

    # ----- monitors (RandR 1.5) -----

    def _randr(self):
        if getattr(self, "randr", None) is None:
            name = b"RANDR"
            reply = self.reply(self.request(98, 0, struct.pack("<Hxx", len(name)) + name))
            if not reply or not reply[8]:
                raise OSError("no RandR")
            self.randr = reply[9]
            self.reply(self.request(self.randr, 0, struct.pack("<II", 1, 6)))
        return self.randr

    def set_monitor(self, name, x, y, width, height, primary=False):
        """Adds a monitor (RRSetMonitor), or changes the one of that name, without an output under it."""
        body = struct.pack("<IIBBHhhHHII", self.root, self.atom(name), primary, 0, 0, x, y, width, height,
                           width * 254 // 960, height * 254 // 960)
        self.request(self._randr(), 43, body)
        self.sync()

    def delete_monitor(self, name):
        self.request(self._randr(), 44, struct.pack("<II", self.root, self.atom(name)))
        self.sync()

    def screen_off(self):
        """Turns off every CRTC, so that the X server makes no monitor of its own for the screen."""
        randr = self._randr()
        reply = self.reply(self.request(randr, 25, struct.pack("<I", self.root)))  # GetScreenResourcesCurrent
        _, config_time, crtcs = struct.unpack_from("<IIH", reply, 8)
        for i in range(crtcs):
            crtc = struct.unpack_from("<I", reply, 32 + 4 * i)[0]
            self.reply(self.request(randr, 21, struct.pack("<IIIhhIHxx", crtc, 0, config_time, 0, 0, 0, 1)))

    def monitors(self):
        """(name, x, y, width, height) of every monitor."""
        reply = self.reply(self.request(self._randr(), 42, struct.pack("<IBxxx", self.root, 1)))
        count = struct.unpack_from("<I", reply, 12)[0]
        at, found = 32, []
        for _ in range(count):
            atom, _, _, outputs, x, y, width, height = struct.unpack_from("<IBBHhhHH", reply, at)
            raw = self.reply(self.request(17, 0, struct.pack("<I", atom)))
            length = struct.unpack_from("<H", raw, 8)[0]
            found.append((raw[32 : 32 + length].decode(), x, y, width, height))
            at += 24 + 4 * outputs
        return found

    def screen_size(self, width, height):
        """Changes the size of the screen (RRSetScreenSize), within what the server allows."""
        body = struct.pack("<IHHII", self.root, width, height, width * 254 // 960, height * 254 // 960)
        self.request(self._randr(), 7, body)
        self.sync()
