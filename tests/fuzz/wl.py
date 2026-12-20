"""A small Wayland client on the wire, with the standard library only. It speaks every protocol there is an XML file for:

    connection = Wayland(path)
    surface = connection.bind("wl_compositor").create_surface()
    surface.commit()

Requests are methods of the object, a `new_id` argument is left out and becomes the return value. Events go to the functions
in `object.on` (by name), else they are dropped. Nothing is answered or acknowledged behind the test's back.
"""
import collections
import functools
import glob
import os
import socket
import struct
import time
import xml.etree.ElementTree as ElementTree

FILES = ["/usr/share/wayland/wayland.xml", "/usr/share/wayland-protocols/stable/*/*.xml",
         "/usr/share/wayland-protocols/staging/*/*.xml", "/usr/share/wayland-protocols/unstable/*/*.xml",
         "/home/dev/.cargo/registry/src/*/wayland-protocols-wlr-*/wlr-protocols/unstable/*.xml",
         "/home/dev/.cargo/registry/src/*/wayland-protocols-misc-*/protocols/*.xml",
         "/home/dev/.cargo/registry/src/*/wayland-protocols-plasma-*/plasma-wayland-protocols/src/protocols/*.xml"]
# Version 5 of the shell had the same interface names in another meaning.
NOT = ("xdg-shell-unstable-v5", "fullscreen-shell", "tablet-unstable-v1", "text-input-unstable-v1", "input-method-unstable-v1")

Message = collections.namedtuple("Message", "name opcode args")


@functools.cache
def interfaces():
    """{interface: (requests, events)}, a message's arguments as (type, interface)."""
    found = {}
    for pattern in FILES:
        for path in sorted(glob.glob(pattern)):
            if any(n in path for n in NOT):
                continue
            for interface in ElementTree.parse(path).getroot().iter("interface"):
                kinds = []
                for kind in ("request", "event"):
                    messages = []
                    for i, m in enumerate(interface.findall(kind)):
                        messages.append(Message(m.get("name"), i, [(a.get("type"), a.get("interface")) for a in m.findall("arg")]))
                    kinds.append(messages)
                found.setdefault(interface.get("name"), ({m.name: m for m in kinds[0]}, kinds[1]))
    return found


class Object:
    def __init__(self, connection, number, interface, version):
        self.connection, self.number, self.interface, self.version = connection, number, interface, version
        self.requests, self.events = interfaces()[interface]
        self.on = {}
        connection.objects[number] = self

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        try:
            message = self.requests[name.rstrip("_")]
        except KeyError:
            raise AttributeError(f"{self.interface} has no request {name}") from None
        return functools.partial(self.connection.send, self, message)

    def __repr__(self):
        return f"{self.interface}#{self.number}"


class ProtocolError(Exception):
    pass


class Wayland:
    def __init__(self, path, timeout=10.0):
        self.sock = socket.socket(socket.AF_UNIX)
        end = time.monotonic() + timeout
        while True:
            try:
                self.sock.connect(path)
                break
            except OSError:
                if time.monotonic() > end:
                    raise
                time.sleep(0.01)
        self.sock.settimeout(timeout)
        self.out, self.fds_out = b"", []
        self.buffer, self.fds = b"", collections.deque()
        self.objects, self.last = {}, 1
        self.error = None
        self.display = Object(self, 1, "wl_display", 1)
        self.display.on = {"error": self._failed, "delete_id": lambda number: self.objects.pop(number, None)}
        self.globals = []
        self.registry = self.display.get_registry()
        self.registry.on["global"] = lambda number, interface, version: self.globals.append((number, interface, version))
        self.registry.on["global_remove"] = self._removed
        self.bound = {}
        self.roundtrip()

    def close(self):
        self.sock.close()

    def _failed(self, object_, code, text):
        self.error = f"{object_ and self.objects.get(object_)} code {code}: {text}"
        raise ProtocolError(self.error)

    def _removed(self, number):
        self.globals = [g for g in self.globals if g[0] != number]

    def bind(self, interface, version=99, new=False):
        """The global of this interface, bound once (or anew), None if there is none."""
        if interface in self.bound and not new:
            return self.bound[interface]
        for number, name, offered in self.globals:
            if name == interface:
                self.bound[interface] = self.bind_number(number, interface, min(version, offered))
                return self.bound[interface]
        return None

    def bind_number(self, number, interface, version):
        self.last += 1
        result = Object(self, self.last, interface, version)
        name = interface.encode() + b"\0"
        body = struct.pack("<II", number, len(name)) + name + bytes(-len(name) % 4) + struct.pack("<II", version, result.number)
        self.out += struct.pack("<IHH", self.registry.number, 0, 8 + len(body)) + body
        return result

    # ----- the wire -----

    def send(self, object_, message, *args):
        body, result, args = b"", None, list(args)
        for kind, interface in message.args:
            if kind == "new_id":
                self.last += 1
                result = Object(self, self.last, interface, object_.version)
                body += struct.pack("<I", result.number)
                continue
            value = args.pop(0)
            if kind in ("int", "uint"):
                body += struct.pack("<I", int(value) & 0xFFFFFFFF)
            elif kind == "fixed":
                body += struct.pack("<i", round(value * 256))
            elif kind == "object":
                body += struct.pack("<I", value.number if value is not None else 0)
            elif kind == "fd":
                self.fds_out.append(value)
            elif value is None:
                body += struct.pack("<I", 0)
            else:
                data = value if isinstance(value, bytes) else value.encode()
                data += b"\0" if kind == "string" else b""
                body += struct.pack("<I", len(data)) + data + bytes(-len(data) % 4)
        assert not args, f"{message.name}: too many arguments"
        self.out += struct.pack("<IHH", object_.number, message.opcode, 8 + len(body)) + body
        if len(self.out) > 32768 or len(self.fds_out) > 20:
            self.flush()
        return result

    def flush(self):
        out, fds, self.out, self.fds_out = self.out, self.fds_out, b"", []
        if out:
            sent = socket.send_fds(self.sock, [out], fds)
            self.sock.sendall(out[sent:])

    def dispatch(self, wait=0.0):
        """Handles what arrived; waits up to `wait` seconds for something. Returns whether there was anything."""
        self.flush()
        any_ = self._handle()
        self.sock.settimeout(wait if wait > 0 else 0.0)
        try:
            data, fds, _, _ = socket.recv_fds(self.sock, 65536, 28)
        except (BlockingIOError, TimeoutError):
            return any_
        finally:
            self.sock.settimeout(10)
        if not data:
            raise ConnectionError(f"the compositor closed the connection ({self.error})")
        self.buffer += data
        self.fds.extend(fds)
        return self._handle() or any_

    def _handle(self):
        any_ = False
        while len(self.buffer) >= 8:
            number, opcode, size = struct.unpack_from("<IHH", self.buffer)
            if len(self.buffer) < size:
                break
            body, self.buffer = self.buffer[8:size], self.buffer[size:]
            any_ = True
            object_ = self.objects.get(number)
            if object_ is None:
                continue
            message = object_.events[opcode]
            args = self._parse(message, body, object_)
            handler = object_.on.get(message.name)
            if handler:
                handler(*args)
            else:
                for (kind, _), value in zip(message.args, args):
                    if kind == "fd":
                        os.close(value)
        return any_

    def _parse(self, message, body, object_):
        at, args = 0, []
        for kind, interface in message.args:
            if kind == "fd":
                args.append(self.fds.popleft())
                continue
            value = struct.unpack_from("<i" if kind in ("int", "fixed") else "<I", body, at)[0]
            at += 4
            if kind == "fixed":
                value /= 256
            elif kind in ("string", "array"):
                data = body[at : at + value]
                at += value + -value % 4
                value = (data[:-1].decode(errors="replace") if value else None) if kind == "string" else data
            elif kind == "new_id":
                value = Object(self, value, interface, object_.version)
            args.append(value)
        return args

    def roundtrip(self, timeout=10.0):
        """The compositor has read every request so far, and its answers are handled."""
        done = []
        self.display.sync().on["done"] = lambda _: done.append(True)
        end = time.monotonic() + timeout
        while not done:
            self.dispatch(0.5)
            if time.monotonic() > end:
                raise TimeoutError("no answer from the compositor")

    def dispatch_until(self, condition, timeout=2.0):
        end = time.monotonic() + timeout
        while not condition():
            if time.monotonic() > end:
                return False
            self.dispatch(0.02)
        return True


class Buffer:
    """A shm buffer of one color, with an optional transparent margin around."""

    def __init__(self, connection, width, height, color, margin=0):
        self.width, self.height, self.free = width, height, False
        size = width * height * 4
        fd = os.memfd_create("buffer", os.MFD_CLOEXEC)
        pixel = struct.pack("<I", 0xFF000000 | color)
        if margin:
            row = bytes(4 * margin) + pixel * (width - 2 * margin) + bytes(4 * margin)
            empty = bytes(width * 4) * margin
            os.write(fd, empty + row * (height - 2 * margin) + empty)
        else:
            os.write(fd, pixel * (width * height))
        pool = connection.bind("wl_shm").create_pool(fd, size)
        self.wl = pool.create_buffer(0, width, height, width * 4, 0)
        pool.destroy()
        connection.flush()
        os.close(fd)

    def destroy(self):
        self.wl.destroy()


class Toplevel:
    """A well-behaved window: it draws itself in one color at every size it is asked for, within its limits.

    `size` is what it picks when it may choose. `margin` is the width of a transparent border for a shadow, which its window
    geometry leaves out."""

    def __init__(self, connection, app_id="window", title="window", color=0x808080, size=(300, 200), margin=0,
                 minimum=None, maximum=None, parent=None, fullscreen=False, draw=True):
        self.connection, self.color, self.size, self.margin = connection, color, size, margin
        self.minimum, self.maximum = minimum, maximum
        self.width = self.height = None
        self.asked, self.states, self.configures, self.closed = (0, 0), set(), 0, False
        self.draws, self.buffer, self.frames = draw, None, 0
        self.surface = connection.bind("wl_compositor").create_surface()
        self.shell = connection.bind("xdg_wm_base")
        self.shell.on["ping"] = self.shell.pong
        self.xdg = self.shell.get_xdg_surface(self.surface)
        self.xdg.on["configure"] = self._configured
        self.toplevel = self.xdg.get_toplevel()
        self.toplevel.on = {"configure": self._asked, "close": self._close}
        self.app_id, self.parent = app_id, parent
        self.describe(title)
        if fullscreen:
            self.toplevel.set_fullscreen(None)
        self.surface.commit()

    def describe(self, title):
        """Says what it is. Taking a window off the screen makes the compositor forget it."""
        self.title = title
        self.toplevel.set_title(title)
        self.toplevel.set_app_id(self.app_id)
        if self.parent:
            self.toplevel.set_parent(self.parent.toplevel)
        self.limits(self.minimum, self.maximum)

    def limits(self, minimum, maximum):
        self.minimum, self.maximum = minimum, maximum
        self.toplevel.set_min_size(*(minimum or (0, 0)))
        self.toplevel.set_max_size(*(maximum or (0, 0)))

    def _asked(self, width, height, states):
        self.asked = (width, height)
        self.states = set(struct.unpack(f"<{len(states) // 4}I", states))

    def _close(self):
        self.closed = True

    def _configured(self, serial):
        self.configures += 1
        self.serial = serial
        if self.draws:
            self.xdg.ack_configure(serial)
            self.draw()

    def draw(self):
        width, height = self.asked[0] or self.size[0], self.asked[1] or self.size[1]
        if self.minimum:
            width, height = max(width, self.minimum[0]), max(height, self.minimum[1])
        if self.maximum:
            width, height = min(width, self.maximum[0] or width), min(height, self.maximum[1] or height)
        if (width, height) != (self.width, self.height) or not self.buffer:
            self.width, self.height = width, height
            self.attach(Buffer(self.connection, width + 2 * self.margin, height + 2 * self.margin, self.color, self.margin))
            self.xdg.set_window_geometry(self.margin, self.margin, width, height)
        self.surface.commit()

    def attach(self, buffer):
        old, self.buffer = self.buffer, buffer
        self.surface.attach(buffer.wl, 0, 0)
        self.surface.damage(0, 0, buffer.width, buffer.height)
        if old:
            # The old one may still be on the screen: it goes when the compositor gives it back.
            old.wl.on["release"] = old.destroy

    def unmap(self):
        self.surface.attach(None, 0, 0)
        self.surface.commit()
        self.buffer = self.width = None

    def remap(self):
        self.describe(self.title)
        self.surface.commit()

    def destroy(self):
        self.toplevel.destroy()
        self.xdg.destroy()
        self.surface.destroy()
        if self.buffer:
            self.buffer.destroy()


class Popup:
    """A popup of `parent` at `anchor` (a rectangle in its window geometry)."""

    def __init__(self, connection, parent, anchor=(0, 0, 1, 1), size=(100, 80), color=0xFFFFFF, grab=None):
        self.connection, self.size, self.color, self.place, self.done = connection, size, color, None, False
        shell = connection.bind("xdg_wm_base")
        positioner = shell.create_positioner()
        positioner.set_size(*size)
        positioner.set_anchor_rect(*anchor)
        positioner.set_anchor(8)  # bottom right
        positioner.set_gravity(8)
        positioner.set_constraint_adjustment(1 | 2 | 4 | 8)
        self.surface = connection.bind("wl_compositor").create_surface()
        self.xdg = shell.get_xdg_surface(self.surface)
        self.xdg.on["configure"] = self._configured
        self.popup = self.xdg.get_popup(parent.xdg, positioner)
        self.popup.on = {"configure": self._asked, "popup_done": self._finished}
        positioner.destroy()
        if grab:
            self.popup.grab(*grab)
        self.surface.commit()

    def _asked(self, x, y, width, height):
        self.place = (x, y, width, height)

    def _finished(self):
        self.done = True

    def _configured(self, serial):
        self.xdg.ack_configure(serial)
        self.buffer = Buffer(self.connection, self.place[2], self.place[3], self.color)
        self.surface.attach(self.buffer.wl, 0, 0)
        self.surface.damage(0, 0, *self.place[2:])
        self.surface.commit()

    def destroy(self):
        self.popup.destroy()
        self.xdg.destroy()
        self.surface.destroy()


def screenshot(connection, output):
    """What an output (a bound `wl_output`) shows: width, height, stride and BGRA bytes, through wlr-screencopy."""
    frame = connection.bind("zwlr_screencopy_manager_v1").capture_output(0, output)
    got = {}
    frame.on = {"buffer": lambda fmt, w, h, stride: got.setdefault("buffer", (fmt, w, h, stride)),
                "buffer_done": lambda: got.setdefault("offered", True),
                "ready": lambda *_: got.setdefault("ready", True), "failed": lambda: got.setdefault("failed", True)}
    if not connection.dispatch_until(lambda: "offered" in got or "failed" in got, 5) or "failed" in got:
        raise OSError("the compositor offers no screenshot")
    fmt, width, height, stride = got["buffer"]
    fd = os.memfd_create("screenshot", os.MFD_CLOEXEC)
    os.ftruncate(fd, stride * height)
    pool = connection.bind("wl_shm").create_pool(fd, stride * height)
    buffer = pool.create_buffer(0, width, height, stride, fmt)
    frame.copy(buffer)
    if not connection.dispatch_until(lambda: "ready" in got or "failed" in got, 5) or "failed" in got:
        raise OSError("the screenshot failed")
    data = os.pread(fd, stride * height, 0)
    os.close(fd)
    buffer.destroy()
    pool.destroy()
    frame.destroy()
    return width, height, stride, data, fmt
