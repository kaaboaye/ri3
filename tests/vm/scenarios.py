#!/usr/bin/env python3
"""Runs ri3 from a console login in the virtual machine (vm.py) and checks what the virtual monitors show and what
keyboard and mouse do. Started by run.sh; prints `ok`/`FAIL` lines. Screenshots and logs go to target/vm/.
"""
import json
import os
import re
import sys
import threading
import time
import traceback

from vm import DIR, KEYS, SOUND, Vm

OUT = "/src/target/vm"
CONFIG = """
set $mod Mod4
font pango:DejaVu Sans Mono 10
default_border pixel 2
bindsym $mod+Return exec foot
bindsym $mod+Shift+q kill
"""
BAR = """
bar {
    position bottom
    colors {
        background #123456
    }
}
"""
LOCK_COLOR = "4050a0"
# Harmless messages of smithay: ri3's GPU access comes from logind, and modes are released twice.
EXPECTED_LOG = [
    "Unable to become drm master", "Failed to destroy old mode property blob",
    # A source was removed by the one handled before it, when both had something to say.
    "Received an event for non-existent source",
    # The bus connection closes while zbus listens on it, at the end.
    "Failed to parse `NameLost` signal",
    # An app's own, in ri3's log: xfce4-terminal says so since 2026-12 where no session manager runs.
    "Failed to connect to session manager",
    # About vkms.
    "failed to create signaled syncobj", "this GPU cannot render; its monitors are drawn by the primary GPU",
]


class Failed(Exception):
    pass


class Run:
    """The checks of one run, and ri3 in the guest."""

    def __init__(self, vm):
        self.vm, self.failures, self.scenario = vm, 0, ""
        # Scenarios that do not care run this one.
        self.program = os.environ.get("RI3_VM_PROGRAM", "ri3")
        self.log_file = "/tmp/ri3.log"

    # ----- checks -----

    def check(self, what, passed, details=""):
        print(f"{'ok  ' if passed else 'FAIL'} {what}" + ("" if passed or details == "" else f": {details}"), flush=True)
        if not passed:
            self.failures += 1
            for head in (0, 1):
                self.vm.shot(head, f"{OUT}/{self.scenario}-fail{self.failures}-{head}.png")
        return passed

    def eventually(self, what, probe, want=True, timeout=4):
        """Checks that `probe()` gives `want` before long."""
        deadline = time.monotonic() + timeout
        while (got := probe()) != want and time.monotonic() < deadline:
            time.sleep(0.05)
        return self.check(what, got == want, f"got {got!r}, want {want!r}")

    # ----- the guest -----

    def sh(self, command, **options):
        return self.vm.sh(command, **options)[1].strip()

    def start(self, config="", env="", wait=True, program=None):
        """Starts ri3 from the shell on the first console, like a user would."""
        program = program or self.program
        self.write("/tmp/ri3.config", CONFIG + config)
        # The last one's log goes first: until the shell gets to the command, it would say that ri3 started.
        self.sh("rm -f /tmp/exit /tmp/ri3.log")
        self.vm.type(f"clear; {env} target/debug/{program} -c /tmp/ri3.config 2>/tmp/ri3.log; echo $? >/tmp/exit\n")
        if wait:
            # ri3-session starts Xwayland only for the first X11 app.
            ready = "Xwayland is ready" if program == "ri3" else "input device"
            started = self.wait(lambda: ready in self.log() or self.exit_code())
            if not started or self.exit_code():
                raise Failed(f"ri3 did not start:\n{self.log()}")

    def stop(self, expected=()):
        """Leaves ri3 and checks that it had nothing to complain about, but what is `expected`."""
        if self.exit_code():
            return
        self.vm.key("ctrl-alt-backspace")
        self.eventually("ri3 exits", self.exit_code, "0")
        lines = [re.sub(r"\S*Z +", "", line) for line in self.log().splitlines() if re.search(r"WARN|ERROR|panicked", line)]
        unexpected = [line for line in lines if not any(known in line for known in [*EXPECTED_LOG, *expected])]
        self.check("no warnings in ri3's log", not unexpected, "\n".join(unexpected))

    def exit_code(self):
        return self.sh("cat /tmp/exit 2>/dev/null")

    def log(self):
        return self.sh(f"cat {self.log_file}")

    def write(self, path, text):
        self.sh(f"cat >{path} <<'END'\n{text}\nEND")

    def wait(self, probe, timeout=10):
        deadline = time.monotonic() + timeout
        while not (value := probe()) and time.monotonic() < deadline:
            time.sleep(0.05)
        return value

    def msg(self, command):
        return self.sh(f"I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*) target/debug/ri3-msg {command}")

    def get(self, what):
        return json.loads(self.msg(f"-t get_{what}"))

    def reload(self, config=""):
        self.write("/tmp/ri3.config", CONFIG + config)
        self.msg("reload")

    def outputs(self):
        """Monitor name: (x, y, width, height, workspace)."""
        return {o["name"]: (*(o["rect"][k] for k in ("x", "y", "width", "height")), o["current_workspace"])
                for o in self.get("outputs") if o["active"]}

    def windows(self):
        """Titles of the windows on screen and on hidden workspaces: {title: (workspace, focused)}."""
        found = {}

        def visit(node, workspace):
            if node["type"] == "workspace":
                workspace = node["name"]
            if node.get("window_properties") or node.get("app_id"):
                found[node["name"]] = (workspace, node["focused"])
            for child in node["nodes"] + node["floating_nodes"]:
                visit(child, workspace)

        visit(self.get("tree"), None)
        return found

    def focused(self):
        return next((title for title, (_, focused) in self.windows().items() if focused), None)

    def color_window(self, title, color, command="sleep infinity"):
        """A terminal filled with a color."""
        self.msg(f"""'exec foot -T {title} -o colors-dark.background={color} sh -c "{command}"'""")
        if not self.wait(lambda: title in self.windows()):
            raise Failed(f"window {title} did not open")

    def shows(self, color, head=0, at_least=50):
        return self.vm.shot(head).share(color) > at_least

    def crtcs(self):
        """Whether each display controller is on, as the kernel sees it."""
        state = self.sh("grep -A2 '^crtc\\[' /sys/kernel/debug/dri/0/state", root=True)
        return [active == "1" for active in re.findall(r"active=(\d)", state)]

    def primary_plane_owner(self):
        """Which program made the picture the first monitor shows."""
        state = self.sh("cat /sys/kernel/debug/dri/0/state", root=True)
        shown = re.search(r"crtc=crtc-0\n\tfb=\d+\n\t\tallocated by = (.*)", state)
        return shown and shown.group(1)

    def typed(self, text):
        """Types a command into the focused terminal and returns whether a shell ran it."""
        self.sh("rm -f /tmp/typed")
        self.vm.type(f"echo {text} >/tmp/typed\n")
        return bool(self.wait(lambda: self.sh("cat /tmp/typed 2>/dev/null") == text, timeout=2))

    def wait_shell(self, tty):
        """Waits until the console's automatic login is through."""
        self.wait(lambda: "bash" in self.sh(f"ps -o comm= -t {tty}"))

    def active_vt(self):
        return self.sh("cat /sys/class/tty/tty0/active")


class Watch:
    """Follows the monitors over a restart: what the kernel does to them, and every picture they show. A virtual monitor
    is back at once after it lost its signal, a real one only seconds later, so it is not enough to look at the pictures."""

    # What makes a monitor lose its picture or its signal, see kms_trace.py.
    INTERRUPTIONS = {"virtio_gpu_crtc_atomic_disable": "turned off", "virtio_gpu_crtc_mode_set_nofb": "mode set",
                     "virtio_gpu_crtc_atomic_enable": "turned on", "drm_fb_helper_set_par": "console shown"}

    def __init__(self, run, heads=(0,)):
        self.run, self.heads = run, heads
        self.pictures = {head: [] for head in heads}
        self.done = threading.Event()

    def __enter__(self):
        self.before = {head: self.run.vm.shot(head) for head in self.heads}
        self.run.sh("python3 tests/vm/kms_trace.py start", root=True)
        self.threads = [threading.Thread(target=self.look, args=(head,)) for head in self.heads]
        for thread in self.threads:
            thread.start()
        return self

    def look(self, head):
        while not self.done.is_set():
            self.pictures[head].append(self.run.vm.shot(head))

    def __exit__(self, *_):
        self.done.set()
        for thread in self.threads:
            thread.join()
        events = json.loads(self.run.sh("python3 tests/vm/kms_trace.py stop", root=True))
        self.interruptions = [self.INTERRUPTIONS[f] for _, _, f in events if f in self.INTERRUPTIONS]

    def signal_stays(self):
        """Nothing happened that a real monitor needs time to recover from."""
        return not {"turned off", "mode set", "turned on"} & set(self.interruptions)

    def changed(self, head=0):
        """The largest part of the picture, in percent, that looked different at any moment."""
        before = memoryview(self.before[head].pixels).cast("I")[::7]
        share = lambda now: 100 * sum(map(int.__ne__, before, memoryview(now.pixels).cast("I")[::7])) / len(before)
        # The same picture many times over is compared once.
        different = {now.pixels: now for now in self.pictures[head] if now.pixels != self.before[head].pixels}
        return max(map(share, different.values()), default=0)


# ----- scenarios, each starting on the console and leaving it usable -----


def desktop(run):
    """The way from a console to a working terminal: picture, keyboard, mouse, exit."""
    vm = run.vm
    env = "systemctl --user show-environment | grep -E 'DISPLAY|DESKTOP|SOCK'"
    run.sh("systemctl --user set-environment DISPLAY=:7 XDG_CURRENT_DESKTOP=i3")
    run.start()
    during = run.sh(env)
    run.check("services are told about the session", "WAYLAND_DISPLAY=wayland-1" in during and "DISPLAY=:0" in during, during)
    run.check("ri3 drives the monitor", run.primary_plane_owner() == "ri3", run.primary_plane_owner())
    run.eventually("the desktop is empty", lambda: vm.shot().share("000000") > 99)
    vm.key("mod-ret")
    run.eventually("Mod+Return opens a terminal", lambda: len(run.windows()), 1)
    run.eventually("it is on the monitor", lambda: run.shows("242424"))
    run.check("typing reaches it", run.typed("hello"))

    run.color_window("red", "aa0000")
    run.eventually("windows share the screen", lambda: run.shows("aa0000", at_least=45))
    run.check("a new window has the focus", run.focused() == "red", run.focused())
    vm.move(1000, 300)  # Into the red window.
    time.sleep(0.3)
    before = vm.shot()
    vm.move(-30, 100)
    time.sleep(0.3)
    after = vm.shot()
    changed = sum(a != b for a, b in zip(before.pixels[::4], after.pixels[::4]))
    run.check("the mouse moves a visible pointer", 20 < changed < 2000, f"{changed} pixels changed")
    vm.move(-3000, -3000)
    vm.move(0, 200)
    run.eventually("windows under the pointer get the focus", lambda: run.focused() != "red")
    vm.move(3000, 0)
    run.eventually("it stops at the edges of the monitor", run.focused, "red")
    vm.key("mod-shift-q")
    run.eventually("Mod+Shift+q closes a window", lambda: "red" in run.windows(), False)
    run.stop()
    run.check("the console is back", run.primary_plane_owner() == "[fbcon]", run.primary_plane_owner())
    run.check("its shell works", run.typed("console"))
    after = run.sh(env)
    run.check("services get the other session's environment back", after == "DISPLAY=:7\nXDG_CURRENT_DESKTOP=i3", after)
    run.check("no socket is left behind", run.sh("ls /run/user/1000/ri3") == "", run.sh("ls /run/user/1000/ri3"))


def monitors(run):
    """Mode, scale, rotation and position from `output` lines, changed by a reload."""
    vm = run.vm
    vm.monitors[1].plug(1024, 768)
    run.start(BAR + "output Virtual-1 mode 1920x1080@60Hz scale 1.5 position 0 0\noutput Virtual-2 transform 90\n")
    run.eventually("mode, scale and rotation", run.outputs, {"Virtual-1": (0, 0, 1280, 720, "1"), "Virtual-2": (1280, 0, 768, 1024, "2")})
    run.eventually("the monitors got these modes", lambda: [(shot.width, shot.height) for shot in map(vm.shot, (0, 1))], [(1920, 1080), (1024, 768)])
    def bar_rows():
        """The first and the last row of the first monitor with the bar's background, in its middle."""
        shot = vm.shot()
        rows = [y for y in range(shot.height) if shot.pixel(shot.width // 2, y) == "123456"]
        return rows and (rows[0], rows[-1])

    run.eventually("the bar is at the bottom, 1.5 times as high", lambda: bar_rows() and bar_rows()[1] == 1079 and 1080 - bar_rows()[0] > 25)
    run.msg("workspace 2")
    run.color_window("green", "00aa00")
    # Its titlebar is at the top; rotated clockwise that is the right edge of the panel.
    run.msg("border normal")
    run.eventually("a rotation is clockwise", lambda: vm.shot(1).pixel(1018, 700), "285577")

    run.reload("output Virtual-1 position 1024 0\noutput Virtual-2 position 0 0\n")
    run.eventually("a reload changes everything back", run.outputs, {"Virtual-1": (1024, 0, 1280, 800, "1"), "Virtual-2": (0, 0, 1024, 768, "2")})
    run.eventually("with the preferred mode", lambda: (vm.shot().width, vm.shot().height), (1280, 800))
    run.reload("output Virtual-2 disable\n")
    run.eventually("a disabled monitor is off", run.crtcs, [True, False])
    run.eventually("and its windows move", lambda: (run.outputs(), run.windows()["green"]), ({"Virtual-1": (0, 0, 1280, 800, "2")}, ("2", True)))
    run.reload()
    run.eventually("enabled again, it gets them back", lambda: (run.crtcs(), run.outputs().get("Virtual-2", ())[4:]), ([True, True], ("2",)))
    run.stop()
    vm.monitors[1].plug(0, 0)


def drag(run):
    """The picture of what is dragged: under the pointer, on either monitor."""
    vm = run.vm
    vm.monitors[1].plug(1200, 900)
    run.start("output Virtual-2 scale 1.5\nworkspace 1 output Virtual-1\nworkspace 2 output Virtual-2\n")
    run.eventually("two monitors", lambda: len(run.outputs()), 2)
    run.msg("'workspace 1; exec target/debug/examples/drag_client one 206020'")
    run.eventually("a window", lambda: run.shows("206020", at_least=90))

    def red(head):
        """How many red pixels a monitor shows, and the size of the rectangle around them."""
        shot = vm.shot(head)
        pixels = memoryview(shot.pixels).cast("I").tolist()
        found = [divmod(i, shot.width) for i, color in enumerate(pixels) if color & 0xffffff == 0xff0000]
        if not found:
            return 0, (0, 0)
        (ys, xs) = zip(*found)
        return len(found), (max(xs) - min(xs) + 1, max(ys) - min(ys) + 1)

    vm.move(-3000, -3000)
    for _ in range(20):
        vm.move(10, 10)
    run.check("no picture yet", red(0)[0] == 0)
    vm.button("left", True)
    time.sleep(0.3)
    for _ in range(5):
        vm.move(10, 10)
    run.eventually("a picture of 40x30", lambda: red(0)[1], (40, 30))
    run.check("with the pointer in front of it", 600 < red(0)[0] < 1190, red(0))
    vm.move(3000, 0)  # One jump ends at the edge of the monitor.
    run.eventually("between the monitors, each shows its part", lambda: (red(0)[1][0] < 25, 20 < red(1)[1][0] < 35), (True, True))
    for _ in range(10):
        vm.move(10, 0)
    run.eventually("it goes over to the other one, at its scale",
                   lambda: (red(0)[0], *(abs(a - b) <= 3 for a, b in zip(red(1)[1], (60, 45)))), (0, True, True))
    vm.key("esc")
    run.eventually("Escape takes it away", lambda: (red(0)[0], red(1)[0]), (0, 0))
    vm.button("left", False)
    run.stop()
    vm.monitors[1].plug(0, 0)


def input_method(run):
    """An input method that holds the keyboard, with keys of a real one."""
    vm = run.vm
    run.start("exec foot -T text sh -c 'cat >/tmp/typed'\nbindsym Mod4+x exec touch /tmp/bound\n")
    run.eventually("a terminal", lambda: "text" in run.windows())
    run.sh("rm -f /tmp/bound /tmp/im; mkfifo /tmp/im; cd /src; export XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1;"
           "(target/debug/examples/input_method_client serve </tmp/im >/tmp/im.log 2>&1 &); (sleep 60 >/tmp/im 2>/dev/null &); echo grab >/tmp/im")
    run.eventually("it is told of the text field", lambda: "activate" in run.sh("cat /tmp/im.log"))
    time.sleep(0.3)
    for key in "axb\n":  # Not too fast: foot drops text that crosses the news of its moving cursor.
        vm.type(key)
        time.sleep(0.1)
    run.eventually("it makes 漢 of x", lambda: run.sh("cat /tmp/typed"), "a漢b")
    vm.key("mod-x")
    run.eventually("bindings come first", lambda: run.sh("ls /tmp/bound 2>/dev/null"), "/tmp/bound")
    vm.type("AB\n")
    run.eventually("modifiers are passed on", lambda: run.sh("tail -n 1 /tmp/typed"), "AB")
    run.sh("pkill -9 input_method_cl")
    time.sleep(0.3)
    vm.type("xyz\n")
    run.eventually("the keyboard is back when it dies", lambda: run.sh("tail -n 1 /tmp/typed"), "xyz")
    run.stop()


def shortcuts(run):
    """An app that wants all keys does not get the ways out."""
    vm = run.vm
    run.start("bindsym Mod4+x exec touch /tmp/bound\n")
    run.sh("rm -f /tmp/bound")
    bound = lambda: run.sh("ls /tmp/bound 2>/dev/null") != ""
    run.msg("'exec target/debug/examples/test_client shortcuts greedy >/tmp/greedy.log'")
    run.eventually("an app has all keys", lambda: "active" in run.sh("cat /tmp/greedy.log"))
    vm.key("mod-x")
    run.eventually("it gets those of bindings", lambda: "key x" in run.sh("cat /tmp/greedy.log"))
    run.check("which do not run", not bound())
    vm.key("ctrl-alt-f2")
    run.eventually("Ctrl+Alt+F2 switches the terminal", run.active_vt, "tty2")
    vm.key("ctrl-alt-f1")
    run.eventually("and Ctrl+Alt+F1 back", run.active_vt, "tty1")
    run.wait(lambda: run.shows("208020"))
    vm.key("mod-esc")
    run.eventually("Super+Escape takes the keys away", lambda: run.sh("tail -n 1 /tmp/greedy.log"), "inactive")
    vm.key("mod-x")
    run.eventually("bindings work again", bound)
    vm.key("mod-esc")
    run.eventually("and gives them back", lambda: run.sh("tail -n 1 /tmp/greedy.log"), "active")
    run.stop()  # With Ctrl+Alt+Backspace.


def hotplug(run):
    """Plugging monitors in and out."""
    vm = run.vm
    run.start(BAR)
    run.color_window("red", "aa0000")
    vm.monitors[1].plug(1024, 768)
    run.eventually("a new monitor gets a workspace", run.outputs, {"Virtual-1": (0, 0, 1280, 800, "1"), "Virtual-2": (1280, 0, 1024, 768, "2")})
    run.msg("workspace 2")
    run.color_window("green", "00aa00")
    run.eventually("and shows windows", lambda: run.shows("00aa00", head=1))
    run.eventually("and a bar", lambda: vm.shot(1).pixel(500, 766), "123456")
    vm.monitors[1].plug(1280, 1024)
    run.eventually("it follows a new preferred mode", lambda: run.outputs()["Virtual-2"][2:4], (1280, 1024))
    run.eventually("with the window", lambda: run.shows("00aa00", head=1))

    vm.monitors[1].plug(0, 0)
    run.eventually("unplugged, its window is on the other one", lambda: run.shows("00aa00"))
    run.check("still focused", run.focused() == "green", run.windows())
    vm.monitors[1].plug(1024, 768)
    run.eventually("plugged in, it gets its window back", lambda: run.shows("00aa00", head=1))
    run.eventually("and the other shows its own", lambda: run.shows("aa0000"))

    run.reload("output Virtual-1 disable\n")
    run.eventually("with one monitor left", lambda: list(run.outputs()), ["Virtual-2"])
    vm.monitors[1].plug(0, 0)
    time.sleep(0.5)
    vm.monitors[1].plug(1024, 768)
    run.eventually("losing the only monitor is survived", lambda: run.shows("00aa00", head=1))
    vm.click()
    vm.key("mod-ret")
    run.eventually("and ri3 still takes keys", lambda: len(run.windows()), 3)
    run.stop()
    vm.monitors[1].plug(0, 0)


def monitors_restart(run):
    """Monitors as the user set them, over a restart (found by tests/fuzz/outputs.py): a workspace assigned to the second
    monitor is made there at the start, in its shape, and what wlr-randr set stays after a restart."""
    vm = run.vm
    vm.monitors[1].plug(768, 1024)
    run.start("workspace 1 output Virtual-2 Virtual-1\n", program="ri3-session")
    shape = lambda: {ws["name"]: (ws["output"], ws["layout"]) for ws in walk_workspaces(run.get("tree"))}
    run.eventually("workspace 1 is made on the portrait monitor it is assigned to", shape,
                   {"2": ("Virtual-1", "splith"), "1": ("Virtual-2", "splitv")})
    run.msg("exec wlr-randr --output Virtual-1 --scale 2")
    run.eventually("wlr-randr sets a scale", lambda: run.outputs()["Virtual-1"][2:4], (640, 400))
    run.color_window("red", "aa0000")
    before = run.outputs()
    wait_restart(run, lambda: run.msg("restart"))
    run.eventually("after a restart the scale stays", run.outputs, before)
    run.eventually("and the window is shown", lambda: run.shows("aa0000"))
    run.stop()
    vm.monitors[1].plug(0, 0)


def walk_workspaces(node):
    if node["type"] == "workspace" and not node["name"].startswith("__"):
        yield node
    for child in node["nodes"]:
        yield from walk_workspaces(child)


def power(run):
    """Monitors turned off and on (DPMS)."""
    vm = run.vm
    vm.monitors[1].plug(1024, 768)
    run.start()
    run.color_window("red", "aa0000")
    run.msg("output Virtual-2 power off")
    run.eventually("one monitor is off", run.crtcs, [True, False])
    run.msg("'output * power off'")
    run.eventually("all are off", run.crtcs, [False, False])
    vm.monitors[1].plug(0, 0)
    run.eventually("one falls asleep and disconnects", lambda: list(run.outputs()), ["Virtual-1"])
    vm.monitors[1].plug(1024, 768)
    run.eventually("it comes back", lambda: list(run.outputs()), ["Virtual-1", "Virtual-2"])
    run.check("without lighting up", run.crtcs() == [False, False], run.crtcs())
    vm.move(5, 5)
    run.eventually("the mouse turns them on", run.crtcs, [True, True])
    run.eventually("with their picture", lambda: run.shows("aa0000"))
    run.msg("'output * power off'")
    run.eventually("off again", run.crtcs, [False, False])
    vm.key("a")
    run.eventually("a key turns them on too", run.crtcs, [True, True])
    run.stop()
    vm.monitors[1].plug(0, 0)


def asleep(run):
    """The only monitor falls asleep while locked, disconnects and comes back, as DisplayPort ones do, and ri3 restarts."""
    vm = run.vm
    run.start(BAR, program="ri3-session")
    run.msg("exec env G_SLICE=always-malloc MALLOC_PERTURB_=153 gtk3-demo --run=menus")
    run.check("a GTK app opens", run.wait(lambda: len(run.windows()) >= 1), run.windows())
    run.color_window("red", "aa0000")
    apps = lambda: sorted(run.sh("ps -o comm= -C gtk3-demo,foot,ri3-bar").split())
    before, windows = apps(), sorted(run.windows())
    bar = lambda: vm.shot().pixel(400, vm.shot().height - 5)
    run.eventually("the bar is there", bar, "123456")
    for time_ in ("once", "again"):
        run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
        run.eventually(f"{time_}: locked", lambda: run.shows(LOCK_COLOR, at_least=99))
        run.msg("'output * power off'")
        run.eventually("the monitor is off", lambda: run.crtcs()[0], False)
        vm.monitors[0].plug(0, 0)
        time.sleep(0.5)
        vm.monitors[0].plug(1280, 800)
        time.sleep(0.5)
        vm.move(5, 5)
        run.eventually("it is back, still locked", lambda: run.shows(LOCK_COLOR, at_least=99))
        vm.key("ret")
        vm.type("x\n")
        run.eventually("unlocked", lambda: run.shows("aa0000", at_least=30))
        run.eventually("the bar is back", bar, "123456")
        run.check("all windows are", sorted(run.windows()) == windows, run.windows())
        run.check("no app ended", apps() == before, apps())
        old = run.sh("pgrep -x ri3")
        run.msg("restart")
        run.wait(lambda: run.sh("pgrep -x ri3") not in ("", old))
        time.sleep(1.5)
        run.check("after a restart all apps are still there", apps() == before, apps())
        run.check("with their windows", sorted(run.windows()) == windows, run.windows())
        run.eventually("and the bar", bar, "123456")
        run.eventually("and the picture", lambda: run.shows("aa0000", at_least=30))
    run.stop()


def vt_switch(run):
    """Leaving for another console and coming back."""
    vm = run.vm
    vm.monitors[1].plug(1920, 1080)  # Larger than the console's framebuffer.
    run.start()
    vm.key("mod-ret")
    run.eventually("a terminal", lambda: run.shows("242424"))
    for round in (1, 2):
        vm.key("ctrl-alt-f2")
        run.eventually(f"Ctrl+Alt+F2 leaves ({round})", run.active_vt, "tty2")
        run.eventually("the console shows", run.primary_plane_owner, "[fbcon]")
        run.wait_shell("tty2")
        run.check("and takes input", run.typed("tty2"))
        vm.key("ctrl-alt-f1")
        run.eventually("Ctrl+Alt+F1 returns", lambda: (run.active_vt(), run.primary_plane_owner()), ("tty1", "ri3"))
        run.eventually("with the picture", lambda: run.shows("242424"))
        run.check("and the keyboard", run.typed("returned"))

    # There and back within some 50 ms logind takes the devices away and returns them without saying so.
    for attempt in range(4):
        for _ in range(2):
            vm.key("ctrl-alt-f2")
            vm.key("ctrl-alt-f1")
        time.sleep(0.2)
        vm.key("ctrl-alt-f1")
        run.eventually("hasty switching ends at ri3", lambda: (run.active_vt(), run.primary_plane_owner()), ("tty1", "ri3"))
        run.eventually("with the picture", lambda: run.shows("242424"))
        # Keys typed before ri3 noticed are lost, so this may take a second try.
        run.eventually("and the keyboard", lambda: run.typed(f"hasty{attempt}"))
    print(f"      (ri3 had to notice by itself {run.log().count('away for a moment')} times)")

    vm.key("ctrl-alt-f2")
    run.eventually("away", run.active_vt, "tty2")
    vm.monitors[1].plug(0, 0)
    time.sleep(0.3)
    run.msg("'output * power off'")
    vm.key("ctrl-alt-f1")
    run.eventually("what was unplugged meanwhile is gone", lambda: list(run.outputs()), ["Virtual-1"])
    run.eventually("monitors blanked meanwhile turn on", lambda: run.shows("242424"))
    run.stop()


def lock(run):
    """The lock screen."""
    vm = run.vm
    run.start()
    run.color_window("secret", "aa0000", "cat >/tmp/leaked")
    run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
    run.eventually("locked", lambda: run.shows(LOCK_COLOR, at_least=99))
    vm.type("typed while locked")
    vm.key("ctrl-alt-backspace")
    vm.monitors[1].plug(1024, 768)
    run.eventually("a monitor plugged in now is locked too", lambda: run.shows(LOCK_COLOR, head=1, at_least=99))
    vm.key("ctrl-alt-f2")
    run.eventually("another console can be used", run.active_vt, "tty2")
    vm.key("ctrl-alt-f1")
    run.eventually("back, it is still locked", lambda: (run.primary_plane_owner(), run.shows(LOCK_COLOR, at_least=99)), ("ri3", True))
    run.sh("pkill -9 swaylock")
    run.eventually("a dead locker leaves black monitors", lambda: vm.shot().is_black() and vm.shot(1).is_black())
    run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
    run.eventually("a new one takes over", lambda: run.shows(LOCK_COLOR, at_least=99))
    vm.key("ret")  # The test user has no password.
    vm.type("x\n")
    run.eventually("unlocked", lambda: run.shows("aa0000"))
    run.check("nothing typed leaked", run.sh("cat /tmp/leaked") == "", run.sh("cat /tmp/leaked"))
    run.stop()
    vm.monitors[1].plug(0, 0)


def scanout(run):
    """A fullscreen window's own buffers on the monitor."""
    vm = run.vm
    vm.monitors[1].plug(1024, 768)
    run.start(env="RUST_LOG=info,smithay::backend::drm::compositor=trace")

    def drawn_by():
        """Whose buffer the last frame of the first monitor was."""
        last = run.sh("grep -aoE '(assigned element|elements on the primary).*Handle\\(35\\)' /tmp/ri3.log | grep -v failed | tail -n 1")
        return "the window" if last.startswith("assigned") else "ri3"

    run.msg("exec weston-simple-egl")
    run.eventually("a GPU window", lambda: len(run.windows()), 1)
    time.sleep(0.5)
    run.check("is drawn by ri3", drawn_by() == "ri3")
    run.msg("layout tabbed")  # it is in a container now, not directly on the workspace
    run.msg("fullscreen enable")
    # The kernel does not let ri3 use this GPU's cursor plane (a VM's pointer has to stay in step with the host's),
    # so the pointer is part of the picture: off to the other monitor.
    run.msg("focus output right")
    run.eventually("fullscreen, its own buffers are on the monitor", drawn_by, "the window")
    run.msg("'[title=simple-egl] fullscreen disable'")
    run.eventually("ri3 draws again afterwards", drawn_by, "ri3")
    run.stop()
    vm.monitors[1].plug(0, 0)


def tearing_control(run):
    """A fullscreen game that asks to tear (tearing-control) may, once its own buffer is on the monitor. virtio-gpu
    cannot flip asynchronously, so ri3 only decides it here; it waits for the refresh anyway."""
    vm = run.vm
    vm.monitors[1].plug(1024, 768)
    run.start(env="RUST_LOG=info,ri3::frames=debug")
    asked = lambda: run.log().count("a window that asked to tear")
    run.msg("'exec weston-simple-egl -t -b'")
    run.eventually("a GPU window", lambda: len(run.windows()), 1)
    time.sleep(0.5)
    run.check("tiled, it does not tear", asked() == 0)
    run.msg("layout tabbed")
    run.msg("fullscreen enable")
    # The pointer is part of the picture on this GPU (see scanout): off to the other monitor.
    run.msg("focus output right")
    run.eventually("fullscreen and scanned out, it may", lambda: asked() > 0)
    run.msg("'[title=simple-egl] fullscreen disable'")
    time.sleep(0.5)
    before = asked()
    time.sleep(0.5)
    run.check("not after it left fullscreen", asked() == before, f"{asked() - before} more")
    run.stop()
    vm.monitors[1].plug(0, 0)


def fullscreen(run):
    """Windows in tabs on a 4K monitor at scale 1.5 next to another one: by a binding, and a video in Chromium by a key."""
    vm = run.vm
    vm.monitors[1].plug(3840, 2160)
    run.start(BAR + "bindsym $mod+f fullscreen toggle\ninput * accel_profile flat\n"
              "output Virtual-1 position 0 0\noutput Virtual-2 scale 1.5 position 1280 0\n", program="ri3-session")
    run.eventually("the monitors", lambda: [o[:4] for o in run.outputs().values()], [(0, 0, 1280, 800), (1280, 0, 2560, 1440)])
    run.msg("focus output right")
    run.color_window("left", "aa0000")
    run.color_window("one", "00aa00")
    run.msg("'split v; layout tabbed'")
    run.color_window("two", "aaaa00")
    run.eventually("tabs next to a window", lambda: run.shows("aaaa00", 1, 40) and run.shows("aa0000", 1, 40))
    vm.key("mod-f")
    run.eventually("a tab has the monitor for itself", lambda: run.shows("aaaa00", 1, 99))
    vm.key("mod-f")
    run.eventually("and goes back to its place", lambda: run.shows("aaaa00", 1, 40) and run.shows("aa0000", 1, 40))

    run.sh("mkdir -p /tmp/video && tests/e2e/video-page.sh /tmp/video")
    run.msg("'exec chromium --no-sandbox --test-type --no-first-run --user-data-dir=/tmp/video/profile file:///tmp/video/page.html >/tmp/chromium.log 2>&1'")
    page = lambda: next((title.split(" - ")[0] for title in run.windows() if "Chromium" in title), None)
    run.eventually("a video plays", page, "page playing", timeout=15)
    # Chromium gives the page its keys after a click on it. The pointer stops at the corner of its monitor first.
    vm.move(-9000, -9000)
    vm.move(1280 + 1280 + 900, 900)
    vm.click()
    vm.key("f")
    run.eventually("it is fullscreen", page, "fullscreen 2560x1440 playing")

    def blue():
        """How much of the monitor has the video's color, which depends a little on who converts it."""
        return sum(share for color, share in vm.shot(1).colors() if re.fullmatch("[01].[01].a.", color)) > 90

    run.eventually("on the whole monitor", blue)
    time.sleep(1)
    run.check("and stays", page() == "fullscreen 2560x1440 playing", page())
    vm.key("f")
    run.eventually("until the key is pressed again", page, "page playing")
    run.stop()
    vm.monitors[1].plug(0, 0)


def tearing(run):
    """An isolated change reaches the monitor even without asynchronous page flips."""
    run.start(env="RUST_LOG=info,ri3::frames=debug,smithay::backend::drm::surface::atomic=debug")
    run.color_window("green", "00ff00")
    run.eventually("the terminal is visible", lambda: run.shows("00ff00"))
    time.sleep(0.2)
    before = run.log().count("isolated change")
    run.msg("workspace 2")
    run.eventually("the terminal disappears", lambda: not run.shows("00ff00"))
    run.eventually("ri3 considered an asynchronous flip", lambda: run.log().count("isolated change") > before)
    run.reload("tearing_on_input disabled")
    time.sleep(0.2)
    before = run.log().count("isolated change")
    run.msg("workspace 1")
    run.eventually("the terminal returns", lambda: run.shows("00ff00"))
    run.check("reload disabled tearing", run.log().count("isolated change") == before, run.log())
    run.stop()


def add_vkms(run):
    """A GPU that can only display (the kernel's vkms), with one monitor. Returns its configuration directory."""
    gpu = "/sys/kernel/config/vkms/gpu"
    # A scenario before may have made it already, and turned it off.
    run.sh(f"""set -e; modprobe vkms create_default_dev=0
        if [ ! -d {gpu} ]; then
            mkdir {gpu}; cd {gpu}
            mkdir planes/primary planes/cursor crtcs/crtc encoders/encoder connectors/connector
            echo 1 >planes/primary/type; echo 2 >planes/cursor/type
            ln -s $PWD/crtcs/crtc planes/primary/possible_crtcs/; ln -s $PWD/crtcs/crtc planes/cursor/possible_crtcs/
            ln -s $PWD/crtcs/crtc encoders/encoder/possible_crtcs/
            ln -s $PWD/encoders/encoder connectors/connector/possible_encoders/
        fi
        echo 1 >{gpu}/connectors/connector/status 2>/dev/null || true
        echo 1 >{gpu}/enabled""", root=True)
    return gpu


def second_gpu(run):
    """A GPU that can only display (the kernel's vkms): monitors drawn by the first GPU, a cursor plane, hotplug."""
    vm = run.vm
    gpu = add_vkms(run)
    run.start(env="RUST_LOG=info,smithay::backend::drm::surface::atomic=debug")
    run.eventually("its monitor is used", lambda: list(run.outputs()), ["Virtual-1", "Virtual-3"])

    def cursor():
        """Position of the cursor plane's image, if it is on."""
        state = run.sh("cat /sys/kernel/debug/dri/1/state", root=True)
        position = re.search(r"plane-1\n\tcrtc=crtc-0\n(?:.*\n)*?\tcrtc-pos=\d+x\d+\+(-?\d+)\+(-?\d+)", state)
        return position and tuple(map(int, position.groups()))

    run.msg("focus output right")
    run.eventually("the display controller draws the pointer there", lambda: cursor() is not None)
    before = cursor()
    vm.move(10, 0)
    run.eventually("and moves it", lambda: cursor()[0] > before[0] and cursor()[1] == before[1])
    run.msg("focus output left")
    run.eventually("not while it is on the other monitor", cursor, None)

    run.msg("workspace 2")
    run.color_window("green", "00aa00")
    run.sh(f"echo 2 >{gpu}/connectors/connector/status", root=True)
    run.eventually("its monitor is unplugged", lambda: list(run.outputs()), ["Virtual-1"])
    run.sh(f"echo 1 >{gpu}/connectors/connector/status", root=True)
    run.eventually("and plugged in", lambda: list(run.outputs()), ["Virtual-1", "Virtual-3"])
    run.sh(f"echo 0 >{gpu}/enabled", root=True)
    run.eventually("the whole GPU is gone", lambda: list(run.outputs()), ["Virtual-1"])
    run.eventually("its windows are not", lambda: run.shows("00aa00"))
    run.sh(f"echo 1 >{gpu}/enabled", root=True)
    run.eventually("a new GPU is used at once", lambda: len(run.outputs()), 2)
    run.stop()
    run.sh(f"echo 0 >{gpu}/enabled", root=True)


def gamma(run):
    """Night light: a program's gamma ramps on a monitor (vkms has ramps, virtio-gpu not), gone with the program, back
    after another console had the monitors, after a hotplug and after a restart."""
    vm = run.vm
    gpu = add_vkms(run)
    run.start(env="", program="ri3-session")
    run.eventually("two monitors", lambda: list(run.outputs()), ["Virtual-1", "Virtual-3"])
    # The card made from the configuration directory (the "gpu" in its path).
    card = run.sh("for c in /sys/class/drm/card[0-9]; do readlink -f $c | grep -q /gpu/ && echo /dev/dri/${c##*/}; done")
    ramps = lambda: next(iter(json.loads(run.sh(f"python3 tests/vm/gamma.py {card}", root=True)).values()))
    client = "target/debug/examples/protocols_client"
    said = lambda file: run.sh(f"cat {file} 2>/dev/null").split("\n")
    run.check("the monitor starts with linear ramps", ramps() == "linear", ramps())

    run.msg(f"exec '{client} gamma Virtual-1 warm >/tmp/gamma-virtio'")
    run.eventually("a monitor without ramps cannot have them", lambda: said("/tmp/gamma-virtio"), ["failed"])
    run.msg(f"exec '{client} gamma Virtual-3 warm >/tmp/gamma-warm'")
    run.eventually("a program sets them", lambda: said("/tmp/gamma-warm")[-1], "set")
    run.eventually("and they are on the monitor", ramps, [65535, 52428, 39321])
    run.msg(f"exec '{client} gamma Virtual-3 linear >/tmp/gamma-second'")
    run.eventually("one program at a time", lambda: said("/tmp/gamma-second"), ["failed"])
    run.sh("pkill -f 'protocols_client gamma Virtual-3 warm'")
    run.eventually("the ramps go with the program", ramps, "linear")

    # wlsunset at night: the sun set two hours ago.
    now = time.localtime()
    hhmm = lambda hours: time.strftime("%H:%M", time.localtime(time.mktime(now) + hours * 3600))
    run.msg(f"exec 'wlsunset -t 4000 -T 6500 -s {hhmm(-2)} -S {hhmm(2)} -d 60'")
    warm = lambda: isinstance(ramps(), list) and ramps()[2] < ramps()[0]
    run.eventually("wlsunset makes the monitor warmer", warm, timeout=8)
    night = ramps()
    vm.key("ctrl-alt-f2")
    run.eventually("another console", run.active_vt, "tty2")
    vm.key("ctrl-alt-f1")
    run.eventually("back from the console, still warm", ramps, night)
    run.sh(f"echo 2 >{gpu}/connectors/connector/status", root=True)
    run.eventually("the monitor is unplugged", lambda: list(run.outputs()), ["Virtual-1"])
    run.sh(f"echo 1 >{gpu}/connectors/connector/status", root=True)
    run.eventually("and plugged in", lambda: list(run.outputs()), ["Virtual-1", "Virtual-3"])
    run.eventually("warm again", ramps, night, timeout=8)
    # Looks at the ramps all through a restart.
    desktops, seen = run.log().count("desktop is back"), []
    run.msg("restart")
    deadline = time.monotonic() + 8
    while run.log().count("desktop is back") <= desktops and time.monotonic() < deadline:
        seen.append(ramps())
    seen += [ramps() for _ in range(5)]
    run.check("a restart keeps them, at all times", len(seen) > 5 and all(r == night for r in seen),
              f"{len(seen)} looks: {[r for r in seen if r != night][:3]}")
    run.sh("pkill -x wlsunset")
    run.eventually("and they go with wlsunset", ramps, "linear")

    # ri3's own night light.
    run.msg("night_light enable 3500")
    run.eventually("night_light makes the monitor warmer", warm)
    own = ramps()
    run.msg(f"exec '{client} gamma Virtual-3 warm >/tmp/gamma-over'")
    run.eventually("a program's ramps come first", ramps, [65535, 52428, 39321])
    run.sh("pkill -f 'protocols_client gamma Virtual-3 warm'")
    run.eventually("the night light comes back after it", ramps, own)
    desktops = run.log().count("desktop is back")
    run.msg("restart")
    run.eventually("a restart", lambda: run.log().count("desktop is back") > desktops, timeout=8)
    run.eventually("keeps the night light", ramps, own)
    run.msg("night_light toggle")
    run.eventually("off", ramps, "linear")
    run.stop()
    run.sh(f"echo 0 >{gpu}/enabled", root=True)


def sound(run):
    """The bar's sound controls with sound cards: volumes stay with the card's port, and with the checkbox everything is
    muted when the headphones that play are unplugged."""
    vm = run.vm
    run.start(BAR + "bindsym $mod+p bar controls toggle", program="ri3-session")
    run.sh("systemctl --user start pipewire.socket wireplumber")

    def sinks():
        """(default, id, name, volume) of the outputs."""
        listed = (run.sh("wpctl status 2>/dev/null") + "Sinks:").split("Sinks:")[1].split("Sources:")[0]
        return re.findall(r"^ │ +(\*?) +(\d+)\. (.*?) +\[vol: ([^\]]*)\]", listed, re.M)

    usb = lambda: next((s for s in sinks() if "USB" in s[2]), ("", "", "", ""))
    other = lambda: next((s for s in sinks() if "USB" not in s[2]), ("", "", "", ""))
    shot = lambda name: vm.shot(0, f"{OUT}/sound-{name}.png")
    run.eventually("a sound card", lambda: len(sinks()), 1, timeout=10)
    # The bar is there before the card.
    vm.command("device_add", driver="usb-audio", id="headphones", bus="usb.0", audiodev="none")
    run.eventually("headphones are plugged in", lambda: len(sinks()), 2, timeout=10)
    run.sh(f"wpctl set-default {usb()[1]}; wpctl set-volume {usb()[1]} 0.4")
    run.eventually("and in use", lambda: usb()[0], "*")
    time.sleep(0.3)
    vm.key("meta_l-p")
    time.sleep(0.5)
    shot("panel")
    vm.key("right")
    vm.key("right")
    run.eventually("the arrows turn them up", lambda: usb()[3], "0.50")
    vm.key("spc")
    run.eventually("space mutes them", lambda: usb()[3], "0.50 MUTED")
    vm.key("spc")
    run.eventually("and unmutes", lambda: usb()[3], "0.50")
    volumes = lambda: run.sh("pw-dump | jq -c '.[].info.params.Route[]?.props.channelVolumes'").split("\n")
    run.check("the card's port has the volume", any("0.125" in v for v in volumes()), volumes())
    run.sh(f"wpctl set-volume {usb()[1]} 0.7")
    time.sleep(0.3)
    vm.key("right")
    run.eventually("the panel follows other programs", lambda: usb()[3], "0.75")

    # From the output in use (the second) up to the heading, which folds out the checkbox below the outputs.
    setting = lambda: run.sh("wpctl settings device.routes.mute-on-alsa-playback-removed 2>/dev/null | grep -o 'Value: [a-z]*'")
    for key in ("up", "up", "ret"):
        vm.key(key)
    time.sleep(0.3)
    for key in ("down", "down", "down", "spc"):
        vm.key(key)
    run.eventually("the checkbox", setting, "Value: true")
    shot("outputs")
    vm.key("meta_l-p")
    run.sh("head -c 20000000 /dev/zero >/tmp/silence")
    run.msg("""'exec pw-cat --playback --raw --rate 48000 --channels 2 --format s16 /tmp/silence'""")
    run.eventually("something plays", lambda: "active" in run.sh("wpctl status 2>/dev/null"), timeout=5)
    time.sleep(0.5)
    vm.command("device_del", id="headphones")
    run.eventually("the headphones are gone", lambda: len(sinks()), 1, timeout=10)
    run.eventually("the other output is muted", lambda: "MUTED" in other()[3], timeout=5)
    vm.key("meta_l-p")
    time.sleep(0.5)
    shot("unplugged")
    vm.key("spc")
    run.eventually("space on it unmutes", lambda: "MUTED" in other()[3], False)
    time.sleep(0.3)
    shot("unmuted")
    run.sh("wpctl settings -d device.routes.mute-on-alsa-playback-removed; wpctl settings -d device.routes.mute-on-bluetooth-playback-removed")
    run.stop()


def cursor_motion(run):
    """Moving the pointer on a monitor with a cursor plane updates only the cursor plane and stays cheap."""
    gpu = add_vkms(run)
    config = (
        "default_border normal 2\n"
        "focus_follows_mouse yes\n"
        "for_window [all] title_window_icon on\n"
        "for_window [all] title_window_icon padding 2px\n"
        "output Virtual-1 disable\n"
        "output Virtual-3 mode 1280x720\n"
    )
    run.start(config=config)
    run.eventually("vkms monitor is active", lambda: list(run.outputs()), ["Virtual-3"])
    run.color_window("left", "112233")
    run.color_window("right", "332211")
    run.eventually("two terminals are open", lambda: len(run.windows()), 2)
    time.sleep(0.5)

    dri = run.sh("for c in /sys/class/drm/card[0-9]; do readlink -f $c | grep -q /gpu/ && echo ${c#/sys/class/drm/card}; done")

    def cursor_pos():
        state = run.sh(f"cat /sys/kernel/debug/dri/{dri}/state", root=True)
        match = re.search(r"plane-1\n\tcrtc=crtc-0\n(?:.*\n)*?\tcrtc-pos=\d+x\d+\+(-?\d+)\+(-?\d+)", state)
        return match and tuple(map(int, match.groups()))

    def proc_totals(pid):
        out = run.sh(
            f"""python3 -c '
import glob, json, os, re
clk = os.sysconf("SC_CLK_TCK")
cpu_ms, wakeups = 0.0, 0
for t in glob.glob("/proc/{pid}/task/*"):
    try:
        s = re.match(r"\\d+ \\(.*\\) (.*)", open(f"{{t}}/stat").read()).group(1).split()
        cpu_ms += (int(s[11]) + int(s[12])) * 1000.0 / clk
        st = open(f"{{t}}/status").read()
        wakeups += int(re.search(r"voluntary_ctxt_switches:\\s*(\\d+)", st).group(1))
        wakeups += int(re.search(r"nonvoluntary_ctxt_switches:\\s*(\\d+)", st).group(1))
    except FileNotFoundError:
        pass
print(json.dumps({{"cpu_ms": cpu_ms, "wakeups": wakeups}}))
'""",
            root=True,
        )
        return json.loads(out)

    def frame_stats():
        """`ri3-msg -t frames` of all monitors together."""
        outputs = json.loads(run.msg("-t frames"))["outputs"].values()
        return {key: sum(o[key] for o in outputs) for key in ("frames", "primary_redraws", "cursor_plane")}

    ri3_pid = int(run.sh("pgrep -x ri3"))
    results = {}

    def measure(name, mode, hz, secs, x, y, radius, rps):
        run.sh(f"python3 tests/vm/mouse.py warp {x} {y} 1280 720", root=True)
        time.sleep(0.3)
        p0, f0, t0 = proc_totals(ri3_pid), frame_stats(), time.monotonic()
        run.sh(f"python3 tests/vm/mouse.py {mode} {hz} {secs} {radius} {rps}", root=True, timeout=20)
        p1, f1, t1 = proc_totals(ri3_pid), frame_stats(), time.monotonic()
        entry = {
            "wall_s": round(t1 - t0, 3),
            "cpu_ms": round(p1["cpu_ms"] - p0["cpu_ms"], 1),
            "wakeups": p1["wakeups"] - p0["wakeups"],
            "frames": f1["frames"] - f0["frames"],
            "primary_redraws": f1["primary_redraws"] - f0["primary_redraws"],
            "cursor_plane": f1["cursor_plane"] - f0["cursor_plane"],
        }
        results[name] = entry
        return entry

    run.sh("python3 tests/vm/mouse.py warp 320 360 1280 720", root=True)
    run.eventually("cursor plane is active", lambda: cursor_pos() is not None)
    before_pos = cursor_pos()

    m125 = measure("inside_125hz", "circle", 125, 2.0, 320, 360, 120, 2.0)
    m1000 = measure("inside_1000hz", "circle", 1000, 2.0, 320, 360, 120, 2.0)
    mcross = measure("cross_1000hz", "cross", 1000, 2.0, 640, 360, 160, 3.0)

    with open(f"{OUT}/cursor_motion.json", "w") as file:
        json.dump(results, file, indent=2)
    print(f"      cursor_motion metrics: {json.dumps(results)}", flush=True)

    run.check("cursor plane moved", cursor_pos() is not None and cursor_pos() != before_pos, str(cursor_pos()))
    run.check("125 Hz motion presented frames", m125["frames"] >= 60, str(m125))
    run.check("125 Hz motion did not redraw primary plane", m125["primary_redraws"] <= 1, str(m125))
    run.check("1000 Hz motion presented frames", m1000["frames"] >= 60, str(m1000))
    run.check("1000 Hz motion did not redraw primary plane", m1000["primary_redraws"] <= 1, str(m1000))
    # Generous limits for debug builds while still catching per-event or full-scene regressions.
    run.check("1000 Hz motion inside window stays cheap", m1000["cpu_ms"] < 600.0, str(m1000))
    run.check("crossing between windows redraws titles and stays cheap",
              mcross["primary_redraws"] >= 2 and mcross["cpu_ms"] < 1200.0, str(mcross))

    # A cursor of a client's own that keeps asking for frames without drawing anything new (an animated one that stands
    # still): its frames come a refresh apart, neither never nor in a loop without pause.
    run.msg("'exec target/debug/examples/protocols_client cursor own >/tmp/cursor.log'")
    run.eventually("a window that sets its own cursor opens", lambda: "own" in run.windows())
    time.sleep(0.5)

    def rect_of(node, title):
        if node["name"] == title and node.get("app_id"):
            return node["rect"]
        return next(filter(None, (rect_of(child, title) for child in node["nodes"] + node["floating_nodes"])), None)

    own = rect_of(run.get("tree"), "own")
    run.sh(f"python3 tests/vm/mouse.py warp {own['x'] + own['width'] // 2} {own['y'] + own['height'] // 2} 1280 720", root=True)
    time.sleep(0.5)
    cursor_frames = lambda: int(run.sh("grep -c 'cursor frame' /tmp/cursor.log"))
    before = cursor_frames()
    time.sleep(2)
    frames = cursor_frames() - before
    run.check("its own cursor standing still gets frame callbacks (2 s)", 20 <= frames <= 200, str(frames))

    run.stop()
    run.sh(f"echo 0 >{gpu}/enabled", root=True)


def quiet_frames(run):
    """A frame on a quiet monitor that nobody waits for (a clock) does not wake ri3 at its flip; what comes next is shown
    all the same."""
    gpu = add_vkms(run)
    run.start(config="output Virtual-1 disable\noutput Virtual-3 mode 1280x720\n")
    run.eventually("vkms monitor is active", lambda: list(run.outputs()), ["Virtual-3"])
    # A dot every 0.4 s, as a bar's clock changes now and then.
    run.write("/tmp/ticks.sh", "#!/bin/sh\nwhile sleep 0.4; do printf .; done")
    run.sh("chmod +x /tmp/ticks.sh")
    run.color_window("ticks", "203040", command="/tmp/ticks.sh")
    time.sleep(1)

    def counts():
        out = json.loads(run.msg("-t frames"))["outputs"]["Virtual-3"]
        return out["frames"], out["unwatched_flips"]

    (frames0, unwatched0), started = counts(), time.monotonic()
    time.sleep(4)
    (frames1, unwatched1), took = counts(), time.monotonic() - started
    frames, unwatched = frames1 - frames0, unwatched1 - unwatched0
    details = f"{frames} frames, {unwatched} flips not watched in {took:.1f} s"
    run.check("every dot is shown", frames >= int(took / 0.4) - 2, details)
    run.check("most of their flips did not wake ri3", unwatched >= frames // 2, details)
    # Changes at any moment between the dots, also before the flip of a dot's frame, reach the monitor as at any time
    # (vkms cannot be looked at: ri3 tells when).
    run.color_window("other", "405060")
    presented = []
    for n in range(10):
        time.sleep(0.11 + 0.037 * n)
        run.msg(f"'focus {'left' if n % 2 else 'right'}'")
        time.sleep(0.2)
        change = next(c for c in reversed(json.loads(run.msg("-t timings"))) if c["cause"].startswith("focus"))
        presented.append(change.get("presented"))
    print(f"      quiet_frames: {details}; focus changes presented after {presented} ms", flush=True)
    run.check("changes between the dots are on the monitor within 60 ms",
              all(p is not None and p <= 60 for p in presented), str(presented))
    run.stop()
    run.sh(f"echo 0 >{gpu}/enabled", root=True)


def gestures(run):
    """Swipes, pinches and holds on a touchpad reach the window under the pointer."""
    run.start()
    client = "target/debug/examples/protocols_client"
    run.msg(f"exec '{client} gestures touchpad >/tmp/gestures'")
    run.wait(lambda: "touchpad" in run.windows())
    # Into the window, wherever the pointer was: a virtual pointer goes where it is told, unlike accelerated motion.
    run.msg(f"exec '{client} vpointer abs 500 400'")
    said = lambda: run.sh("cat /tmp/gestures")
    run.eventually("the pointer is in the window", lambda: "enter" in said())
    run.sh("python3 tests/vm/touchpad.py swipe 3", root=True)
    run.eventually("a swipe with three fingers", lambda: "swipe begin 3" in said() and "swipe end" in said())
    run.sh("python3 tests/vm/touchpad.py pinch", root=True)
    run.eventually("a pinch", lambda: "pinch begin 2" in said() and "pinch end" in said())
    run.sh("python3 tests/vm/touchpad.py hold 2", root=True)
    run.eventually("a hold", lambda: "hold begin 2" in said())
    run.stop()


def tablet(run):
    """Stylus proximity, motion, pressure, tilt and buttons from a drawing tablet reach the window under the stylus."""
    run.start()
    client = "target/debug/examples/protocols_client"
    run.msg(f"exec '{client} tablet canvas >/tmp/tablet'")
    run.wait(lambda: "canvas" in run.windows())
    said = lambda: run.sh("cat /tmp/tablet")
    run.sh("python3 tests/vm/tablet.py stroke", root=True)
    run.eventually("tablet announced", lambda: "tablet name ri3 test tablet" in said())
    run.eventually("tool announced", lambda: "tool added" in said())
    run.eventually("proximity in and out", lambda: "proximity_in" in said() and "proximity_out" in said())
    run.eventually("tip down and up", lambda: "down" in said() and "up" in said())
    run.eventually("tablet motion received", lambda: "tablet_motion " in said())
    run.eventually(
        "non-zero pressure",
        lambda: any(
            line.startswith("pressure ") and int(line.split()[1]) > 0
            for line in said().splitlines()
        ),
    )
    run.eventually(
        "non-zero tilt",
        lambda: any(
            line.startswith("tilt ") and any(abs(float(v)) > 0.5 for v in line.split()[1:3])
            for line in said().splitlines()
        ),
    )
    run.eventually(
        "stylus button pressed and released",
        lambda: "Pressed" in said() and "Released" in said() and "button 331" in said(),
    )
    run.check(
        "tablet client gets no duplicate pointer events",
        not any(
            line.startswith("motion ") or line.startswith("button 272 ")
            for line in said().splitlines()
        ),
        said(),
    )

    # A client without a tablet seat receives emulated pointer motion and clicks instead.
    run.msg("'[title=canvas] kill'")
    run.eventually("canvas closed", lambda: "canvas" in run.windows(), False)
    run.msg(f"exec '{client} pointer plain >/tmp/plain'")
    run.wait(lambda: "plain" in run.windows())
    plain = lambda: run.sh("cat /tmp/plain")
    run.sh("python3 tests/vm/tablet.py stroke", root=True)
    run.eventually("non-tablet client gets emulated pointer motion", lambda: "motion " in plain())
    run.eventually(
        "non-tablet client gets emulated left click on tip",
        lambda: "button 272 pressed" in plain() and "button 272 released" in plain(),
    )
    run.eventually(
        "non-tablet client gets emulated right click on stylus button",
        lambda: "button 273 pressed" in plain() and "button 273 released" in plain(),
    )
    kept = lambda: run.sh("ls -l /proc/$(pgrep -x ri3)/fd | grep -c '/dev/input/.*(deleted)'", root=True)
    run.eventually("ri3 keeps nothing open of the unplugged tablet", kept, "0")
    run.stop()


def crash(run):
    """ri3 dies without a chance to clean up."""
    # Plain ri3 also under RI3_VM_PROGRAM=ri3-session, which would start it again (that is `hung`).
    run.start(program="ri3")
    run.color_window("red", "aa0000")
    run.sh("pkill -9 -x ri3")
    run.eventually("killed", run.exit_code, "137")
    run.eventually("the console is back", run.primary_plane_owner, "[fbcon]")
    run.check("its keyboard works", run.typed("alive"))
    run.vm.key("ctrl-alt-f2")
    run.eventually("consoles can be switched", run.active_vt, "tty2")
    run.vm.key("ctrl-alt-f1")
    run.eventually("and back", run.active_vt, "tty1")
    run.start(program="ri3")
    run.check("ri3 starts again", run.primary_plane_owner() == "ri3")
    sockets = run.sh("ls -d /run/user/1000/ri3/ipc-socket.*").split()
    run.check("the dead one's socket is cleaned up", len(sockets) == 1, sockets)
    run.stop()


def xwayland_stuck(run):
    """Xwayland stops answering while X11 windows change: ri3 ends it and goes on, and the next X11 app gets a new one."""
    run.start(program="ri3-session", env="RUST_LOG=info,ri3::watchdog=debug")
    run.color_window("red", "aa0000")
    for i in range(8):
        run.msg(f"'exec xterm -T x{i} -e sleep infinity'")
    run.eventually("X11 windows", lambda: sum(title.startswith("x") for title in run.windows()), 8, timeout=10)
    xwayland = run.sh("pgrep -x -P $(pgrep -x ri3-session) Xwayland")
    run.sh(f"kill -STOP {xwayland}")
    socket = "I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*)"
    commands = "'[title=x1] fullscreen toggle; layout toggle split; focus left'"
    answered = run.sh(f"for i in $(seq 30); do {socket} timeout 20 target/debug/ri3-msg {commands}; done")
    run.check("ri3 answers", answered.count("true") == 90, answered)
    if not run.eventually("it ended Xwayland", lambda: run.sh(f"ps -o stat= -p {xwayland}") in ("", "Z"), timeout=10):
        print(run.sh("for t in /proc/$(pgrep -x ri3)/task/*; do echo $(cat $t/comm) $(cat $t/syscall); done", root=True))
    run.check("and says why", "Xwayland does not answer" in run.log())
    run.eventually("the user is told", lambda: run.sh("pgrep -c -x ri3-nagbar"), "1")
    run.color_window("blue", "0000aa")
    run.eventually("Wayland apps go on", lambda: run.shows("0000aa", at_least=20))
    run.msg("'exec xterm -T again -e sleep infinity'")
    run.eventually("the next X11 app gets a new Xwayland", lambda: "again" in run.windows(), timeout=10)
    # What ending Xwayland leads to.
    run.stop(expected=["Xwayland does not answer", "_XWAYLAND_ALLOW_COMMITS", "Broken pipe", "Connection reset by peer",
                       "Event thread exited", "lost the connection to Xwayland"])


def hung(run):
    """ri3 stops answering: ri3-session replaces it, and the apps are still there."""
    run.start(BAR, program="ri3-session")
    run.color_window("red", "aa0000", "cat >/tmp/kept")
    old = run.sh("pgrep -x ri3")
    run.sh(f"kill -STOP {old}")
    run.eventually("a new ri3", lambda: run.sh("pgrep -x ri3") not in ("", old), timeout=20)
    run.eventually("the window is on the monitor again", lambda: run.shows("aa0000", at_least=50), timeout=10)
    run.check("ri3-session says why", "has not answered for 10 seconds" in run.log())
    run.vm.type("alive\n")
    run.eventually("typing reaches it", lambda: run.sh("tail -n1 /tmp/kept"), "alive")
    run.eventually("there is one bar", lambda: run.sh("pgrep -c -x i3bar"), "1")
    run.stop()


def hung_x11(run):
    """The compositor dies while a healthy Xwayland takes a moment to answer the keeper."""
    run.start(program="ri3-session")
    run.msg("'exec xterm -T kept -e sleep infinity'")
    run.eventually("X11 window", lambda: "kept" in run.windows(), timeout=10)
    old = run.sh("pgrep -x ri3")
    x11 = run.sh("pgrep -x -P $(pgrep -x ri3-session) Xwayland")
    term = run.sh("pgrep -x xterm")
    # Keep the X11 probe in poll when SIGCHLD announces ri3's death, well within its 2 s timeout.
    run.sh(f"kill -STOP {old}; sleep 9.7; kill -STOP {x11}; sleep 0.6; kill -CONT {x11}", timeout=15)
    run.eventually("a new ri3", lambda: run.sh("pgrep -x ri3") not in ("", old), timeout=10)
    run.eventually("the X11 window survives", lambda: "kept" in run.windows(), timeout=10)
    run.check("same xterm", term and run.sh("pgrep -x xterm") == term)
    run.check("same Xwayland", run.sh("pgrep -x -P $(pgrep -x ri3-session) Xwayland") == x11)
    run.check("the probe succeeded", "Xwayland does not answer either" not in run.log())
    run.stop()


def wait_restart(run, end):
    """Does something that ends ri3 and waits for the next one's desktop."""
    old, desktops = run.sh("pgrep -x ri3"), run.log().count("desktop is back")
    end()
    if not run.wait(lambda: run.log().count("desktop is back") > desktops, 8):
        raise Failed(f"ri3 did not come back (before: {old}, now: {run.sh('pgrep -x ri3')})\n{run.log()[-3000:]}")


def restart(run):
    """A new ri3 takes over while apps are open, also when the old one crashed. The monitors do not notice."""
    vm = run.vm
    run.start(BAR, program="ri3-session")
    run.color_window("red", "aa0000", "cat >/tmp/kept")
    run.color_window("green", "00aa00")
    run.msg("'[title=red] focus; resize set width 30 ppt'")
    run.eventually("two windows", lambda: run.shows("00aa00", at_least=60))
    run.eventually("and a bar", lambda: run.shows("123456", at_least=1))
    vm.move(40, 40)
    time.sleep(0.3)

    def is_seamless(what, end, heads=(0,)):
        with Watch(run, heads) as watch:
            wait_restart(run, end)
            time.sleep(0.2)
        run.check(f"{what}: the monitors keep their signal and picture", watch.interruptions == [], watch.interruptions)
        for head in heads:
            run.check(f"{what}: monitor {head} never shows anything else", watch.changed(head) < 0.5,
                      f"{watch.changed(head):.1f}% changed")

    def types(what, code):
        vm.type(f"{code}\n")
        run.eventually(f"{what}: typing reaches the window that had the focus", lambda: run.sh("tail -n1 /tmp/kept"), code)
        time.sleep(0.3)  # for what the terminal shows of it

    bar = run.sh("pgrep -x i3bar")
    is_seamless("restart", lambda: run.msg("restart"))
    run.check("the bar goes on", run.sh("pgrep -x i3bar") == bar, run.sh("pgrep -x i3bar"))
    run.msg("workspace 5")
    # Its buttons are at the left end: the focused one is blue.
    blue = lambda: [x for x in range(80) if vm.shot().pixel(x, 790) == "285577"]
    run.eventually("and follows the workspaces", lambda: bool(blue()) and min(blue()) > 10)
    run.msg("workspace 1")
    types("restart", "one")
    run.msg("'[title=green] fullscreen enable'")
    run.eventually("fullscreen", lambda: run.shows("00aa00", at_least=99))
    is_seamless("restart with a fullscreen window", lambda: run.msg("restart"))
    run.msg("'[title=green] fullscreen disable; [title=red] focus'")

    run.msg("workspace 3")
    run.msg("""'exec xterm -T x11 -bg "#aa00aa" -e sleep infinity'""")
    run.eventually("an X11 window", lambda: run.shows("aa00aa", at_least=90), timeout=8)
    time.sleep(0.3)
    is_seamless("restart with an X11 window", lambda: run.msg("restart"))
    run.msg("'[title=x11] kill'")
    run.eventually("it can be closed", lambda: "x11" in run.windows(), False)
    run.msg("workspace 1")
    run.eventually("back", lambda: run.shows("00aa00", at_least=60))

    vm.monitors[1].plug(1024, 768)
    run.eventually("a second monitor", lambda: len(run.outputs()), 2)
    run.eventually("with a bar", lambda: vm.shot(1).pixel(500, 766), "123456")
    time.sleep(0.3)
    is_seamless("restart with two monitors", lambda: run.msg("restart"), heads=(0, 1))
    vm.monitors[1].plug(0, 0)
    run.eventually("one monitor again", lambda: len(run.outputs()), 1)

    before = vm.shot()
    with Watch(run) as watch:
        wait_restart(run, lambda: run.sh("pkill -ABRT -x ri3"))
    run.check("crash: the monitors keep their signal and picture", watch.interruptions == [], watch.interruptions)
    run.check("crash: they are never black", not any(p.share("000000") > 50 for p in watch.pictures[0]))
    run.eventually("the user is told", lambda: run.sh("pgrep -c -x ri3-nagbar"), "1")
    run.sh("pkill -x ri3-nagbar")
    run.eventually("crash: the picture is the same", lambda: vm.shot().pixels == before.pixels)
    types("crash", "two")

    run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
    run.eventually("locked", lambda: run.shows(LOCK_COLOR, at_least=99))
    is_seamless("restart while locked", lambda: run.msg("restart"))
    is_seamless("crash while locked", lambda: run.sh("pkill -ABRT -x ri3"))
    run.eventually("it is still locked", lambda: run.shows(LOCK_COLOR, at_least=99))
    vm.key("ret")
    vm.type("x\n")
    run.eventually("and can be unlocked", lambda: run.shows("00aa00", at_least=60))
    run.stop()
    run.check("the windows are gone with it", run.sh("pgrep foot") == "", run.sh("pgrep -a foot"))
    run.check("the console is back", run.primary_plane_owner() == "[fbcon]", run.primary_plane_owner())


def restart_late_bar(run):
    """ri3 restarts while locked with the monitor off, and gives the bar its size later than ri3-session waits for it
    (RI3_LAYER_CONFIGURE_DELAY_MS). The bar draws meanwhile, as it reconnects to ri3: on 2026-12-20 that ended it."""
    vm = run.vm
    run.start(BAR, env="RI3_LAYER_CONFIGURE_DELAY_MS=1500", program="ri3-session")
    run.color_window("red", "aa0000")
    bar = lambda: vm.shot().pixel(400, vm.shot().height - 5)
    run.eventually("a bar", bar, "123456")
    before = run.sh("pgrep -x i3bar")
    run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
    run.eventually("locked", lambda: run.shows(LOCK_COLOR, at_least=99))
    # It forks a child that checks passwords.
    locker = run.sh("pgrep -o -x swaylock")
    run.msg("'output * power off'")
    run.eventually("the monitor is off", lambda: run.crtcs()[0], False)
    old = run.sh("pgrep -x ri3")
    run.msg("restart")
    run.wait(lambda: run.sh("pgrep -x ri3") not in ("", old))
    time.sleep(3)  # ri3-session waits a second for the size, which comes after one and a half
    run.check("the bar goes on", run.sh("pgrep -x i3bar") == before, run.sh("pgrep -x i3bar"))
    ended = [line for line in run.log().splitlines() if "disconnected" in line]
    run.check("no app was ended for what it drew", not ended, "\n".join(ended))
    run.check("the locker goes on", run.sh("pgrep -o -x swaylock") == locker, run.sh("pgrep -a -x swaylock"))
    vm.move(5, 5)
    run.eventually("the monitor is on again, still locked", lambda: run.shows(LOCK_COLOR, at_least=99))
    vm.key("ret")  # The test user has no password.
    vm.type("x\n")
    run.eventually("unlocked", lambda: run.shows("aa0000", at_least=30))
    run.eventually("with the bar", bar, "123456")
    run.stop()


def restart_input(run):
    """Typing and moving the mouse while ri3 restarts."""
    vm = run.vm
    run.start(program="ri3-session")
    run.color_window("red", "aa0000", "cat >/tmp/kept")

    def key(name, down):
        vm.command("input-send-event", events=[{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": name}}}])

    def type_over_restart(text):
        """Types while ri3 restarts, until it is back."""
        typing = threading.Event()

        def restart_later():
            typing.wait()
            # The test driver's connection to the guest is this thread's for now, the other one only uses the keyboard.
            wait_restart(run, lambda: run.msg("restart"))

        thread = threading.Thread(target=restart_later)
        thread.start()
        typed = ""
        while thread.is_alive() or len(typed) % len(text):
            char = text[len(typed) % len(text)]
            # Like a person: a key stays down for a moment.
            key(KEYS.get(char, char), True)
            time.sleep(0.015)
            key(KEYS.get(char, char), False)
            typed += char
            typing.set()
            time.sleep(0.01)
        thread.join()
        vm.type("\n")
        return typed

    for attempt in range(5):
        typed = type_over_restart("the quick brown fox ")
        run.eventually(f"nothing typed gets lost or doubled ({attempt + 1})", lambda: run.sh("tail -n1 /tmp/kept"), typed.strip())

    key("shift", True)
    wait_restart(run, lambda: run.msg("restart"))
    vm.type("held")
    key("shift", False)
    time.sleep(0.1)
    vm.type("free\n")
    run.eventually("Shift stays down for as long as it is held", lambda: run.sh("tail -n1 /tmp/kept"), "HELDfree")
    key("z", True)
    wait_restart(run, lambda: run.msg("restart"))
    time.sleep(1)  # Longer than keys take to repeat.
    key("z", False)
    vm.type("\n")
    run.eventually("a letter that is held does not repeat forever", lambda: len(run.sh("tail -n1 /tmp/kept")) < 100)
    time.sleep(0.2)
    size = run.sh("stat -c %s /tmp/kept")
    time.sleep(0.7)
    run.check("and is not stuck", run.sh("stat -c %s /tmp/kept") == size)

    run.color_window("green", "00aa00")
    vm.move(-3000, -3000)
    vm.move(1000, 300)
    time.sleep(0.3)
    run.msg("'[title=red] focus'")
    wait_restart(run, lambda: run.msg("restart"))
    vm.move(0, 10)
    run.eventually("the pointer is where it was", run.focused, "green")
    run.stop()


def restart_apps(run, keeper="ri3-session"):
    """Everyday apps keep their places over restarts: Chromium, GTK 3 (xfce4-terminal, gtk3-demo), foot, in tabs, and an
    app with two windows with icons, like Chromium with two (`restart_client`)."""
    run.start(BAR, env="RI3_PROGRAM=/src/target/debug/ri3", program=keeper)
    run.msg("'exec foot -T term'")
    run.wait(lambda: "term" in run.windows())
    run.msg("'split h; layout tabbed'")
    run.msg("exec xfce4-terminal --disable-server -T xfce")
    run.msg("exec gtk3-demo")
    run.msg("'exec chromium --no-sandbox --test-type --no-first-run --user-data-dir=/tmp/chromium-profile about:blank 2>/dev/null'")
    run.msg("'exec /src/target/debug/examples/restart_client one two >/tmp/restart_client 2>&1'")
    # The two windows of restart_client are told apart by their titles; other apps may change theirs.
    title = lambda c: c["name"] if c.get("app_id") == "restart_client" else ""
    places = lambda: sorted((c["id"], c.get("app_id") or "", title(c)) for c in leaves(run.get("tree")))
    run.wait(lambda: len(places()) >= 6, 20)
    time.sleep(2)
    before = places()
    run.check("six windows", len(before) == 6, before)
    for time_ in ("first", "second", "third"):
        old = run.sh("pgrep -x ri3")
        run.msg("restart")
        run.wait(lambda: run.sh("pgrep -x ri3") not in ("", old))
        time.sleep(3)
        run.check(f"{time_} restart: every window back in its place", places() == before, places())
        run.check("no window left out", "did not come back" not in run.log(), run.log().count("did not come back"))
    run.check("no app was disconnected", "protocol error" not in run.log(), run.log().count("protocol error"))
    run.stop()


def restart_apps_old(run):
    """The same under an older ri3-session, if target/vm/old-ri3-session has one: the developer's is from their last
    login."""
    if run.sh("ls target/vm/old-ri3-session 2>/dev/null"):
        restart_apps(run, "../vm/old-ri3-session")


def leaves(node):
    """Containers with a window."""
    if node.get("window") or node.get("app_id"):
        yield node
    for child in node["nodes"] + node["floating_nodes"]:
        yield from leaves(child)


def restart_plain(run):
    """ri3 restarts on its own: under a ri3-session from before it could hold the seat. The console shows in between,
    but the monitors keep their signal."""
    vm = run.vm
    run.write("/tmp/plain-ri3", """#!/bin/sh
eval "exec $RI3_KEEPER_SEAT_FD>&-"
unset RI3_KEEPER_SEAT_FD RI3_KEEPER_WAIT
exec /src/target/debug/ri3 "$@\"""")
    run.sh("chmod +x /tmp/plain-ri3")
    run.start(BAR, env="RI3_PROGRAM=/tmp/plain-ri3", program="ri3-session")
    run.color_window("red", "aa0000", "cat >/tmp/kept")
    run.eventually("and a bar", lambda: run.shows("123456", at_least=1))
    time.sleep(0.3)
    with Watch(run) as watch:
        wait_restart(run, lambda: run.msg("restart"))
    run.check("the monitors keep their signal", watch.signal_stays(), watch.interruptions)
    run.eventually("the picture is the same", lambda: vm.shot().pixels == watch.before[0].pixels)
    vm.type("one\n")
    run.eventually("typing reaches the window", lambda: run.sh("tail -n1 /tmp/kept"), "one")
    run.stop()


def restart_away(run):
    """ri3 restarts or crashes while nobody looks: on another console, with the monitors off."""
    vm = run.vm
    run.start(program="ri3-session")
    run.color_window("red", "aa0000", "cat >/tmp/kept")
    run.msg("'output * power off'")
    run.eventually("the monitors are off", run.crtcs, [False, False])
    old = run.sh("pgrep -x ri3")
    run.msg("restart")
    # Both run for a moment.
    run.eventually("another ri3 runs", lambda: old not in run.sh("pgrep -x ri3").split() and '"human_readable"' in run.msg("-t get_version"), timeout=8)
    run.eventually("with the window", run.focused, "red")
    run.check("they stay off", run.crtcs() == [False, False], run.crtcs())
    vm.move(5, 5)
    run.eventually("the mouse turns them on", lambda: run.shows("aa0000"))

    vm.key("ctrl-alt-f2")
    run.eventually("away", run.active_vt, "tty2")
    run.wait_shell("tty2")
    old = run.sh("pgrep -x ri3")
    run.msg("restart")
    time.sleep(0.5)
    run.check("ri3 does not restart behind another console", run.sh("pgrep -x ri3") == old)
    run.check("the console takes input", run.typed("tty2"))
    wait_restart(run, lambda: vm.key("ctrl-alt-f1"))
    run.check("but once the user is back", run.sh("pgrep -x ri3") != old)
    run.eventually("the picture is back", lambda: run.shows("aa0000"))
    vm.type("one\n")
    run.eventually("and the keyboard", lambda: run.sh("tail -n1 /tmp/kept"), "one")

    vm.key("ctrl-alt-f2")
    run.eventually("away again", run.active_vt, "tty2")
    run.sh("pkill -ABRT -x ri3")
    run.eventually("after a crash the next ri3 waits", lambda: "waiting for this virtual terminal" in run.log())
    run.check("the console is undisturbed", run.primary_plane_owner() == "[fbcon]" and run.typed("tty2"))
    wait_restart(run, lambda: vm.key("ctrl-alt-f1"))
    run.sh("pkill -x ri3-nagbar")
    vm.type("two\n")
    run.eventually("and goes on when the user is back", lambda: run.sh("tail -n1 /tmp/kept"), "two")
    run.eventually("with the picture", lambda: run.shows("aa0000"))
    run.stop()


def restart_never(run):
    """No ri3 that works anymore: the picture does not stay frozen."""
    run.start(BAR, program="ri3-session")
    run.color_window("red", "aa0000")
    for crash in range(5):
        old = run.sh("pgrep -x ri3")
        run.sh("pkill -ABRT -x ri3")
        run.wait(lambda: run.exit_code() or run.sh("pgrep -x ri3") not in ("", old), 8)
        run.wait(lambda: run.exit_code() or "starting" in run.log().rsplit("ri3 crashed", 1)[-1], 2)
        run.wait(lambda: run.exit_code() or "input device" in run.log().rsplit("ri3 crashed", 1)[-1], 8)
        if crash < 4:
            # From the third crash on ri3 knows nothing of the previous one's.
            run.eventually("there is one bar", lambda: run.sh("pgrep -c -x i3bar"), "1")
        time.sleep(0.3)
    run.eventually("ri3-session gives up", run.exit_code, "1")
    run.check("and says so", "ri3 keeps crashing" in run.log())
    run.eventually("the console is back", run.primary_plane_owner, "[fbcon]")
    run.check("its keyboard works", run.typed("alive"))
    run.vm.key("ctrl-alt-f2")
    run.eventually("consoles can be switched", run.active_vt, "tty2")
    run.vm.key("ctrl-alt-f1")
    run.eventually("and back", run.active_vt, "tty1")


def install_portal(run, *apps):
    """Sets the desktop portal up as docs/running.md says, and installs programs it should know."""
    run.sh("""cp /src/contrib/ri3.portal /usr/share/xdg-desktop-portal/portals/
        cp /src/contrib/ri3-portals.conf /usr/share/xdg-desktop-portal/""", root=True)
    for app in apps:
        run.sh(f"printf '[Desktop Entry]\\nType=Application\\nName={app}\\nExec=true\\n' "
               f">/usr/share/applications/org.ri3.{app}.desktop", root=True)
    # It asks ri3 once what it can do, like a service left over from another session.
    run.sh("systemctl --user stop xdg-desktop-portal xdg-desktop-portal-gtk")


def app_shortcuts(run):
    """An app's shortcuts (the GlobalShortcuts portal) on a real keyboard and mouse: push-to-talk on a single key."""
    vm = run.vm
    install_portal(run, "Talk")
    run.write("/tmp/talk.sh", "sleep 1000 | /src/target/debug/examples/shortcuts_client org.ri3.Talk "
              "'talk=Talk while held=Scroll_Lock' 'caps=Caps=Caps_Lock' 'button=Button' >/tmp/talk 2>&1")
    run.start("""bindsym --whole-window button8 global org.ri3.Talk button
        focus_follows_mouse no""", program="ri3-session")
    seen = 0

    def heard(wait=0.15):
        """What the app heard since the last look, without times."""
        nonlocal seen
        time.sleep(wait)
        lines = re.findall(r"^(pressed|released) (\w+) (\d+)", run.sh("cat /tmp/talk"), re.M)
        new, seen = lines[seen:], len(lines)
        return [f"{what} {shortcut}" for what, shortcut, _ in new]

    run.msg("'exec /src/target/debug/examples/test_client keys typed >>/tmp/keys'")
    run.eventually("a window", lambda: len(run.windows()), 1)
    run.msg("exec sh /tmp/talk.sh")
    run.eventually("the app asks for keys", lambda: '"org.ri3.Talk"' in run.msg("-t shortcuts | jq .question.app_id"), timeout=15)
    time.sleep(0.8)
    vm.shot(0, f"{OUT}/app_shortcuts-question.png")
    vm.key("ret")
    run.eventually("Enter allows them", lambda: "ready" in run.sh("cat /tmp/talk"))
    run.sh("truncate -s 0 /tmp/keys")

    vm.press("scroll_lock", True)
    run.eventually("pressed", heard, ["pressed talk"])
    # More different characters than there are keys before ScrollLock: the typing program uses its number too.
    text = "".join(map(chr, [*range(33, 127)]))
    run.write("/tmp/text", text)
    run.sh("WAYLAND_DISPLAY=wayland-1 wtype - </tmp/text")
    run.check("held while a program types", heard() == [])
    typed = run.sh("grep -c ^key /tmp/keys")
    run.check("which loses nothing", typed == str(len(text) + 1), f"{typed} of {len(text) + 1} keys")  # and the line's end
    run.sh("truncate -s 0 /tmp/keys")
    vm.press("a", True)
    vm.press("a", False)
    vm.press("scroll_lock", False)
    run.eventually("released", heard, ["released talk"])
    run.check("the window only gets the other key", run.sh("cat /tmp/keys") == "key a\nup a", run.sh("cat /tmp/keys"))

    for round in (1, 2):
        vm.press("caps_lock", True)
        vm.press("caps_lock", False)
    run.check("CapsLock can be such a key", heard() == ["pressed caps", "released caps"] * 2)
    run.sh("truncate -s 0 /tmp/keys")
    vm.key("caps_lock")
    vm.key("b")
    run.eventually("and locks nothing then", lambda: run.sh("cat /tmp/keys"), "key b\nup b")
    heard()

    vm.move(600, 400)  # Off the window's border.
    vm.button("side", True)
    run.eventually("a mouse button from the config", heard, ["pressed button"])
    vm.button("side", False)
    run.eventually("is held too", heard, ["released button"])

    vm.press("scroll_lock", True)
    run.eventually("pressed again", heard, ["pressed talk"])
    vm.key("ctrl-alt-f2")
    run.eventually("leaving for another console", run.active_vt, "tty2")
    run.check("releases it", heard() == ["released talk"])
    vm.press("scroll_lock", False)
    vm.key("ctrl-alt-f1")
    run.eventually("back", run.primary_plane_owner, "ri3")
    vm.press("scroll_lock", True)
    run.eventually("it works", heard, ["pressed talk"])
    run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
    run.eventually("locking", lambda: run.shows(LOCK_COLOR, at_least=99))
    run.check("releases it", heard() == ["released talk"])
    vm.press("scroll_lock", False)
    vm.key("scroll_lock")
    run.check("nothing while locked", heard() == [])
    vm.key("ret")
    vm.type("x\n")
    run.eventually("unlocked", lambda: run.shows(LOCK_COLOR), False)

    for what, end in (("restart", lambda: run.msg("restart")), ("crash", lambda: run.sh("pkill -ABRT -x ri3"))):
        vm.press("scroll_lock", True)
        run.eventually(f"{what}: held", heard, ["pressed talk"])
        time.sleep(0.7)  # A crash forgets what happened in the last half second.
        # A restart waits for keys, but not for ever.
        wait_restart(run, end)
        run.eventually("released", heard, ["released talk"])
        vm.press("scroll_lock", False)
        time.sleep(0.5)
        run.check("the late release is nobody's", heard() == [])
        vm.key("scroll_lock")
        run.eventually("the app still has its key", heard, ["pressed talk", "released talk"])
    run.sh("pkill -x ri3-nagbar")
    run.check("the key is not in the log", "Scroll_Lock" not in run.log() and "scroll lock" not in run.log().lower())
    run.stop()
    run.eventually("the app is told that it is over", lambda: run.sh("tail -n1 /tmp/talk"), "closed")


def screenshots(run):
    """Pictures and colors of the screen for apps (the Screenshot portal): who agrees, with a real mouse; sandboxed apps."""
    vm = run.vm
    install_portal(run, "Shooter", "Boxed")
    client = "/src/target/debug/examples/screenshot_client"
    pictures = "python3 /src/tests/e2e/pictures.py"
    # What flatpak does for the portal to know its apps: a file in the sandbox, and another one saying who runs in it.
    run.write("/tmp/flatpak-info", "[Application]\nname=org.ri3.Boxed\n[Instance]\ninstance-id=4711")
    run.write("/tmp/boxed", f"""mkdir -p $XDG_RUNTIME_DIR/.flatpak/4711
        exec bwrap --unshare-user --unshare-pid --ro-bind /usr /usr --symlink usr/lib /lib --symlink usr/lib /lib64 \\
            --symlink usr/bin /bin --ro-bind /etc /etc --proc /proc --dev /dev --bind /run /run --bind /tmp /tmp \\
            --ro-bind /src /src --ro-bind /tmp/flatpak-info /.flatpak-info --info-fd 9 \\
            {client} "$@" 9>$XDG_RUNTIME_DIR/.flatpak/4711/bwrapinfo.json""")
    run.start("output Virtual-1 scale 1.5\ninput type:pointer accel_profile flat\nfocus_follows_mouse no\n"
              'for_window [class="xdg-desktop-portal-gtk"] floating enable\n')
    run.color_window("red", "aa0000")

    def ask(command):
        run.sh("rm -f /tmp/answer /tmp/shot.png")
        run.msg(f"'exec {command} >/tmp/answer 2>&1'")

    def answer():
        return run.sh("cut -d\" \" -f1-2 /tmp/answer 2>/dev/null | sed 's/ file.*//'")

    def dialog():
        return run.msg("-t get_tree | grep -c xdg-desktop-portal-gtk") != "0"

    def question():
        return run.msg("-t screenshot | jq -r .question.wanted")

    def picture(*args):
        return run.sh(" ".join([pictures, "/tmp/shot.png", *map(str, args)]) + " 2>/dev/null")

    def to(x, y):
        """Moves the pointer to a place, from the corner the screen ends at."""
        vm.move(-4000, -4000)
        vm.move(x, y)

    ask(f"{client} --app org.ri3.Shooter shot --copy /tmp/shot.png")
    run.eventually("an app asks for a picture, the portal asks the user", dialog, timeout=15)
    time.sleep(0.7)
    vm.shot(0, f"{OUT}/screenshots-dialog.png")
    vm.key("tab")
    vm.key("ret")
    run.eventually("agreed", answer, "uri")
    run.check("the whole screen", picture() == "1280x800", picture())
    run.check("without the dialog", picture(640, 400) == "aa0000", picture(640, 400))

    ask(f"sh /tmp/boxed shot --copy /tmp/shot.png")
    run.eventually("so it does for a sandboxed app", dialog)
    time.sleep(0.7)
    vm.key("ret")
    run.eventually("which the user refuses", answer, "refused 2")
    run.check("it gets no picture", picture() == "no picture", picture())
    ask(f"sh /tmp/boxed shot --copy /tmp/shot.png")
    run.eventually("not at the next try either", answer, "refused 2")
    run.check("without being asked again", not dialog())

    ask(f"sh /tmp/boxed shot --interactive --copy /tmp/shot.png")
    run.eventually("it may let the user choose", question, "picture")
    to(100, 60)
    vm.button("left", True)
    vm.move(150, 70)
    vm.move(50, 30)
    time.sleep(0.2)
    vm.shot(0, f"{OUT}/screenshots-area.png")
    vm.button("left", False)
    run.eventually("an area dragged with the mouse", answer, "uri")
    run.check("at the monitor's resolution", (picture(), picture(5, 5), picture(295, 145)) == ("300x150", "aa0000", "aa0000"),
              (picture(), picture(5, 5), picture(295, 145)))
    address = run.sh("cat /tmp/answer")
    run.check("read through the documents of the sandbox", "/run/user/1000/doc/" in address or "/run/flatpak/doc/" in address, address)

    ask(f"sh /tmp/boxed color")
    run.eventually("a color", question, "color")
    to(300, 200)
    time.sleep(0.2)
    vm.shot(0, f"{OUT}/screenshots-color.png")
    vm.click()
    run.eventually("by a click", answer, "color aa0000")

    run.color_window("green", "00aa00")  # On the right half.
    run.msg("'workspace 2'")
    run.msg("'exec env GTK_USE_PORTAL=1 python3 /src/tests/e2e/gtk-color.py >/tmp/answer 2>/dev/null'")
    run.eventually("GTK's color chooser, as in Firefox, asks", question, "color", timeout=15)
    run.msg("'workspace 1'")
    to(600, 200)
    vm.click()
    run.eventually("and gets the color", lambda: run.sh("tail -n1 /tmp/answer"), "picked 00aa00")
    run.msg("'workspace 3'")
    run.msg("'exec chromium --user-data-dir=/tmp/chromium --no-first-run file:///src/tests/e2e/eyedropper.html 2>/dev/null'")
    run.eventually("Chromium", lambda: any("eyedropper" in title for title in run.windows()), timeout=20)
    time.sleep(1.5)
    vm.key("spc")
    run.eventually("its EyeDropper asks", question, "color", timeout=8)
    run.msg("'workspace 1'")
    to(600, 200)
    vm.click()
    run.eventually("and gets the color", lambda: any("picked #00aa00" in title for title in run.windows()))
    run.stop()


def display_manager(run):
    """LightDM: logging in through its session wrapper, locking, logging out."""
    vm, config, log = run.vm, "/home/dev/.config/ri3", "/home/dev/.xsession-errors"
    run.sh("echo dev:secret | chpasswd; usermod -s /usr/bin/zsh dev", root=True)
    run.sh("sed 's|^Exec=.*|Exec=/src/target/debug/ri3-session --backend udev|' contrib/ri3.desktop"
           " >/usr/share/wayland-sessions/ri3.desktop", root=True)
    run.sh(f"mkdir -p {config}; echo 'export FROM_PROFILE=1' >/home/dev/.zprofile")
    run.sh("printf '[Seat:*]\nuser-session=ri3\n' >/etc/lightdm/lightdm.conf.d/60-session.conf", root=True)
    run.write(f"{config}/config", CONFIG + "exec env >/tmp/env.new && mv /tmp/env.new /tmp/env")
    run.log_file = log
    try:
        run.sh("systemctl start lightdm", root=True)
        greeter = lambda: vm.shot().share("ffffff") > 3  # Its white box on black.
        run.check("the login screen shows up", run.wait(greeter, 20))
        time.sleep(1.5)  # It takes the keyboard a moment after it is drawn.
        vm.type("secret\n")
        run.check("ri3 starts", run.wait(lambda: run.sh("cat /tmp/env 2>/dev/null"), 15), run.sh(f"tail -20 {log}"))
        env = run.sh("cat /tmp/env")
        for variable in ("XDG_CURRENT_DESKTOP=ri3", "XDG_SESSION_TYPE=wayland", "WAYLAND_DISPLAY=wayland-", "FROM_PROFILE=1",
                         "RI3_DOCS=/run/user/1000/ri3/AGENTS.md", "PATH=/run/user/1000/ri3/bin-"):
            run.check(f"programs get {variable}", variable in env, env)
        run.check("ri3 drives the monitor", run.primary_plane_owner() == "ri3", run.primary_plane_owner())
        run.check("its log is where the docs say", "ri3 is running" in run.sh(f"cat {log}"))
        vm.key("mod-ret")
        run.eventually("Mod+Return opens a terminal", lambda: len(run.windows()), 1)
        run.check("typing reaches it", run.typed("hello"))
        with Watch(run) as watch:
            wait_restart(run, lambda: run.msg("restart"))
        run.check("a restart does not disturb the monitors", watch.interruptions == [] and watch.changed() < 0.5,
                  f"{watch.interruptions}, {watch.changed():.1f}% changed")
        run.check("typing goes on", run.typed("again"))
        run.msg(f"exec swaylock -c {LOCK_COLOR} --no-unlock-indicator")
        run.eventually("locked", lambda: run.shows(LOCK_COLOR, at_least=99))
        vm.type("wrong\n")
        time.sleep(0.3)
        run.check("a wrong password does not unlock", run.shows(LOCK_COLOR, at_least=99))
        run.wait(lambda: False, 2.5)  # PAM makes one wait after a wrong password.
        vm.type("secret\n")
        run.eventually("the password does", lambda: run.shows("242424"))
        vm.key("ctrl-alt-backspace")
        run.check("logging out leads back to the login screen",
                  run.wait(lambda: not run.sh("pgrep -x ri3") and greeter(), 15))
    finally:
        run.sh(f"cp {log} /tmp/ri3.log")
        run.log_file = "/tmp/ri3.log"
        run.sh("systemctl stop lightdm; passwd -d dev; usermod -s /bin/bash dev; rm /usr/share/wayland-sessions/ri3.desktop", root=True)
        run.sh(f"rm -rf {config} /home/dev/.dmrc /home/dev/.zprofile")
        # It took the console's place.
        run.sh("systemctl start getty@tty1", root=True)
        vm.key("ctrl-alt-f1")
        run.eventually("the console is back", run.active_vt, "tty1")
        run.wait_shell("tty1")
        vm.type("cd /src\n")


def display_manager_after_x11(run):
    """LightDM: i3 on X with a GTK app, logging out, then ri3: its apps reach an accessibility bus of their own."""
    vm, log = run.vm, "/home/dev/.xsession-errors"
    greeter = lambda: vm.shot().share("ffffff") > 3  # Its white box on black.
    address = lambda: run.sh("gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.a11y.Bus.GetAddress"
                             " 2>/dev/null").strip("(',)")
    launcher = lambda: run.sh("systemctl --user show -p MainPID --value at-spi-dbus-bus.service")
    knows = lambda: run.sh(f"tr '\\0' '\\n' </proc/{launcher()}/environ | grep -E '^(WAYLAND_DISPLAY|DISPLAY)='"
                           " | sort | tr '\\n' ' '").strip()
    # What GTK's accessibility bridge (at-spi2-core's atspi-misc.c) says when it cannot use the bus.
    complaints = "grep -ihE 'accessibility bus|AT-SPI' /tmp/gtk-*.err"

    def log_in(session):
        """The login screen as LightDM starts it, with `session` chosen, and the password typed into it."""
        run.sh(f"printf '[Seat:*]\\nuser-session={session}\\n' >/etc/lightdm/lightdm.conf.d/60-session.conf;"
               " rm -f /var/lib/lightdm/.cache/lightdm-gtk-greeter/state; systemctl start lightdm", root=True)
        run.check(f"the login screen shows up for {session}", run.wait(greeter, 20))
        time.sleep(1.5)  # It takes the keyboard a moment after it is drawn.
        vm.type("secret\n")

    run.sh("echo dev:secret | chpasswd", root=True)
    run.sh("sed 's|^Exec=.*|Exec=/src/target/debug/ri3-session --backend udev|' contrib/ri3.desktop"
           " >/usr/share/wayland-sessions/ri3.desktop", root=True)
    # The user's systemd and D-Bus stay from one session to the next, as when the next login comes within systemd's
    # 10 s, or the user lingers: what X left there is what ri3 finds.
    run.sh("loginctl enable-linger dev", root=True)
    run.sh("systemctl --user stop at-spi-dbus-bus.service; systemctl --user unset-environment WAYLAND_DISPLAY")
    run.sh("mkdir -p /home/dev/.config/i3 /home/dev/.config/ri3; rm -f /tmp/env /tmp/gtk-*.err")
    run.write("/home/dev/.config/i3/config", "font pango:DejaVu Sans Mono 10\nexec gtk3-widget-factory 2>/tmp/gtk-x11.err")
    run.write("/home/dev/.config/ri3/config", CONFIG + "exec env >/tmp/env.new && mv /tmp/env.new /tmp/env")
    run.log_file = log
    try:
        log_in("i3")
        run.check("i3 starts with a GTK app", run.wait(lambda: run.sh("pgrep -x gtk3-widget-fac"), 20),
                  run.sh(f"tail -20 {log}"))
        run.check("which starts an accessibility bus for X", run.wait(lambda: "bus_0" in address(), 10), address())
        x11 = launcher()
        run.check("that knows only X", knows() == "DISPLAY=:0", knows())
        run.sh("i3-msg -s $(ls -t /run/user/1000/i3/ipc-socket.* | head -1) exit")
        run.eventually("logging out ends i3", lambda: run.sh("pgrep -x i3"), "", timeout=10)
        run.sh("systemctl stop lightdm", root=True)
        run.check("X's accessibility bus is still there", launcher() == x11, launcher())

        log_in("ri3")
        run.check("ri3 starts", run.wait(lambda: run.sh("cat /tmp/env 2>/dev/null"), 15), run.sh(f"tail -20 {log}"))
        env = dict(line.split("=", 1) for line in run.sh("cat /tmp/env").splitlines() if "=" in line)
        run.msg("'exec gtk3-widget-factory 2>/tmp/gtk-wayland.err'")
        run.msg("'exec env GDK_BACKEND=x11 gtk3-demo 2>/tmp/gtk-xwayland.err'")
        run.eventually("its GTK apps open, on Wayland and on X11", lambda: len(run.windows()), 2, timeout=20)
        time.sleep(1)  # GTK reaches for the accessibility bus as it starts.
        run.check("they find another accessibility bus than X's", launcher() not in ("0", x11), launcher())
        wanted = f"DISPLAY={env.get('DISPLAY')} WAYLAND_DISPLAY={env.get('WAYLAND_DISPLAY')}"
        run.check("one that knows ri3's Wayland and Xwayland", knows() == wanted, f"{knows()}, want {wanted}")
        ping = run.sh(f"gdbus call --address '{address()}' -d org.a11y.atspi.Registry"
                      " -o /org/a11y/atspi/accessible/root -m org.freedesktop.DBus.Peer.Ping 2>&1")
        run.check("its registry answers", ping == "()", ping)
        run.check("no app complains", run.sh(complaints) == "", run.sh(complaints))
        vm.key("ctrl-alt-backspace")
        run.check("logging out leads back to the login screen",
                  run.wait(lambda: not run.sh("pgrep -x ri3") and greeter(), 15))
        run.check("and ends ri3's accessibility bus", launcher() == "0", launcher())
    finally:
        run.sh(f"cp {log} /tmp/ri3.log")
        run.log_file = "/tmp/ri3.log"
        run.sh("systemctl stop lightdm", root=True)
        run.sh("systemctl --user stop at-spi-dbus-bus.service; systemctl --user unset-environment DISPLAY XAUTHORITY"
               " WAYLAND_DISPLAY; rm -rf /home/dev/.config/i3 /home/dev/.config/ri3 /home/dev/.dmrc /tmp/env /tmp/gtk-*.err")
        run.sh("loginctl disable-linger dev; passwd -d dev;"
               " rm -f /usr/share/wayland-sessions/ri3.desktop /etc/lightdm/lightdm.conf.d/60-session.conf", root=True)
        # It took the console's place.
        run.sh("systemctl start getty@tty1", root=True)
        vm.key("ctrl-alt-f1")
        run.eventually("the console is back", run.active_vt, "tty1")
        run.wait_shell("tty1")
        vm.type("cd /src\n")


def start_errors(run):
    """Starting where ri3 cannot run, or not yet."""
    vm = run.vm
    code, output = vm.sh("timeout 10 target/debug/ri3 --backend udev 2>&1")
    run.check("without a seat it explains", code == 1 and "Run ri3 from a text console" in output, output)

    run.sh("""cat >/tmp/busy.py <<'END'
import fcntl, os, time
fcntl.ioctl(os.open('/dev/dri/card0', os.O_RDWR), 0x641e)  # DRM_IOCTL_SET_MASTER
open('/tmp/busy', 'w')
time.sleep(60)
END""", root=True)
    run.sh("setsid python3 /tmp/busy.py >/dev/null 2>&1 </dev/null &", root=True)
    run.wait(lambda: run.sh("ls /tmp/busy"))
    run.start(wait=False)
    run.eventually("with the GPU taken it exits", run.exit_code, "1")
    run.check("and says so", "could not use the GPU /dev/dri/card0" in run.log() and "busy" in run.log(), run.log())
    run.sh("pkill -f busy.py", root=True)

    run.vm.type("sleep 1; ")
    run.start(wait=False)
    vm.key("ctrl-alt-f2")
    run.eventually("started in the background it waits", lambda: "waiting for this virtual terminal" in run.log())
    run.check("without exiting", run.exit_code() == "", run.log())
    vm.key("ctrl-alt-f1")
    run.eventually("and starts when its console is shown", run.primary_plane_owner, "ri3")
    # A key sent after the first modeset but before libinput opens the keyboard is lost.
    run.eventually("the keyboard is open", lambda: any("input device" in line and '"keyboard"' in line
                                                       for line in run.log().splitlines()))
    vm.key("mod-ret")
    run.eventually("with a working keyboard", lambda: run.shows("242424"))
    run.stop()


def accessibility_bus(run):
    """After an X11 session, ri3 resets a stale at-spi-dbus-bus so apps reach a fresh accessibility bus."""
    run.sh("Xvfb :9 -screen 0 640x480x24 >/dev/null 2>&1 & echo $! >/tmp/xvfb.pid")
    time.sleep(0.5)
    run.sh("dbus-update-activation-environment --systemd DISPLAY=:9")
    run.sh("systemctl --user unset-environment WAYLAND_DISPLAY")
    old_addr = run.sh("gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.a11y.Bus.GetAddress").strip("(',)")
    old_pid = run.sh("pgrep -x at-spi-bus-laun")
    run.check("old X11 session started at-spi bus", "bus_9" in old_addr and old_pid != "", f"{old_addr} pid={old_pid}")
    run.sh("kill $(cat /tmp/xvfb.pid); rm -f /tmp/xvfb.pid; sleep 0.3")

    run.start(program="ri3-session")
    addr = run.sh("gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.a11y.Bus.GetAddress").strip("(',)")
    pid = run.sh("pgrep -x at-spi-bus-laun")
    env = run.sh(f"tr '\\0' '\\n' </proc/{pid}/environ | grep -E '^(WAYLAND_DISPLAY|DISPLAY)='") if pid else ""
    run.check("at-spi bus is fresh for ri3", pid not in ("", old_pid) and "bus_9" not in addr, f"{addr} pid={pid}")
    run.check("at-spi bus has WAYLAND_DISPLAY", "WAYLAND_DISPLAY=wayland-" in env, env)
    ping = run.sh(f"gdbus call --address '{addr}' -d org.a11y.atspi.Registry -o /org/a11y/atspi/accessible/root "
                  "-m org.freedesktop.DBus.Peer.Ping 2>&1")
    run.check("a11y registry answers", ping == "()", ping)
    # A restart of ri3 keeps the running accessibility bus so existing apps stay connected.
    wait_restart(run, lambda: run.msg("restart"))
    run.check("restart keeps at-spi bus", run.sh("pgrep -x at-spi-bus-laun") == pid, run.sh("pgrep -x at-spi-bus-laun"))
    # Even after three crashes (keeper clears saved state so handover is None), the same WAYLAND_DISPLAY keeps it.
    for _ in range(2):
        wait_restart(run, lambda: run.sh("kill -9 $(pgrep -o -x ri3)"))
    old_ri3 = run.sh("pgrep -o -x ri3")
    starts = run.log().count("ri3 is running")
    run.sh(f"kill -9 {old_ri3}")
    run.eventually(
        "ri3 recovers without saved state after 3rd crash",
        lambda: run.sh("pgrep -o -x ri3") not in ("", old_ri3)
        and run.log().count("ri3 is running") > starts
        and "major" in run.msg("-t get_version"),
    )
    run.check("three crashes keep at-spi bus", run.sh("pgrep -x at-spi-bus-laun") == pid, run.sh("pgrep -x at-spi-bus-laun"))
    run.stop()
    run.check("exit stops own at-spi bus", run.sh("pgrep -x at-spi-bus-laun") == "", run.sh("pgrep -x at-spi-bus-laun"))

    # Exit must not stop an accessibility bus that belongs to another session.
    run.start(program="ri3-session")
    run.sh("systemctl --user stop at-spi-dbus-bus.service")
    run.sh("dbus-update-activation-environment --systemd WAYLAND_DISPLAY=wayland-other")
    run.sh("gdbus call --session -d org.a11y.Bus -o /org/a11y/bus -m org.a11y.Bus.GetAddress >/dev/null")
    other_pid = run.sh("pgrep -x at-spi-bus-laun")
    run.stop()
    run.check("exit leaves another session's at-spi bus", run.sh("pgrep -x at-spi-bus-laun") == other_pid and other_pid != "",
              f"got={run.sh('pgrep -x at-spi-bus-laun')} want={other_pid}")
    run.sh("systemctl --user stop at-spi-dbus-bus.service")
    run.sh("systemctl --user unset-environment WAYLAND_DISPLAY")


SCENARIOS = [xwayland_stuck, hung, hung_x11, desktop, monitors, drag, input_method, shortcuts, hotplug, monitors_restart,
             power, asleep,
             vt_switch, lock, scanout, tearing_control, fullscreen, tearing, second_gpu, gamma, sound, cursor_motion, quiet_frames,
             gestures,
             tablet, crash, restart, restart_late_bar, restart_apps, restart_apps_old, restart_input, restart_plain,
             restart_away,
             restart_never, app_shortcuts, screenshots, accessibility_bus, display_manager, display_manager_after_x11,
             start_errors]


def main():
    names = [scenario.__name__ for scenario in SCENARIOS]
    wanted = sys.argv[1:] or names
    if unknown := set(wanted) - set(names):
        sys.exit(f"no such scenario: {', '.join(unknown)} (there are: {', '.join(names)})")
    started = time.monotonic()
    qemu = Vm.start(extra=SOUND)
    run = None
    try:
        run = Run(Vm())
        run.vm.wait_boot()
        run.wait_shell("tty1")
        run.vm.type("cd /src\n")
        print(f"booted after {time.monotonic() - started:.1f} s")
        for scenario in SCENARIOS:
            if scenario.__name__ not in wanted:
                continue
            run.scenario, began = scenario.__name__, time.monotonic()
            print(f"===== {run.scenario}: {scenario.__doc__.strip()}", flush=True)
            try:
                scenario(run)
            except Exception as err:
                run.check("the scenario ran to its end", False, err if isinstance(err, Failed) else traceback.format_exc())
                run.sh("pkill -9 -x ri3")
                run.wait(run.exit_code)
                run.vm.monitors[1].plug(0, 0)
            with open(f"{OUT}/{run.scenario}.log", "w") as file:
                file.write(run.log() + "\n")
            print(f"      ({time.monotonic() - began:.1f} s)")
    finally:
        qemu.kill()
        if run is None:
            print(open(f"{DIR}/qemu.log").read() + open(f"{DIR}/serial.log").read())
        # The container's root user wrote them for the one who owns the repository.
        owner = os.stat("/src")
        for entry in os.scandir(OUT):
            os.chown(entry, owner.st_uid, owner.st_gid)
    print(f"{run.failures} failure(s), {time.monotonic() - started:.0f} s")
    sys.exit(run.failures > 0)


if __name__ == "__main__":
    main()
