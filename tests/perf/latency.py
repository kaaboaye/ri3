#!/usr/bin/env python3
"""How quickly i3 and ri3 answer the same commands with the same programs on the screen. See README.md.

    ./dev cargo build --release --workspace --bins
    ./dev tests/perf/latency.py [--rounds N] [--load] [--clients fast,xfce4,slow] [--only i3|ri3] [--before DIR]
    ./dev tests/perf/latency.py --backend headless-gpu --only ri3     ri3 drawn by the GPU, by ri3's own account
    latency.py --here                                                 the ri3 this runs in (opens windows!)
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import mmap
import os
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time

import baseline
import cpu

HERE = os.path.dirname(os.path.abspath(__file__))
# Equal shares of the machine, so all can be measured side by side under the same conditions: the processors of the
# window manager and its clients, and the one that watches. "before" is another build of ri3 (--before).
PROCESSORS = {"i3": ("0-3", 12), "ri3": ("4-7", 13), "before": ("8-11", 14)}
BUSY_LOOPS = 6
CONFIG = """
font pango:DejaVu Sans Mono 10
focus_follows_mouse no
default_border normal 2
"""
RUN_COMMAND, GET_TREE, TIMINGS = 0, 4, 0x7269_0020

# What is on the screen: the windows side by side, the last one with the focus, which is the one that is moved around.
# `open` is the program started for "open". (title, i3's command, ri3's command); {text} fills a terminal.
FOOT = ("xterm -e {text}", "foot {text}")
XFCE4 = ("xfce4-terminal -x {text}",) * 2
SLOW = (f"{HERE}/slow_client.py",) * 2
XTERM = ("xterm -e {text}",) * 2
# A session bus of its own, or the second window would be a request to the first one to show itself.
GTK = ("dbus-run-session -- gtk3-demo",) * 2
CLIENTS = {
    "fast": ("terminals that draw at once (foot on ri3, xterm on i3)", [FOOT, FOOT], FOOT, 0.12),
    "xfce4": ("xfce4-terminal", [XFCE4, XFCE4], XFCE4, 0.15),
    "slow": ("a terminal next to a window that needs 150 ms to draw", [SLOW, FOOT], FOOT, 0.35),
    "x11": ("xterm (on ri3 through Xwayland) next to a terminal", [FOOT, XTERM], XTERM, 0.12),
    "gtk": ("gtk3-demo (GTK 3, on i3 through X11) next to a terminal", [FOOT, GTK], FOOT, 0.35),
    "chromium": ("a terminal next to Chromium", [("chromium {chromium}",) * 2, FOOT], FOOT, 0.35),
}


class Ipc:
    """A connection to the window manager."""

    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(path)

    def send(self, kind, payload=""):
        payload = payload.encode()
        self.socket.sendall(b"i3-ipc" + struct.pack("=II", len(payload), kind) + payload)

    def read(self, count):
        data = b""
        while len(data) < count:
            more = self.socket.recv(count - len(data))
            if not more:
                raise ConnectionError("the window manager is gone")
            data += more
        return data

    def receive(self):
        size, _ = struct.unpack("=II", self.read(14)[6:])
        return json.loads(self.read(size))

    def request(self, kind, payload=""):
        self.send(kind, payload)
        return self.receive()


class Framebuffer:
    """Watches the memory the screen is drawn into, which nobody has to be asked for."""

    def __init__(self, path, size, ipc):
        self.ipc = ipc
        self.details = False
        width, height = map(int, size.split("x"))
        # ri3 may take its IPC socket a moment before its screen, more so on a busy machine.
        for _ in range(200):
            if os.path.exists(path) and os.path.getsize(path):
                break
            time.sleep(0.05)
        with open(path, "rb") as file:
            self.memory = mmap.mmap(file.fileno(), 0, prot=mmap.PROT_READ)
        start, stride = 0, width * 4
        if len(self.memory) != stride * height:  # Xvfb's file has a header (XWD, big-endian) and a color table.
            header = struct.unpack(">25I", self.memory[:100])
            start, stride = header[0] + header[19] * 12, header[12]
        self.rows = [slice(start + y * stride, start + (y + 1) * stride) for y in range(3, height, 8)]

    def look(self):
        return [self.memory[row] for row in self.rows]

    def watch(self, commands, pause, quiet):
        """Sends commands; returns when the picture first changed after the first one, and when it changed last, counted
        from the last one (in ms)."""
        if self.details:
            self.ipc.request(TIMINGS, "clear")
        picture = self.look()
        begun = sent = time.monotonic()
        self.begun = begun
        pending = list(commands)
        self.ipc.send(RUN_COMMAND, pending.pop(0))
        first = last = None
        while True:
            now = time.monotonic()
            if pending and now - sent >= pause:
                sent = now
                self.ipc.send(RUN_COMMAND, pending.pop(0))
            new = self.look()
            if new != picture:
                last, picture = time.monotonic(), new
                first = first or last
            if not pending and now - (last or begun) > (quiet if last and last > sent else 2):
                break
            time.sleep(0.0002)
        for _ in commands:
            self.ipc.receive()
        self.span = (last - begun) * 1000 if last and last > sent else None
        return ((first - begun) * 1000, (last - sent) * 1000) if last and last > sent else None


class Timings:
    """Asks ri3 when it had a change on the monitor (`ri3-msg -t timings`). Where the picture is out of reach."""

    def __init__(self, ipc):
        self.ipc = ipc

    def watch(self, commands, pause, quiet):
        self.ipc.request(TIMINGS, "clear")
        begun = time.monotonic()
        for i, command in enumerate(commands):
            if i:
                time.sleep(pause)
            sent = time.monotonic()
            self.ipc.request(RUN_COMMAND, command)
        while True:
            time.sleep(quiet / 3)
            now = time.monotonic()
            seen = []
            for change in self.ipc.request(TIMINGS):
                at, shown = now - change["ago"] / 1000, change.get("shown", 0)
                # Windows that drew in time are part of the layout's picture.
                late = [w["drew"] for w in change.get("windows", []) if (w["drew"] or 0) > shown]
                seen += [at + t / 1000 for t in [change.get("presented"), *late] if t is not None]
            if now - max(seen, default=begun) > (quiet if seen and max(seen) > sent else 2):
                break
        self.span = (max(seen) - begun) * 1000 if seen and max(seen) > sent else None
        return ((min(seen) - begun) * 1000, (max(seen) - sent) * 1000) if seen and max(seen) > sent else None


class Desktop:
    """A window manager with nothing else on its screen."""

    def __init__(self, which, options, directory):
        self.which, self.options, self.directory = which, options, directory
        self.processes = []
        self.text = f"{directory}/text"
        with open(self.text, "w") as file:
            file.write("#!/bin/sh\nseq -s ' ' 3000\nexec sleep 1000\n")
        os.chmod(self.text, 0o755)
        # GTK's scrollbars fade for half a second after everything that matters is there. It looks for this setting in
        # one place on X11 and in another on Wayland.
        for path, text in (("gtk-3.0/settings.ini", "[Settings]\ngtk-enable-animations=0\n"),
                           ("glib-2.0/settings/keyfile", "[org/gnome/desktop/interface]\nenable-animations=false\n")):
            os.makedirs(os.path.dirname(f"{directory}/config.d/{path}"), exist_ok=True)
            with open(f"{directory}/config.d/{path}", "w") as file:
                file.write(text)
        page = f"{directory}/page.html"
        with open(page, "w") as file:
            file.write("<body style='background:#223; color:#ccc'>" + "<p>Some text that wraps. " * 400)
        self.chromium = f"--user-data-dir={directory}/chromium --no-first-run --no-sandbox --disable-gpu --app=file://{page}"

    def run(self, command, **environment):
        processors = PROCESSORS[self.which][0]
        env = {**os.environ, "XDG_RUNTIME_DIR": self.directory, "NO_AT_BRIDGE": "1",
               "XDG_CONFIG_HOME": f"{self.directory}/config.d", "GSETTINGS_BACKEND": "keyfile", **environment}
        log = open(f"{self.directory}/log", "a")
        process = subprocess.Popen(["taskset", "-c", processors, *command], env=env, stdin=subprocess.DEVNULL, stdout=log,
                                   stderr=log, start_new_session=True)
        self.processes.append(process)
        return process

    def connect(self, path):
        for _ in range(200):
            try:
                return Ipc(path)
            except OSError:
                time.sleep(0.05)
        sys.exit(f"{self.which} does not start:\n{open(self.directory + '/log').read()}")

    def start(self):
        config, path = f"{self.directory}/config", f"{self.directory}/ipc"
        with open(config, "w") as file:
            mine = {"ri3": getattr(self.options, "ri3_config", ""), "before": getattr(self.options, "before_config", "")}
            mine = mine.get(self.which, "")
            file.write(CONFIG + (f"ipc-socket {path}\n" if self.which == "i3" else "") + self.options.config + f"\n{mine}\n")
        if self.which == "i3":
            self.run(["Xvfb", ":77", "-screen", "0", f"{self.options.size}x24", "-crtcs", f"1@{self.options.size}", "-fbdir", self.directory])
            while not os.path.exists("/tmp/.X11-unix/X77"):
                time.sleep(0.05)
            self.run(["dbus-run-session", "--", "i3", "-c", config], DISPLAY=":77", WAYLAND_DISPLAY="")
            self.ipc = self.connect(path)
            self.watcher = Framebuffer(f"{self.directory}/Xvfb_screen0", self.options.size, self.ipc)
        else:
            programs = self.options.before if self.which == "before" else self.options.programs
            program = f"{programs}/{self.options.program}"
            self.run(["dbus-run-session", "--", program, "--backend", self.options.backend, "--headless-outputs", self.options.size, "-c",
                      config, "--ipc-socket", path], RI3_HEADLESS_FRAMEBUFFERS=self.directory)
            self.ipc = self.connect(path)
            in_memory = self.options.backend == "headless" and not self.options.timings
            self.watcher = Framebuffer(f"{self.directory}/HEADLESS-1", self.options.size, self.ipc) if in_memory else Timings(self.ipc)
        self.roots = [process.pid for process in self.processes]
        time.sleep(1)

    def stop(self):
        for process in reversed(self.processes):
            try:
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(5)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                process.kill()


class Bench:
    """The operations, on one desktop."""

    def __init__(self, desktop, emit):
        self.desktop, self.emit = desktop, emit

    def command(self, command):
        for result in self.desktop.ipc.request(RUN_COMMAND, command):
            if not result["success"]:
                raise RuntimeError(f"{self.desktop.which}: {command}: {result}")

    def windows(self):
        def count(node):
            own = node.get("window") or node.get("app_id") or (node.get("window_properties") or {}).get("class")
            return bool(own) + sum(map(count, node["nodes"] + node["floating_nodes"]))
        return count(self.desktop.ipc.request(GET_TREE))

    def wait_windows(self, count):
        for _ in range(400):
            if self.windows() == count:
                return
            time.sleep(0.025)
        raise RuntimeError(f"{self.desktop.which}: {self.windows()} windows instead of {count}")

    def program(self, commands):
        command = commands[self.desktop.which != "i3"]
        return "exec --no-startup-id " + command.format(text=self.desktop.text, chromium=self.desktop.chromium)

    def measure(self, operation, *commands):
        watcher = self.desktop.watcher
        counted = self.work.begin(operation)
        times = watcher.watch(commands, 0.03, self.quiet)
        result = {"desktop": self.desktop.which, "clients": self.clients, "operation": operation, "times": times,
                  **self.work.end(operation, counted, watcher)}
        if isinstance(watcher, Framebuffer) and watcher.details:
            # Ask after the picture settled. The midpoint of the round trip approximates when ri3 measured "ago".
            start = time.monotonic()
            result["changes"] = self.desktop.ipc.request(TIMINGS)
            elapsed = ((start + time.monotonic()) / 2 - watcher.begun) * 1000
            for change in result["changes"]:
                change["at"] = round(elapsed - change.pop("ago"), 1)
        self.emit(result)

    def run(self, clients, rounds):
        self.clients = clients
        _, windows, opened, self.quiet = CLIENTS[clients]
        count = self.windows()
        assert count == 0, "an empty desktop"
        self.command("workspace 2")
        self.command(self.program(opened))
        self.wait_windows(1)
        self.command("workspace 1")
        for i, commands in enumerate(windows):
            self.command(self.program(commands))
            self.wait_windows(i + 2)
        self.command("mark it")
        # Hidden clients can take another second to get their frame callback and finish
        # drawing. Keep that startup work out of the idle sample.
        self.work = cpu.Work(self.desktop, clients)
        idle_seconds = self.desktop.options.idle if self.work.enabled else 0
        time.sleep(3 if idle_seconds else 1.5)
        idle = self.work.idle(idle_seconds)
        # xfce4-terminal sometimes finishes starting several seconds later. Decide on
        # client activity alone, never on the result for the window manager. Count the
        # second interval even if it is busier, so periodic work still fails the check.
        if idle and clients == "xfce4" and idle["work"].get("clients", {}).get("wakeups"):
            startup = idle
            idle = self.work.idle(idle_seconds)
            idle["startup"] = startup
        if idle:
            self.emit({"desktop": self.desktop.which, "clients": clients, **idle})
        held = self.work.memory()
        count = len(windows) + 1
        for number in range(rounds + 1):
            # The first round warms up caches and is not counted.
            measure = self.measure if number else lambda _, *commands: self.desktop.watcher.watch(commands, 0.03, self.quiet)
            self.work.round(number)
            measure("open", self.program(opened))
            self.wait_windows(count + 1)
            measure("close", "kill")
            self.wait_windows(count)
            self.command("[con_mark=it] focus")
            time.sleep(0.1)
            measure("resize", "resize set width 70 ppt")
            measure("resize", "resize set width 50 ppt")
            measure("swap", "move left")
            measure("swap", "move right")
            measure("focus", "focus left")
            measure("focus", "focus right")
            measure("split direction", "layout toggle split")
            measure("split direction", "layout toggle split")
            measure("to tabs", "layout tabbed")
            measure("switch tab", "focus left")
            measure("switch tab", "focus right")
            measure("to tabs", "layout splith")
            measure("float", "floating enable")
            measure("float", "floating disable")
            measure("switch workspace", "workspace 2")
            measure("switch workspace", "workspace 1")
            measure("send away", "move container to workspace 2")
            measure("send away", "[con_mark=it] move container to workspace 1, focus")
            measure("six quick keys", "resize set width 60 ppt", "resize set width 70 ppt", "resize set width 60 ppt",
                    "resize set width 50 ppt", "focus left", "focus right")
        if held is not None:
            self.emit({"desktop": self.desktop.which, "clients": clients, "operation": "memory", "start": held,
                       "end": self.work.memory(), **self.work.counted()})
        error = self.work.close()
        if error:
            print(error, file=sys.stderr)
        self.command("[all] kill")
        self.wait_windows(0)


OPERATIONS = ["open", "close", "resize", "swap", "focus", "split direction", "to tabs", "switch tab", "float",
              "switch workspace", "send away", "six quick keys"]


def percentile(values, share):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, round(share * (len(ordered) - 1)))]


def report(results, desktops):
    for clients in dict.fromkeys(r["clients"] for r in results):
        print(f"\n{CLIENTS[clients][0]}, ms: first change (median) | final picture (median, p95)")
        print(f"  {'':18}" + "".join(f"{desktop:>26}" for desktop in desktops))
        for operation in OPERATIONS:
            line = f"  {operation:18}"
            for desktop in desktops:
                key = {"desktop": desktop, "clients": clients, "operation": operation}
                times = [r["times"] for r in results if key.items() <= r.items()]
                seen = [t for t in times if t]
                if not seen:
                    line += f"{'nothing happened' if times else '':>26}"
                    continue
                first, last = [t[0] for t in seen], [t[1] for t in seen]
                missed = f" -{len(times) - len(seen)}" if len(seen) < len(times) else ""
                line += f"{statistics.median(first):>10.1f} |{statistics.median(last):>6.1f}{percentile(last, 0.95):>7.1f}{missed:1}"
            print(line.rstrip())
    cpu.report(results, desktops, {name: clients[0] for name, clients in CLIENTS.items()}, OPERATIONS)


def child(options):
    """Measures one desktop and prints the results as JSON lines."""
    os.sched_setaffinity(0, {PROCESSORS[options.child][1]})
    directory = tempfile.mkdtemp(prefix="ri3-latency-")
    desktop = Desktop(options.child, options, directory)
    try:
        with cpu.starting(options, directory):
            desktop.start()
        if options.details and desktop.which != "i3" and isinstance(desktop.watcher, Framebuffer):
            desktop.watcher.details = True
        for _ in range(BUSY_LOOPS if options.load else 0):
            desktop.run(["sh", "-c", "while :; do :; done"])
        bench = Bench(desktop, lambda result: print(json.dumps(result), flush=True))
        for clients in options.clients.split(","):
            bench.run(clients, options.rounds)
    except (RuntimeError, AssertionError, OSError) as err:
        log = open(f"{directory}/log").read().splitlines()[-8:]
        sys.exit("\n".join([line[:200] for line in log] + [f"{options.child}: {err}"]))
    finally:
        desktop.stop()
        shutil.rmtree(directory, ignore_errors=True)


class Here:
    """The ri3 this runs in."""
    which = "ri3"

    def __init__(self, options):
        self.directory = tempfile.mkdtemp(prefix="ri3-latency-")
        helper = Desktop("ri3", options, self.directory)
        self.text, self.chromium = helper.text, helper.chromium
        self.ipc = Ipc(os.environ["I3SOCK"])
        self.watcher = Timings(self.ipc)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--clients", default="fast,xfce4,slow", help=", ".join(CLIENTS))
    parser.add_argument("--load", action="store_true", help=f"with {BUSY_LOOPS} busy loops on the 4 processors of each")
    parser.add_argument("--only", choices=list(PROCESSORS))
    parser.add_argument("--before", help="also measure the ri3 in this directory, to compare with an older build")
    parser.add_argument("--programs", default="/src/target/release", help="where ri3 is")
    parser.add_argument("--program", default="ri3-session", help="or ri3, without the process that keeps apps")
    parser.add_argument("--backend", default="headless")
    parser.add_argument("--size", default="1920x1080", help="of the screen")
    parser.add_argument("--config", default="", help="more lines for the config")
    parser.add_argument("--ri3-config", default="", help="more lines for the config of ri3 only, not of i3 or --before")
    parser.add_argument("--before-config", default="", help="more lines for the config of --before only")
    parser.add_argument("--timings", action="store_true", help="by ri3's own account")
    parser.add_argument("--json", help="also write all results to this file")
    parser.add_argument("--details", action="store_true", help="include ri3 layout timings alongside headless framebuffer times in --json")
    parser.add_argument("--here", action="store_true", help="the ri3 this runs in, by its own account")
    parser.add_argument("--child", help=argparse.SUPPRESS)
    cpu.add_arguments(parser)
    baseline.add_arguments(parser)
    options = parser.parse_args()
    if options.details and (not options.json or options.timings or options.here or options.backend != "headless" or options.only == "i3"):
        parser.error("--details needs --json and a headless ri3 watched through its framebuffer")
    if options.child:
        return child(options)
    results, complete = [], True
    if options.here:
        desktops = ["ri3"]
        bench = Bench(Here(options), results.append)
        for clients in options.clients.split(","):
            bench.run(clients, options.rounds)
    else:
        desktops = [options.only] if options.only else ["i3", "ri3"] + ["before"] * bool(options.before)
        arguments = [sys.executable, os.path.abspath(__file__), *sys.argv[1:], "--child"]
        # Drain all pipes at once. In long runs a full pipe would stop one desktop until another finished.
        def measure(desktop):
            return subprocess.run([*arguments, desktop], stdout=subprocess.PIPE, text=True)

        with ThreadPoolExecutor(max_workers=len(desktops)) as pool:
            children = list(pool.map(measure, desktops))
        for process in children:
            results += map(json.loads, process.stdout.splitlines())
        complete = not any(process.returncode for process in children)
        if not complete:
            print("not everything was measured", file=sys.stderr)
    if options.json:
        with open(options.json, "w") as file:
            json.dump(results, file)
    print(f"load average {os.getloadavg()[0]:.0f} on {os.cpu_count()} processors", end="")
    report(results, desktops)
    return baseline.finish(options, results, complete)


if __name__ == "__main__":
    sys.exit(main())
