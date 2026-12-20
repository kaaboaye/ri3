"""The real i3 (on Xvfb) and ri3 (headless) behind one interface: commands, IPC messages and events, and windows that behave
the same on both. `Session.settle` returns when everything a step caused has happened."""
import itertools
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import time

from wl import ProtocolError, Toplevel, Wayland
from x11 import CLIENT_MESSAGE, X11

RI3 = os.environ.get("RI3_FUZZ_BIN", "/src/target/debug")
MAGIC = b"i3-ipc"
COMMAND, WORKSPACES, SUBSCRIBE, OUTPUTS, TREE, MARKS, BAR_CONFIG, VERSION, MODES, CONFIG, TICK, SYNC, MODE = range(13)
EVENTS = ["workspace", "output", "mode", "window", "barconfig_update", "binding", "shutdown", "tick"]
TYPES = {"normal": "_NET_WM_WINDOW_TYPE_NORMAL", "dialog": "_NET_WM_WINDOW_TYPE_DIALOG",
         "utility": "_NET_WM_WINDOW_TYPE_UTILITY", "toolbar": "_NET_WM_WINDOW_TYPE_TOOLBAR",
         "splash": "_NET_WM_WINDOW_TYPE_SPLASH", "menu": "_NET_WM_WINDOW_TYPE_MENU",
         "notification": "_NET_WM_WINDOW_TYPE_NOTIFICATION"}


class Died(Exception):
    """The window manager ended or stopped answering."""

    def __init__(self, message, wm=None):
        super().__init__(message)
        self.wm = wm


class Ipc:
    def __init__(self, path, timeout=15.0):
        self.wm = "i3" if "/i3/" in path else ("ri3" if "/ri3/" in path else None)
        end = time.monotonic() + timeout
        while True:
            self.sock = socket.socket(socket.AF_UNIX)
            try:
                self.sock.connect(path)
                break
            except OSError:
                self.sock.close()
                if time.monotonic() > end:
                    raise Died(f"no IPC socket at {path}", wm=self.wm) from None
                time.sleep(0.01)
        self.sock.settimeout(10)

    def send(self, kind, payload=""):
        data = payload.encode()
        self.sock.sendall(MAGIC + struct.pack("<II", len(data), kind) + data)

    def receive(self):
        header = self._read(14)
        length, kind = struct.unpack("<II", header[6:])
        return kind, json.loads(self._read(length))

    def _read(self, size):
        data = b""
        while len(data) < size:
            try:
                part = self.sock.recv(size - len(data))
            except TimeoutError:
                raise Died("no answer over IPC for 10 seconds", wm=self.wm) from None
            except OSError as err:
                raise Died(str(err), wm=self.wm) from None
            if not part:
                raise Died("the IPC connection was closed", wm=self.wm)
            data += part
        return data

    def ask(self, kind, payload=""):
        try:
            self.send(kind, payload)
        except OSError as err:
            raise Died(str(err), wm=self.wm) from None
        return self.receive()[1]


class XWindow:
    """An X11 window as `spec` describes it (see generate.py)."""

    def __init__(self, connection, spec, parent):
        self.x, self.spec, self.gone = connection, spec, False
        x, y = spec.get("pos") or (0, 0)
        width, height = spec["size"]
        self.id = connection.create(x, y, width, height, color=spec.get("color", 0x808080))
        connection.text(self.id, "_NET_WM_NAME", spec["name"])
        connection.text(self.id, "WM_NAME", spec["name"], "STRING")
        connection.text(self.id, "WM_CLASS", f"{spec.get('instance', spec['class'])}\0{spec['class']}\0", "STRING")
        connection.atoms_property(self.id, "WM_PROTOCOLS", ["WM_DELETE_WINDOW"])
        if "type" in spec:
            connection.atoms_property(self.id, "_NET_WM_WINDOW_TYPE", [TYPES[spec["type"]]])
        if "role" in spec:
            connection.text(self.id, "WM_WINDOW_ROLE", spec["role"], "STRING")
        if spec.get("fixed"):
            connection.size_hints(self.id, spec["size"], spec["size"])
        elif any(k in spec for k in ("min", "max", "increment", "pos")):
            connection.size_hints(self.id, spec.get("min"), spec.get("max"), increment=spec.get("increment"),
                                  place=(x, y, width, height) if "pos" in spec else None)
        if parent:
            connection.numbers(self.id, "WM_TRANSIENT_FOR", "WINDOW", parent.id)
        if spec.get("urgent"):
            connection.urgent(self.id, True)
        if spec.get("fullscreen"):
            connection.atoms_property(self.id, "_NET_WM_STATE", ["_NET_WM_STATE_FULLSCREEN"])
        connection.map(self.id)

    def pump(self):
        """Does what the window manager asked for. Returns whether there was anything."""
        delete = self.x.atom("WM_DELETE_WINDOW")
        for event in self.x.poll():
            if event[0] & 127 == CLIENT_MESSAGE:
                window, _, what = struct.unpack_from("<III", event, 4)
                owner = self.x.windows.get(window)
                if what == delete and owner and not owner.gone:
                    owner.destroy()
        return False

    def destroy(self):
        self.gone = True
        self.x.destroy(self.id)

    def title(self, text):
        self.x.text(self.id, "_NET_WM_NAME", text)

    def urgent(self, on):
        self.x.urgent(self.id, on)

    def fullscreen(self, on):
        self.x.message(self.id, "_NET_WM_STATE", int(on), self.x.atom("_NET_WM_STATE_FULLSCREEN"))

    def unmap(self):
        self.x.withdraw(self.id)

    def remap(self):
        self.x.map(self.id)


class WlWindow:
    def __init__(self, connection, spec, parent):
        self.connection, self.spec, self.gone = connection, spec, False
        size = spec["size"]
        fixed = spec.get("fixed")
        self.top = Toplevel(connection, spec["class"], spec["name"], spec.get("color", 0x808080), size, spec.get("margin", 0),
                            size if fixed else spec.get("min"), size if fixed else spec.get("max"),
                            parent.top if parent else None, spec.get("fullscreen", False))
        connection.windows = [*getattr(connection, "windows", []), self]

    def pump(self):
        """Like an X11 app: everything its connection got, for all its windows (a dialog closes with its window's turn,
        so several closes come in the same order as from X11 apps)."""
        before = self.top.configures
        self.connection.roundtrip()
        closed = False
        for window in self.connection.windows:
            if window.top.closed and not window.gone:
                window.destroy()
                closed = True
        return closed or self.top.configures != before

    def destroy(self):
        self.gone = True
        self.top.destroy()
        self.connection.roundtrip()

    def title(self, text):
        self.top.title = text
        self.top.toplevel.set_title(text)

    def urgent(self, on):
        pass

    def fullscreen(self, on):
        if on:
            self.top.toplevel.set_fullscreen(None)
        else:
            self.top.toplevel.unset_fullscreen()

    def unmap(self):
        if self.top.buffer:
            self.top.unmap()

    def remap(self):
        if not self.top.buffer:
            self.top.remap()


class Session:
    """What both window managers share. Windows are known by the names the test gives them."""

    def __init__(self, directory, config, outputs):
        self.directory = directory
        os.makedirs(directory, exist_ok=True)
        self.socket = f"{directory}/ipc"
        self.config, self.outputs = f"{directory}/config", outputs
        self.windows, self.clients, self.parents = {}, {}, {}
        self.process = self.ipc = self.events = None
        self.ticks = 0
        self.write_config(config)

    def text(self, line):
        """Puts this window manager's names of the outputs into a command or config line."""
        for i, name in enumerate(self.output_names()):
            line = line.replace(f"{{out{i}}}", name)
        return line

    def write_config(self, lines):
        with open(self.config, "w") as file:
            file.write("\n".join(self.text(line) for line in [*self.own_config(), *lines]) + "\n")

    def connect(self):
        self.ipc = Ipc(self.socket)
        self.events = Ipc(self.socket)
        if self.events.ask(SUBSCRIBE, json.dumps(EVENTS)) != {"success": True}:
            raise Died("cannot subscribe")
        self.events.receive()  # the first tick

    def command(self, text):
        return self.ipc.ask(COMMAND, self.text(text))

    def take_events(self):
        """Everything that happened since the last call."""
        self.ticks += 1
        self.ipc.ask(TICK, str(self.ticks))
        found = []
        while True:
            kind, event = self.events.receive()
            if kind == 1 << 31 | 7:
                if event.get("payload") == str(self.ticks):
                    return found
            else:
                found.append((EVENTS[kind & 127], event))

    def client_for(self, spec):
        """An app is one connection: dialogs belong to their parent's."""
        parent = self.windows.get(spec.get("transient"))
        if parent and not parent.gone:
            return self.clients[parent.spec["name"]], parent
        return self.new_client(), None

    def open(self, spec):
        name = spec["name"]
        if name in self.windows:
            return
        client, parent = self.client_for(spec)
        self.clients[name] = client
        self.windows[name] = self.make_window(client, spec, parent)
        self.opened(self.windows[name])

    def on_window(self, name, action, *args):
        window = self.windows.get(name)
        if window and not window.gone:
            getattr(window, action)(*args)
            self.flushed(window)

    def pump(self):
        again = False
        for name, window in list(self.windows.items()):
            if window.gone:
                continue
            try:
                again |= window.pump()
            except (ConnectionError, OSError, ProtocolError) as err:
                # `kill client`, or the window manager is gone.
                if isinstance(err, ProtocolError):
                    raise Died(f"protocol error for {name}: {err}") from None
                window.gone = True
        return again

    def stop(self):
        for client in self.clients.values():
            try:
                client.close()
            except OSError:
                pass
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()

    def x_window(self, client, spec, parent):
        window = XWindow(client, spec, parent)
        client.windows = getattr(client, "windows", {})
        client.windows[window.id] = window
        return window


class Xvfb:
    def __init__(self, width, height):
        # Not -displayfd: such a server has no lock file, and the next Xwayland takes its display away.
        for number in itertools.count(100):
            try:
                self.claim = f"/tmp/ri3-fuzz-display-{number}"
                os.close(os.open(self.claim, os.O_CREAT | os.O_EXCL))
                break
            except FileExistsError:
                continue
        self.display = f":{number}"
        self.process = subprocess.Popen(
            ["Xvfb", self.display, "-screen", "0", f"{width}x{height}x24", "-noreset", "-nolisten", "tcp"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def stop(self):
        self.process.terminate()
        try:
            self.process.wait(5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        os.unlink(self.claim)


class I3(Session):
    name = "i3"

    def __init__(self, directory, config, outputs, like_wayland=False, monitors=None, screen=None):
        """`like_wayland`: windows say about themselves what Wayland ones can say. `monitors`: the names of RandR 1.5
        monitors, one for each output, instead of `fake-outputs`, so that tests can plug in and unplug them
        (`X11.set_monitor`); `outputs` are then the ones there at the start, and the screen is as large as `monitors`
        are together, or `screen` ([width, height, x, y] each) if given."""
        self.monitors = monitors
        super().__init__(directory, config, outputs)
        self.like_wayland = like_wayland
        everywhere = list(screen or (monitors or {}).values()) + list(outputs)
        self.xvfb = Xvfb(max(x + w for w, _, x, _ in everywhere), max(y + h for _, h, _, y in everywhere))
        self.display = self.xvfb.display
        self.sync_client = X11(self.display)
        self.sync_client.pointer(*POINTER)
        self.sync_window = self.sync_client.create(override=True)
        self.sync_client.sync()
        if monitors:
            self.sync_client.screen_off()
            for name, (w, h, x, y) in zip(self.output_names(), outputs):
                self.sync_client.set_monitor(name, x, y, w, h)
            # As xrandr makes it: as large as the monitors reach.
            self.sync_client.screen_size(max(x + w for w, _, x, _ in outputs), max(y + h for _, h, _, y in outputs))
        env = {**os.environ, "DISPLAY": self.display, "XDG_RUNTIME_DIR": directory}
        env.pop("I3SOCK", None)
        with open(f"{directory}/log", "w") as log:
            # RI3_FUZZ_I3_DEBUG=1 (with RI3_FUZZ_KEEP=1): i3's debug log too, to see why it did something.
            debug = ["-d", "all"] if os.environ.get("RI3_FUZZ_I3_DEBUG") else []
            self.process = subprocess.Popen(["i3", "-c", self.config, "-V", *debug], env=env, stdout=log, stderr=log)
        self.connect()
        # i3 warps the pointer at its start to an output a workspace was moved to while the outputs came up
        # (workspace_show, i3/src/workspace.c:557-560), after it chose the focused output by where the pointer was
        # (main.c:990-1008): the pointer is then on another output than the focus. Both start with it in the corner.
        self.sync_client.pointer(*POINTER)
        self.sync_client.sync()
        self.settle()

    def output_names(self):
        return list(self.monitors) if self.monitors else [f"fake-{i}" for i in range(len(self.outputs))]

    def own_config(self):
        if self.monitors:
            return ["# i3 config file (v4)", f"ipc-socket {self.socket}"]
        # The first one is the primary output, as in ri3.
        places = [f"{w}x{h}+{x}+{y}{'' if i else 'P'}" for i, (w, h, x, y) in enumerate(self.outputs)]
        return ["# i3 config file (v4)", f"fake-outputs {','.join(places)}", f"ipc-socket {self.socket}"]

    def new_client(self):
        return X11(self.display)

    def make_window(self, client, spec, parent):
        if self.like_wayland:
            spec = {**spec, "type": "dialog" if parent else "normal"}
        return self.x_window(client, spec, parent)

    def opened(self, window):
        window.x.sync()
        self.settle()

    flushed = opened

    def sync(self):
        """i3 has handled every X event so far (what its own tests do)."""
        self.ticks += 1
        x, number = self.sync_client, self.ticks & 0xFFFF
        x.message(x.root, "I3_SYNC", self.sync_window, number)
        kind = x.atom("I3_SYNC")
        answered = x.wait_event(lambda e: e[0] & 127 == CLIENT_MESSAGE and struct.unpack_from("<III", e, 8)[0::2] == (kind, number), 10)
        if not answered:
            raise Died("i3 does not answer")

    def settle(self):
        self.sync()
        self.pump()
        self.sync()

    def restart(self):
        self.command("restart")
        self.ipc.sock.close()
        self.events.sock.close()
        self.connect()
        self.settle()

    def stop(self):
        super().stop()
        self.sync_client.close()
        self.xvfb.stop()


class Ri3(Session):
    name = "ri3"

    def __init__(self, directory, config, outputs, x11=False, keeper=False, agent=False, program=None, env=None, backend="headless"):
        super().__init__(directory, config, outputs)
        self.x11 = x11
        info = f"{directory}/environment"
        arguments = [f"{RI3}/{program or ('ri3-session' if keeper else 'ri3')}", "--backend", backend, "--headless-outputs",
                     ",".join(f"{w}x{h}" for w, h, _, _ in outputs), "-c", self.config, "--ipc-socket", self.socket,
                     "--exec", f"env >{info}.new; mv {info}.new {info}"]
        arguments += [] if x11 else ["--no-xwayland"]
        arguments += ["--agent", "fuzz"] if agent else []
        # Waiting for apps makes no difference to the tree; a shorter limit shows hangs.
        env = {**os.environ, "XDG_RUNTIME_DIR": directory, "RUST_BACKTRACE": "1", **(env or {})}
        for name in ("WAYLAND_DISPLAY", "DISPLAY", "I3SOCK"):
            env.pop(name, None)
        with open(f"{directory}/log", "w") as log:
            self.process = subprocess.Popen(arguments, env=env, stdout=log, stderr=log, start_new_session=True)
        self.connect()
        end = time.monotonic() + 10
        while not os.path.exists(info):
            if time.monotonic() > end:
                raise Died("ri3 started nothing")
            time.sleep(0.005)
        self.environment = dict(line.split("=", 1) for line in open(info).read().splitlines() if "=" in line)
        self.wayland = f"{directory}/{self.environment['WAYLAND_DISPLAY']}"

    def output_names(self):
        return [f"HEADLESS-{i + 1}" for i in range(len(self.outputs))]

    def own_config(self):
        return [f"output HEADLESS-{i + 1} position {x} {y}" for i, (_, _, x, y) in enumerate(self.outputs)]

    def new_client(self):
        return X11(self.environment["DISPLAY"]) if self.x11 else Wayland(self.wayland)

    def make_window(self, client, spec, parent):
        return self.x_window(client, spec, parent) if self.x11 else WlWindow(client, spec, parent)

    def wait(self, condition, timeout=2.0):
        end = time.monotonic() + timeout
        while not condition():
            if time.monotonic() > end:
                return False
            time.sleep(0.002)
        return True

    def names(self):
        found = set()

        def walk(node):
            if node.get("window_type"):
                found.add(node["name"])
                found.add(node["window"])
            for child in node["nodes"] + node["floating_nodes"]:
                walk(child)
        walk(self.ipc.ask(TREE))
        return found

    def opened(self, window):
        if self.x11:
            window.x.sync()
            self.wait(lambda: window.id in self.names())
        self.settle()

    def flushed(self, window):
        if not self.x11:
            window.connection.roundtrip()
        if self.x11:
            window.x.sync()
            if window.gone:
                self.wait(lambda: window.id not in self.names())
            else:
                # Nothing tells when Xwayland has passed a message on and ri3 has read it.
                time.sleep(0.03)
        self.settle()

    def settle(self):
        if self.x11:
            before = {w.id for w in self.windows.values() if not w.gone}
            self.pump()
            closed = before - {w.id for w in self.windows.values() if not w.gone}
            if closed:
                self.wait(lambda: not closed & self.names())
            return
        for _ in range(20):
            if not self.pump():
                return

    def restart(self):
        old = self.ipc.sock
        log_pos = len(self.log())
        expected_x11 = sum(1 for w in self.windows.values() if not w.gone) if self.x11 else 0
        self.command("restart")
        # Wait for the old ri3 to close its IPC connection before connecting to the successor.
        try:
            while old.recv(4096):
                pass
        except OSError:
            pass
        old.close()
        self.events.sock.close()
        self.connect()
        if expected_x11:
            self.wait(lambda: self.log()[log_pos:].count("a window is back") >= expected_x11, timeout=5.0)
        self.settle()

    def stop(self):
        super().stop()
        # Xwayland and whatever else it started.
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except (ProcessLookupError, AttributeError):
            pass

    def log(self):
        return open(f"{self.directory}/log", errors="replace").read()


# Where the pointer is at the start: in a corner, so that windows opening under it do not matter.
POINTER = (0, 0)


def new_directory(prefix="ri3-fuzz-"):
    return tempfile.mkdtemp(prefix=prefix, dir="/tmp")


def remove_directory(path):
    shutil.rmtree(path, ignore_errors=True)
