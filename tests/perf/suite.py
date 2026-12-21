#!/usr/bin/env python3
"""The efficiency suite: everyday workloads on ri3 (the udev backend, on monitors with planes and a vblank) and on i3
with Xorg, in the virtual machine of tests/vm, and what each costs the processor, the memory and the monitor. Started by
suite.sh, see README.md.

    suite.sh [--quick] [--check] [--update-baseline] [--only NAME,…] [--desktops ri3,i3] [--repeat N] [--runs N]
             [--seconds S] [--size WxH] [--ri3 DIR] [--json FILE]

Both desktops draw on the same monitors, the kernel's vkms at 60 Hz with a primary and a cursor plane each, and get the
same input from a mouse and a keyboard of uinput (suite_probe.py). ri3 runs under ri3-session and draws with llvmpipe
into the monitor's buffers; Xorg (modesetting, which refuses glamor on llvmpipe) draws with pixman. Neither has a GPU:
what costs the GPU on real hardware costs the processor here, on both sides.
"""
import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "vm"))
from vm import Vm  # noqa: E402

OUT = "/src/target/vm"
MEDIA = f"{OUT}/suite-media"
BASELINE = os.path.join(HERE, "suite-baseline.json")
VKMS = "/sys/kernel/config/vkms/suite"
# As on the developer's desktop: icons in the titlebars, normal borders and focus that follows the mouse (the defaults),
# a bar with a clock.
CONFIG = """
font pango:DejaVu Sans Mono 10
floating_modifier Mod4
for_window [all] title_window_icon on
for_window [all] title_window_icon padding 2px
bindsym Mod4+1 workspace 1
bindsym Mod4+2 workspace 2
bindsym Mod4+3 workspace 3
bindsym Mod4+4 workspace 4
bindsym Mod4+5 workspace 5
bindsym Mod4+6 workspace 6
bindsym Mod4+7 workspace 7
bindsym Mod4+8 workspace 8
bindsym Mod4+9 workspace 9
bindsym Mod4+0 workspace 10
bindsym Mod4+j focus left
bindsym Mod4+k focus right
bindsym Mod4+Shift+q kill
bar {
    position bottom
    status_command i3status -c /tmp/i3status.conf
}
"""
# The bar's clock changes every CLOCK seconds.
CLOCK = 5
I3STATUS = f"""general {{
    interval = {CLOCK}
}}
order += "tztime local"
tztime local {{
    format = "%Y-%m-%d %H:%M:%S"
}}"""
XORG = """
Section "ServerFlags"
    Option "AutoAddGPU" "false"
    Option "AutoBindGPU" "false"
EndSection
Section "Device"
    Identifier "vkms"
    Driver "modesetting"
    Option "kmsdev" "/dev/dri/card1"
EndSection
Section "Screen"
    Identifier "screen"
    Device "vkms"
    SubSection "Display"
        Modes "{size}"
    EndSubSection
EndSection
Section "InputClass"
    Identifier "flat"
    MatchIsPointer "on"
    Option "AccelProfile" "flat"
EndSection
"""
ENVIRONMENT = "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1"
TERMINAL = "xfce4-terminal"
CHROMIUM = ("chromium --no-sandbox --test-type --no-first-run --no-default-browser-check --disable-gpu"
            " --disable-background-networking --disable-component-update --password-store=basic"
            " --force-device-scale-factor=1 --user-data-dir=/tmp/chromium --ozone-platform={platform}")
MPV = "mpv --no-config --really-quiet --loop=inf --no-audio --hwdec=no --no-osc --vo={vo} {extra} /tmp/video.mkv"
# What belongs to the window manager on each side, and the programs on the screen, counted apart.
WM = {"ri3": ["ri3", "ri3-session", "Xwayland"], "i3": ["Xorg", "i3"]}
BAR = {"ri3": ["ri3-bar"], "i3": ["i3bar"]}
CLIENTS = ["xfce4-terminal", "foot", "xterm", "chromium", "mpv", "i3status", "yes", "screencast_client", "ffmpeg",
           "pipewire", "wireplumber", "xdg-desktop-portal"]
# What a unit of work may cost ri3's side (ms of its own CPU time, without the software renderer), for the budgets of
# the workloads; why these: README.md, "Budgets".
EVENT_MS = 0.05         # a pointer event, handed to the window under the pointer
CURSOR_FRAME_MS = 0.2   # a frame that only moves the cursor plane
FRAME_MS = 1.0          # a frame with new contents of a window
CHANGE_MS = 2.0         # a change of focus, workspace or layout: titlebars, configures, focus events, the bar


class Failed(Exception):
    pass


def give_back(*paths):
    """Files this container's root wrote, to the one who owns the repository (`cargo clean` has to remove them)."""
    owner = os.stat("/src")
    for path in paths:
        if path and os.path.exists(path):
            os.chown(path, owner.st_uid, owner.st_gid)
            for entry in (os.scandir(path) if os.path.isdir(path) else []):
                os.chown(entry, owner.st_uid, owner.st_gid)


class Workload:
    """One thing a user does, `seconds` long. `input` is the probe's pattern; `ws` the workspace it happens on;
    `prepare`/`finish` name methods of the desktop that set it up and take it down again."""

    def __init__(self, name, what, ws, input=None, quick=False, monitors=1, prepare=None, finish=None, trigger=None,
                 warmup=1.5, budget=None, k=None, still=False):
        self.name, self.what, self.ws, self.input, self.quick = name, what, ws, input or {"kind": "none"}, quick
        # Nothing happens but the bar's clock: see `measure`.
        self.still = still
        self.monitors, self.prepare, self.finish, self.trigger, self.warmup = monitors, prepare, finish, trigger, warmup
        self.budget = budget or {}
        # ri3's own work (without the software renderer) may be k[0] times all i3 and Xorg do, plus k[1] ms a second.
        self.k = k or (1.5, 5.0)


def workloads(width, height):
    """All workloads, for monitors of this size. The pointer patterns go through the same pixels on both desktops: both
    move it without acceleration (`accel_profile flat`), one pixel per unit."""
    middle = (width // 2, height // 2)
    radius = min(width, height) // 4

    def circle(x, y, hz=1000, speed=3000, r=radius):
        return {"kind": "circle", "x": x, "y": y, "radius": r, "speed": speed, "hz": hz}

    def sweep(hz=1000, right=1.0):
        # Through five windows next to each other, 1.4 crossings a second each way: about 12 changes of focus a second.
        return {"kind": "sweep", "x0": 0.04 * width, "x1": (right - 0.04) * width, "y": height // 2, "speed": 5000, "hz": hz}

    def at(x, y):
        return {"kind": "none", "at": (x, y)}

    # Budgets: what the work needs, per second, from the costs of a unit of work at the top of this file (README.md,
    # "Budgets"). Frames: 60 a second at most per monitor.
    screen = width * height / 1e6
    still = {"wm.own_cpu_ms": 0.5, "wm.own_wakeups": 2, "frames": 0.5, "redrawn_mpx": 0.05}

    def moving(hz, changes=0, monitors=1):
        """The mouse at `hz`, `changes` changes of focus a second."""
        cpu = hz * EVENT_MS + 60 * monitors * CURSOR_FRAME_MS + changes * CHANGE_MS
        budget = {"wm.own_cpu_ms": round(cpu, 1), "frames": 60 * monitors + 1}
        # Without changes of focus nothing but now and then the bar's clock is drawn anew.
        return budget if changes else {**budget, "primary_redraws": 1}

    def video(area):
        return {"wm.own_cpu_ms": 30 * FRAME_MS, "frames": 31.5, "redrawn_mpx": round(1.1 * 30 * area, 1)}

    keys = {"wm.own_cpu_ms": 10 * (EVENT_MS + CHANGE_MS + FRAME_MS), "frames": 21}
    return [
        Workload("idle", "five windows on the screen, nothing happens", "3", at(*middle), quick=True, budget=still,
                 still=True),
        Workload("pointer-terminal-1000", "the mouse moves within a terminal, 1000 Hz", "1", circle(*middle), quick=True,
                 budget=moving(1000)),
        Workload("pointer-terminal-125", "the same with a mouse of 125 Hz", "1", circle(*middle, hz=125),
                 budget=moving(125)),
        Workload("pointer-chromium-1000", "the mouse moves over a page in Chromium, 1000 Hz", "2",
                 circle(width // 2, height // 2 + 40),
                 budget={"wm.own_cpu_ms": moving(1000)["wm.own_cpu_ms"], "frames": 61, "redrawn_mpx": 2}),
        Workload("pointer-desktop-1000", "the mouse moves over an empty workspace, 1000 Hz", "4", circle(*middle),
                 quick=True, budget=moving(1000)),
        Workload("pointer-across-1000", "the mouse crosses five windows, about 12 changes of focus a second, 1000 Hz",
                 "3", sweep(), quick=True, budget=moving(1000, 12)),
        Workload("pointer-across-125", "the same with a mouse of 125 Hz", "3", sweep(hz=125),
                 budget=moving(125, 12)),
        Workload("typing", "typing into a terminal, 10 characters a second", "1",
                 {"kind": "type", "hz": 10, "text": "the quick brown fox jumps over the lazy dog\n", "at": middle},
                 quick=True, budget={**keys, "redrawn_mpx": 1}),
        Workload("cast-typing", "typing as above while the whole monitor is shared (ScreenCast; on X, read 30 times a"
                 " second)", "1", {"kind": "type", "hz": 10, "text": "the quick brown fox jumps over the lazy dog\n",
                                   "at": middle}, prepare="cast_start", finish="cast_stop", warmup=2.5,
                 budget={**keys, "wm.own_cpu_ms": keys["wm.own_cpu_ms"] + 10 * FRAME_MS}),
        Workload("terminal-flood", "a terminal shows the output of `yes` as fast as it can", "7", at(*middle),
                 trigger="runuser -u dev -- sh -c 'echo {seconds} >/tmp/flood'",
                 budget={"wm.own_cpu_ms": 60 * FRAME_MS, "frames": 61}),
        Workload("scroll-chromium", "scrolling a long page in Chromium with the wheel, 20 notches a second", "2",
                 {"kind": "scroll", "hz": 20, "flip": 20, "at": (width // 2, height // 2)}, quick=True,
                 budget={"wm.own_cpu_ms": 20 * EVENT_MS + 60 * FRAME_MS, "frames": 61}),
        Workload("drag-floating", "dragging a floating window around with Mod4 and the mouse, 1000 Hz", "5",
                 {**circle(*middle, speed=1500, r=150), "hold_keys": ["meta"], "hold_button": "left"}, quick=True,
                 prepare="center_floating",
                 budget={"wm.own_cpu_ms": 1000 * EVENT_MS + 60 * CHANGE_MS, "frames": 61}),
        Workload("resize-floating", "resizing a floating window with Mod4 and the right button, 1000 Hz", "5",
                 {**circle(width // 2 + 300, height // 2 + 150, speed=1000, r=60), "hold_keys": ["meta"],
                  "hold_button": "right"}, prepare="center_floating",
                 budget={"wm.own_cpu_ms": 1000 * EVENT_MS + 60 * (CHANGE_MS + FRAME_MS), "frames": 61}),
        Workload("switch-workspaces", "switching between two workspaces by key, 10 times a second", "1",
                 {"kind": "keys", "hz": 10, "keys": ["meta+3", "meta+1"], "at": middle}, quick=True,
                 budget={**keys, "redrawn_mpx": round(10 * screen + 1, 1)}),
        Workload("switch-focus", "moving the focus through five windows by key, 10 times a second", "3",
                 {"kind": "keys", "hz": 10, "keys": ["meta+k"] * 4 + ["meta+j"] * 4, "at": middle},
                 budget={**keys, "redrawn_mpx": round(10 * 2 * screen / 5 + 1, 1)}),
        Workload("open-close", "opening and closing a terminal by key, 5 times a second (foot on ri3, xterm on i3)",
                 "4", {"kind": "keys", "hz": 10, "keys": ["meta+ret", "meta+shift+q"], "at": middle}, quick=True,
                 finish="clear_open_close",
                 # Opening/closing a client also spawns it, connects it through ri3-session and uploads its full buffer.
                 budget={"wm.own_cpu_ms": round(10 * (EVENT_MS + 2 * CHANGE_MS) + 15 * FRAME_MS, 1), "frames": 21,
                         "primary_redraws": 16, "redrawn_mpx": round(10 * screen + 1, 1)}),
        Workload("video-window", "a video of 30 frames a second in half of the monitor (mpv)", "6",
                 at(width // 4, height // 2), prepare="video_window", finish="video_stop", warmup=2.5,
                 budget=video(screen / 2)),
        Workload("video-fullscreen", "the same video fullscreen", "6", at(width // 4, height // 2),
                 prepare="video_fullscreen", finish="video_stop", warmup=2.5,
                 budget=video(screen)),
        Workload("pointer-x11-1000", "the mouse moves within an X11 terminal (xterm), 1000 Hz", "11", circle(*middle),
                 quick=True, prepare="xterm_open", finish="xterm_close", budget=moving(1000)),
        Workload("typing-x11", "typing into an X11 terminal (xterm), 10 characters a second", "11",
                 {"kind": "type", "hz": 10, "text": "the quick brown fox jumps over the lazy dog\n", "at": middle},
                 quick=True, prepare="xterm_open", finish="xterm_close", budget={**keys, "redrawn_mpx": 1}),
        Workload("video-x11-window", "a video of 30 frames a second in an X11 window (mpv --vo=x11)", "6",
                 at(width // 4, height // 2), prepare="video_x11_window", finish="video_stop", warmup=2.5,
                 budget=video(screen / 2)),
        Workload("many-idle", "fifty windows on several workspaces, nothing happens", "8", at(*middle),
                 prepare="many_windows", budget=still, still=True),
        Workload("many-switch", "switching between workspaces of 15 windows each by key, 10 times a second", "8",
                 {"kind": "keys", "hz": 10, "keys": ["meta+8", "meta+9", "meta+0"], "at": middle},
                 prepare="many_windows", budget={**keys, "redrawn_mpx": round(10 * screen + 1, 1)}),
        Workload("dual-idle", "two monitors, five windows, nothing happens", "1", at(*middle), monitors=2, budget=still,
                 still=True),
        Workload("dual-pointer", "the mouse moves across two monitors and their windows, 1000 Hz", "1",
                 sweep(right=2.0), monitors=2, budget=moving(1000, 12, monitors=2)),
    ]


class Guest:
    def __init__(self, vm, size):
        self.vm, self.size = vm, size
        self.width, self.height = map(int, size.split("x"))

    def sh(self, command, root=False, timeout=30):
        code, output = self.vm.sh(command, root=root, timeout=timeout)
        if code:
            raise Failed(f"{command[:200]}: {output.strip()[-2000:]}")
        return output.strip()

    def write(self, path, text, root=False):
        self.sh(f"cat >{path} <<'END'\n{text}\nEND", root=root)

    def wait(self, what, probe, timeout=30):
        deadline = time.monotonic() + timeout
        while not (value := probe()):
            if time.monotonic() > deadline:
                raise Failed(f"waited in vain for {what}")
            time.sleep(0.1)
        return value

    def setup(self):
        """Monitors with a vblank and planes (vkms, the second one unplugged), what the windows show, no animations."""
        self.sh(f"""set -e; modprobe vkms create_default_dev=0; mkdir {VKMS}; cd {VKMS}
            for i in 0 1; do
                mkdir planes/primary$i planes/cursor$i crtcs/crtc$i encoders/encoder$i connectors/connector$i
                echo 1 >planes/primary$i/type; echo 2 >planes/cursor$i/type
                ln -s $PWD/crtcs/crtc$i planes/primary$i/possible_crtcs/
                ln -s $PWD/crtcs/crtc$i planes/cursor$i/possible_crtcs/
                ln -s $PWD/crtcs/crtc$i encoders/encoder$i/possible_crtcs/
                ln -s $PWD/encoders/encoder$i connectors/connector$i/possible_encoders/
            done
            echo 2 >connectors/connector1/status
            echo 1 >enabled; udevadm settle""", root=True)
        if "suite" not in self.sh("cat /sys/kernel/debug/dri/1/name", root=True):
            raise Failed("vkms is not card1")
        self.sh("mkdir -p ~/.config/gtk-3.0 ~/.config/glib-2.0/settings ~/.config/xfce4/terminal")
        self.write("~/.config/gtk-3.0/settings.ini", "[Settings]\ngtk-enable-animations=0")
        self.write("~/.config/glib-2.0/settings/keyfile", "[org/gnome/desktop/interface]\nenable-animations=false")
        self.write("/tmp/i3status.conf", I3STATUS)
        self.write("/tmp/xorg.conf", XORG.format(size=self.size), root=True)
        # The terminal of `terminal-flood` waits for a number of seconds to show `yes` for.
        self.write("/tmp/flood.sh", "#!/bin/sh\nwhile read seconds </tmp/flood; do timeout $seconds yes 'ri3 efficiency"
                   " suite'; done")
        self.sh("chmod +x /tmp/flood.sh; rm -f /tmp/flood; mkfifo /tmp/flood")
        # A long page and a video, made here (the guest has /src only to read) and copied in.
        os.makedirs(MEDIA, exist_ok=True)
        words = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore".split()
        paragraphs = "\n".join(f"<p>{n}. " + " ".join(words[(n * 7 + i) % len(words)] for i in range(60))
                               + f" <a href='#p{n}'>link {n}</a></p>" for n in range(600))
        with open(f"{MEDIA}/page.html", "w") as file:
            file.write(f"<title>page</title><body style='font: 16px sans-serif; margin: 2em'>{paragraphs}")
        if not os.path.exists(f"{MEDIA}/video.mkv"):
            subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30",
                            "-t", "20", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
                            f"{MEDIA}/video.mkv"], check=True)
        give_back(MEDIA)
        self.sh(f"cp {MEDIA}/page.html {MEDIA}/video.mkv /tmp/")

    def monitors(self, count):
        self.sh(f"echo {1 if count > 1 else 2} >{VKMS}/connectors/connector1/status; udevadm settle", root=True)


class Desktop:
    """A window manager on the monitors with the windows of the workloads."""

    name = ""
    platform = ""
    vo = ""

    def __init__(self, guest, monitors):
        self.guest, self.monitors = guest, monitors
        self.video = False
        self.xterm = False

    def msg(self, command):
        return json.loads(self.guest.sh(f"{self.msg_prefix} {command}"))

    def command(self, command):
        for result in self.msg(f"'{command}'"):
            if not result["success"]:
                raise Failed(f"{self.name}: {command}: {result}")

    def windows(self):
        def count(node):
            own = node.get("window") or node.get("app_id")
            return bool(own) + sum(map(count, node["nodes"] + node["floating_nodes"]))
        return count(self.msg("-t get_tree"))

    def open(self, program, count=1, timeout=30):
        """Starts `program` on the focused workspace and waits for `count` more windows."""
        before = self.windows()
        # Without startup notification: i3 would put the windows of a terminal that is already running where its
        # first one was started. Each window is waited for, so they appear on the workspace that has the focus.
        self.command(f"exec --no-startup-id {program}")
        self.guest.wait(f"{program}", lambda: self.windows() >= before + count, timeout=timeout)

    def chromium(self, first):
        command = CHROMIUM.format(platform=self.platform) + ("" if first else " --new-window") + " file:///tmp/page.html"
        self.open(f"{command} >/tmp/chromium.log 2>&1", timeout=60)

    def arrange(self):
        """The windows of all workloads that keep them: a terminal (1), a page (2), five windows side by side (3),
        nothing (4), a floating terminal (5), a terminal for the video to go next to (6), a terminal for `yes` (7)."""
        guest = self.guest
        if self.monitors == 2:
            self.command("workspace 1")
            for _ in range(2):
                self.open(TERMINAL)
            self.chromium(True)
            self.command("focus output right; workspace 2")
            self.open(TERMINAL)
            self.chromium(False)
            self.command("focus output left")
            time.sleep(2)
            return
        self.command("workspace 1")
        self.open(f"{TERMINAL} -x cat")
        self.command("workspace 2")
        self.chromium(True)
        self.command("workspace 3")
        for index in range(5):
            if index % 2:
                self.chromium(False)
            else:
                self.open(TERMINAL)
        self.command("workspace 5")
        self.open(f"{TERMINAL} -T float")
        self.command("[title=\"^float$\"] floating enable, resize set 800 px 500 px, move position center")
        self.command("workspace 6")
        self.open(TERMINAL)
        self.command("workspace 7")
        self.open(f"{TERMINAL} -x /tmp/flood.sh")
        self.command("workspace 1")
        # Chromium draws its pages a while after the window opened.
        time.sleep(3)
        guest.sh("true")

    def center_floating(self):
        self.command("[title=\"^float$\"] resize set 800 px 500 px, move position center")

    def clear_open_close(self):
        self.guest.sh("pkill -u dev -x foot; pkill -u dev -x xterm; true")
        self.guest.wait("terminals to close", lambda: not self.guest.sh("pgrep -u dev -x 'foot|xterm' || true"))

    def video_window(self):
        self.command("workspace 6")
        self.open(MPV.format(vo=self.vo, extra=""))
        self.video = True

    def video_fullscreen(self):
        self.command("workspace 6")
        self.open(MPV.format(vo=self.vo, extra="--fs"))
        self.video = True

    def video_x11_window(self):
        self.command("workspace 6")
        self.open(MPV.format(vo="x11", extra=""))
        self.video = True

    def video_stop(self):
        self.guest.sh("pkill -x mpv; true")
        self.guest.wait("mpv to close", lambda: not self.guest.sh("pgrep -x mpv || true"))
        self.video = False

    def xterm_open(self):
        self.command("workspace 11")
        if self.xterm:
            return
        self.open("xterm +bc -e cat")
        self.xterm = True

    def xterm_close(self):
        if not self.xterm:
            return
        self.guest.sh("pkill -u dev -x xterm; true")
        self.guest.wait("xterm to close", lambda: not self.guest.sh("pgrep -u dev -x xterm || true"))
        self.xterm = False

    def many_windows(self):
        """Fifteen terminals on each of the workspaces 8, 9 and 10, once."""
        if self.windows() >= 50:
            return
        for workspace in ("8", "9", "10"):
            self.command(f"workspace {workspace}")
            self.open(f"{TERMINAL}" + " --window" * 15, count=15, timeout=120)
        self.command("workspace 8")
        time.sleep(2)


class Ri3(Desktop):
    name, platform, vo, fast_terminal = "ri3", "wayland", "wlshm", "foot sleep 1000"

    def __init__(self, guest, monitors, programs, vm, env=()):
        super().__init__(guest, monitors)
        self.programs, self.vm, self.env = programs, vm, " ".join(env)
        self.msg_prefix = f"I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*) {programs}/ri3-msg"
        self.frames = (f"runuser -u dev -- sh -c 'I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*)"
                       f" {programs}/ri3-msg -t frames'")

    def start(self):
        width, height = self.guest.width, self.guest.height
        outputs = (f"output Virtual-1 disable\noutput Virtual-3 mode {self.guest.size} position 0 0\n"
                   f"output Virtual-4 mode {self.guest.size} position {width} 0\n"
                   "workspace 1 output Virtual-3\nworkspace 2 output Virtual-4\n")
        self.guest.write("/tmp/wm.config", CONFIG + outputs + f"bindsym Mod4+Return exec --no-startup-id {self.fast_terminal}\ninput * accel_profile flat\n")
        self.guest.sh("rm -f /tmp/exit")
        # From the console like a user, so that logind gives it the seat.
        self.guest.wait("the shell on the console", lambda: self.guest.sh("pgrep -t tty1 -x bash || true"))
        time.sleep(0.5)
        self.vm.type(f"clear; cd /src; RI3_DRM_DEVICE=/dev/dri/card1 GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1"
                     f" {self.env} {self.programs}/ri3-session -c /tmp/wm.config 2>/tmp/wm.log; echo $? >/tmp/exit\n")
        self.guest.wait("ri3", lambda: self.guest.sh("ls /run/user/1000/ri3/ipc-socket.* 2>/dev/null || true"))
        self.guest.wait(f"{self.monitors} monitors", lambda: len([o for o in self.msg("-t get_outputs") if o["active"]])
                        == self.monitors)
        time.sleep(1)

    def stop(self):
        self.vm.key("ctrl-alt-backspace")
        self.guest.wait("ri3 to exit", lambda: self.guest.sh("cat /tmp/exit 2>/dev/null || true"))
        self.guest.sh(f"pkill -u dev -x {TERMINAL}; pkill -u dev -x foot; pkill -u dev -x chromium; pkill -u dev -x mpv;"
                      " pkill -u dev -x xterm; true")
        time.sleep(1)


    def cast_start(self):
        """The whole monitor shared through the ScreenCast portal and PipeWire, as Chromium and Firefox do, to a
        consumer that takes every frame into shared memory (examples/screencast_client)."""
        guest = self.guest
        guest.sh("install -m644 /src/contrib/ri3.portal /usr/share/xdg-desktop-portal/portals/ri3.portal;"
                 " install -m644 /src/contrib/ri3-portals.conf /usr/share/xdg-desktop-portal/ri3-portals.conf", root=True)
        guest.sh("systemctl --user start pipewire wireplumber; systemctl --user try-restart xdg-desktop-portal;"
                 " rm -f /tmp/cast.in /tmp/cast.out; mkfifo /tmp/cast.in; mkdir -p /tmp/cast;"
                 " setsid -f sh -c 'exec sleep 100000 >/tmp/cast.in' </dev/null >/dev/null 2>&1")
        guest.sh(f"setsid -f sh -c 'I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*) exec {self.programs}/examples/"
                 "screencast_client --types 1 --out /tmp/cast </tmp/cast.in >/tmp/cast.out 2>&1' </dev/null"
                 " >/dev/null 2>&1")
        picker = guest.wait("the share picker", lambda: self.msg("-t screencast").get("picker"))
        output = next(c["hint"] for c in picker["candidates"] if c["kind"] == "output")
        self.msg(f"-t screencast '{json.dumps({'action': 'pick', 'hint': output})}'")
        guest.wait("the cast", lambda: "started" in guest.sh("cat /tmp/cast.out"))

    def cast_stop(self):
        self.guest.sh("echo quit >/tmp/cast.in; sleep 0.5; pkill -x -f 'sleep 100000'; pkill -x screencast_clie; true")


class I3(Desktop):
    name, platform, vo, fast_terminal = "i3", "x11", "x11", "xterm -e sleep 1000"
    msg_prefix = "DISPLAY=:1 i3-msg"
    frames = None

    def start(self):
        self.guest.write("/tmp/wm.config", CONFIG + f"bindsym Mod4+Return exec --no-startup-id {self.fast_terminal}\n")
        self.guest.sh("setsid -f /usr/lib/Xorg :1 -config /tmp/xorg.conf -nolisten tcp -s 0 -dpms vt7 </dev/null"
                      " >/tmp/xorg.out 2>&1", root=True)
        self.guest.wait("Xorg", lambda: self.guest.sh("ls /tmp/.X11-unix/X1 2>/dev/null || true"))
        if self.monitors == 2:
            self.guest.sh("DISPLAY=:1 xrandr --output Virtual-4 --auto --right-of Virtual-3")
        self.guest.sh(f"DISPLAY=:1 {ENVIRONMENT} setsid -f i3 -c /tmp/wm.config </dev/null >/tmp/wm.log 2>&1")
        self.guest.wait("i3", lambda: "1" in self.guest.sh(f"{self.msg_prefix} -t get_version 2>/dev/null || true"))
        if self.monitors == 2:
            self.command("workspace 2; move workspace to output right; workspace 1")
        time.sleep(1)

    def cast_start(self):
        """What sharing the screen is on X: a program reads it 30 times a second (XShmGetImage), whether it changed or
        not, as ffmpeg's x11grab does."""
        size = f"{self.guest.width}x{self.guest.height}"
        self.guest.sh(f"DISPLAY=:1 setsid -f ffmpeg -loglevel error -f x11grab -framerate 30 -video_size {size} -i :1"
                      " -f null - </dev/null >/tmp/cast.out 2>&1")
        self.guest.wait("ffmpeg", lambda: self.guest.sh("pgrep -x ffmpeg || true"))

    def cast_stop(self):
        self.guest.sh("pkill -x ffmpeg; true")

    def stop(self):
        self.guest.sh(f"{self.msg_prefix} exit >/dev/null 2>&1; sleep 0.5; pkill -x Xorg; pkill -u dev -x {TERMINAL};"
                      " pkill -u dev -x chromium; pkill -u dev -x mpv; pkill -u dev -x xterm; true", root=True)
        self.guest.wait("the console", lambda: self.guest.sh("fgconsole", root=True) == "1")
        time.sleep(1)


def measure(desktop, workload, seconds, runs, perf):
    """Runs a workload on a desktop that has its windows: `runs` windows of `seconds` one after the other; returns the
    probe's numbers of each."""
    guest = desktop.guest
    if workload.prepare:
        getattr(desktop, workload.prepare)()
    desktop.command(f"workspace {workload.ws}")
    warmup = workload.warmup
    if workload.still:
        # Where nothing happens but the bar's clock, each window is a whole number of its changes long, so that each
        # has as many whatever their phase (two in one window of 3 s and none in the next made wakeups and frames
        # jump). And the first change after what was set up last is in the warm-up: that frame also draws the setup's
        # last picture into the monitor's other buffer (0.83 Mpx), once.
        seconds = CLOCK * max(1, round(seconds / CLOCK))
        warmup = max(warmup, CLOCK + 0.5)
    plan = {"seconds": seconds, "runs": runs, "extra": runs, "steal": STEAL, "warmup": warmup,
            "input": workload.input, "perf": perf,
            "groups": {"wm": WM[desktop.name], "bar": BAR[desktop.name], "clients": CLIENTS}, "frames": desktop.frames,
            "trigger": workload.trigger and workload.trigger.format(seconds=round(warmup + seconds * 2 * runs + 1)),
            "profile": PROFILED[desktop.name] if workload.name in PROFILE.get("workloads", ()) else None,
            "trace": TRACED[desktop.name] if workload.name in TRACE.get("workloads", ()) else None}
    guest.write("/tmp/plan.json", json.dumps(plan))
    try:
        output = guest.sh(f"python3 {HERE}/suite_probe.py /tmp/plan.json 2>/tmp/probe.err", root=True,
                          timeout=seconds * 2 * runs + 60)
        try:
            numbers = json.loads(output.splitlines()[-1])
        except (ValueError, IndexError):
            raise Failed(f"the probe said: {output[-1000:]} {guest.sh('cat /tmp/probe.err', root=True)[-1000:]}")
        for comm in plan["profile"] or ():
            if not any(comm in w["processes"] for w in numbers):
                continue
            # By library, by function alone and with what it calls (inclusive), of the main thread.
            report = guest.sh(f"cd /tmp; p='perf report -i suite-perf.data --stdio --comm {comm} -g none"
                              " --percentage relative';"
                              " $p --no-children --sort dso 2>/dev/null | grep -v '^#' | head -30;"
                              " $p --no-children --sort dso,sym --percent-limit 0.5 2>/dev/null | grep -v '^#' | head -80;"
                              " $p --children --sort sym --percent-limit 1.5 2>/dev/null | grep -v '^#' | head -200",
                              root=True, timeout=300)
            name = desktop.name if comm == plan["profile"][0] else comm
            path = f"{OUT}/profile-{name}-{workload.name}.txt"
            with open(path, "w") as file:
                file.write(report)
            give_back(path)
        if plan["profile"]:
            guest.sh("rm -f /tmp/suite-perf.data", root=True)
        if plan["trace"]:
            # What each process had open (to tell the fds in the trace apart), then the system calls and context
            # switches of all their threads.
            path = f"{OUT}/trace-{desktop.name}-{workload.name}.txt"
            with open(path, "w") as file:
                file.write(guest.sh("cat /tmp/suite-trace-fds.txt /tmp/suite-trace.txt; rm -f /tmp/suite-trace*.txt",
                                    root=True, timeout=120))
            give_back(path)
        return numbers
    finally:
        if workload.finish:
            getattr(desktop, workload.finish)()


def summary(result):
    """The numbers a run is judged by, per second (memory: MB), from what the probe counted. Named as in cpu.py and its
    baseline.json, with the group first: `wm.` the display server and the window manager, `bar.` the bar, `clients.`
    the programs on the screen, `system.` the whole guest."""
    seconds = result["seconds"]
    processes = result["processes"]
    numbers = {}
    for group in ("wm", "bar", "clients"):
        members = [p for p in processes.values() if p["group"] == group]
        numbers.update({
            f"{group}.cpu_ms": sum(p["cpu_ms"] for p in members) / seconds,
            f"{group}.wakeups": sum(p["wakeups"] for p in members) / seconds,
        })
        if group == "clients":
            continue
        render = sum(p.get("render_cpu_ms", 0) for p in members) / seconds
        render_wakeups = sum(p.get("render_wakeups", 0) for p in members) / seconds
        numbers.update({
            f"{group}.render_cpu_ms": render,
            f"{group}.own_cpu_ms": numbers[f"{group}.cpu_ms"] - render,
            f"{group}.own_wakeups": numbers[f"{group}.wakeups"] - render_wakeups,
            f"{group}.faults": sum(p["faults"] for p in members) / seconds,
            f"{group}.anon_mb": sum(p["anon_mb"] for p in members),
            f"{group}.anon_growth_mb": sum(p["anon_growth_mb"] for p in members),
        })
        for key in ("instructions", "cycles", "cache_misses"):
            values = [p.get(key) for p in members]
            counted = values and None not in values and result.get("pmu")
            numbers[f"{group}.{key}"] = sum(values) / seconds if counted else None
    numbers.update({
        "system.cpu_ms": result["system"]["cpu_ms"] / seconds,
        "system.steal_ms": result["system"]["steal_ms"] / seconds,
        "quiet": result.get("quiet", True),
        "input_hz": result["input"].get("hz"),
        "processes": {name: round(p["cpu_ms"] / seconds, 2) for name, p in processes.items()},
        "threads": {name: [[comm, round(ms / seconds, 2)] for comm, ms in p["threads"]]
                    for name, p in processes.items() if p["group"] != "clients"},
    })
    frames = result.get("frames")
    if frames:
        outputs = frames["outputs"].values()
        numbers.update({
            "frames": sum(o["frames"] for o in outputs) / seconds,
            "primary_redraws": sum(o["primary_redraws"] for o in outputs) / seconds,
            "redrawn_mpx": sum(o["redrawn_px"] for o in outputs) / 1e6 / seconds,
            "render_ms": sum(o["render_ms"] for o in outputs) / seconds,
            "cursor_plane": sum(o["cursor_plane"] for o in outputs) / seconds,
            "scanouts": sum(o["scanouts"] for o in outputs) / seconds,
            "pointer_motions": frames["pointer_motions"] / seconds,
        })
    return numbers


def median(values):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def combine(runs):
    """The median of each number over the runs of one workload on one desktop, of the quiet ones if there are enough."""
    quiet = [run for run in runs if run.get("quiet", True)]
    noisy = len(runs) - len(quiet)
    if len(quiet) >= max(2, len(runs) // 2):
        runs = quiet
    combined = {key: median([run.get(key) for run in runs]) for key in runs[0]
                if not isinstance(runs[0][key], (dict, bool))}
    combined["noisy"] = noisy
    combined["processes"] = {name: median([run["processes"].get(name) for run in runs])
                             for name in {n for run in runs for n in run["processes"]}}
    combined["threads"] = runs[len(runs) // 2]["threads"]
    combined["runs"] = len(runs)
    combined["runs.wm.own_cpu_ms"] = [round(run["wm.own_cpu_ms"], 1) for run in runs]
    for key, value in combined.items():
        if isinstance(value, float):
            combined[key] = round(value, 3)
    return combined


# ----- limits -----

# Against the last good run of ri3 (baseline.json): (factor, absolute slack). A number may grow by the factor plus the
# slack before it counts as a regression. Chosen so that ten runs of an unchanged ri3 pass (see README.md).
AGAINST_BASELINE = {
    "wm.own_cpu_ms": (2.0, 5.0),
    "wm.own_wakeups": (1.3, 30.0),
    "wm.anon_growth_mb": (1.0, 4.0),
    "wm.instructions": (1.15, 1e6),
    "bar.cpu_ms": (1.6, 1.0),
    "bar.wakeups": (1.5, 5.0),
    "frames": (1.15, 3.0),
    "primary_redraws": (1.2, 2.0),
    "redrawn_mpx": (1.25, 1.0),
}
# Windows in which the host took more than this many ms a second from the guest's four processors count as noisy and
# are measured again (see suite_probe.py).
STEAL = 40


def check(results, baseline, known):
    """Problems of ri3 in these results: [(workload, kind, text, known)]."""
    problems = []
    base = baseline.get("results", {}) if baseline else {}
    for name, desktops in results.items():
        ri3 = desktops.get("ri3")
        workload = WORKLOADS_BY_NAME[name]
        if not ri3:
            continue
        known_reason = known.get(name)
        # Against i3 and Xorg, when they ran in the same run: on another day the host may be busier. ri3's own work
        # against all of theirs: Xorg's includes its drawing, ri3's does not (render_cpu_ms).
        i3 = desktops.get("i3")
        if i3 and i3.get("wm.cpu_ms") is not None:
            factor, slack = workload.k
            limit = factor * i3["wm.cpu_ms"] + slack
            if ri3["wm.own_cpu_ms"] > limit:
                problems.append((name, "i3", f"own CPU {ri3['wm.own_cpu_ms']:.1f} ms/s > {factor:g} × i3's"
                                 f" {i3['wm.cpu_ms']:.1f} + {slack:g} = {limit:.1f}", bool(known_reason)))
        for key, limit in workload.budget.items():
            value = ri3.get(key)
            if value is not None and value > limit:
                problems.append((name, "budget", f"{key} {value:.1f}/s > budget {limit:g}", bool(known_reason)))
        old = base.get(name, {}).get("ri3")
        if not old:
            continue
        # A busy host slows both desktops down: CPU times count as regressed only if they are also over the limit
        # scaled by how i3 did against its own baseline, when i3 ran this time too (as in baseline.py).
        i3_before = base.get(name, {}).get("i3", {}).get("wm.cpu_ms")
        i3_now = desktops.get("i3", {}).get("wm.cpu_ms")
        busier = i3_now / i3_before if i3_now and i3_before and i3_before > 2 else 1.0
        for key, (factor, slack) in AGAINST_BASELINE.items():
            value, before = ri3.get(key), old.get(key)
            if value is None or before is None:
                continue
            limit = before * factor + slack
            if key.endswith("cpu_ms"):
                limit = max(limit, before * busier * factor + slack)
            if value > limit:
                problems.append((name, "baseline", f"{key} {value:.1f} > {factor:g} × baseline {before:.1f} + {slack:g}"
                                 + (f" (i3 {busier:.2f} × as busy)" if key.endswith("cpu_ms") and busier != 1 else "")
                                 + f" = {limit:.1f}", False))
    return problems


WORKLOADS_BY_NAME = {}
# --profile: the workloads whose window manager's main processes are sampled, and which processes (the first one's
# report is named after the desktop, the others' after themselves).
PROFILE = {}
PROFILED = {"ri3": ["ri3", "ri3-session", "Xwayland"], "i3": ["Xorg"]}
# --trace: the workloads whose window manager and bar are traced, and which processes.
TRACE = {}
TRACED = {"ri3": ["ri3", "ri3-session", "Xwayland", "ri3-bar"], "i3": ["Xorg", "i3", "i3bar"]}


# ----- report -----

def table(results, desktops):
    """One line per workload: what each desktop's side used, and what ri3 sent the monitors."""
    columns = {"ri3": [("wm.own_cpu_ms", "own CPU", 7), ("wm.render_cpu_ms", "render", 6), ("wm.own_wakeups", "wakeups", 7),
                       ("wm.anon_growth_mb", "anon+", 5), ("bar.cpu_ms", "bar", 4), ("clients.cpu_ms", "clients", 7)],
               "i3": [("wm.cpu_ms", "CPU", 6), ("wm.wakeups", "wakeups", 7), ("wm.anon_growth_mb", "anon+", 5),
                      ("bar.cpu_ms", "bar", 4), ("clients.cpu_ms", "clients", 7)]}
    frames = [("frames", "frames", 6), ("primary_redraws", "redraws", 7), ("redrawn_mpx", "Mpx", 5)]
    shown = [(desktop, columns.get(desktop, columns["ri3"])) for desktop in desktops]
    if "ri3" in desktops:
        shown.append(("ri3", frames))
    lines = [f"{'':22}" + "".join(f" | {desktop:{sum(w + 1 for _, _, w in cols) - 1}}" for desktop, cols in shown),
             f"{'workload':22}" + "".join(" |" + "".join(f" {title:>{w}}" for _, title, w in cols) for _, cols in shown)]
    for name, by_desktop in results.items():
        line = f"{name:22}"
        for desktop, cols in shown:
            numbers = by_desktop.get(desktop, {})
            line += " |" + "".join(f" {'' if numbers.get(key) is None else f'{numbers[key]:.1f}':>{w}}"
                                   for key, _, w in cols)
        lines.append(line)
    return "\n".join(lines)


def run_session(guest, vm, name, monitors, session, rep, runs, seconds, options, raw, errors):
    """One desktop with its windows, and the workloads of `session` on it. A workload that fails is noted in `errors`
    and the next one tried."""
    guest.monitors(monitors)
    desktop = Ri3(guest, monitors, options.ri3, vm, options.ri3_env) if name == "ri3" else I3(guest, monitors)
    try:
        desktop.start()
        desktop.arrange()
        for workload in session:
            try:
                results = measure(desktop, workload, seconds, runs, options.perf)
            except Failed as err:
                errors.append({"workload": workload.name, "desktop": name, "rep": rep, "error": str(err)})
                print(f"  {name} {workload.name}: failed: {err}", file=sys.stderr, flush=True)
                continue
            for run, result in enumerate(results):
                numbers = summary(result)
                raw.append({"workload": workload.name, "desktop": name, "rep": rep, "run": run, "numbers": numbers,
                            "probe": result})
                print(f"  {name} {workload.name}: CPU {numbers['wm.own_cpu_ms']:.1f} ms/s (rendering"
                      f" {numbers['wm.render_cpu_ms']:.1f}), {numbers['wm.wakeups']:.0f} wakeups/s"
                      + (f", {numbers['frames']:.1f} frames/s, {numbers['primary_redraws']:.1f} redraws/s"
                         if "frames" in numbers else "") + f", steal {numbers['system.steal_ms']:.0f} ms/s",
                      file=sys.stderr, flush=True)
    except Failed as err:
        errors.append({"workload": None, "desktop": name, "rep": rep, "error": str(err)})
        print(f"  {name}, {monitors} monitor(s): failed: {err}\n{guest.sh('tail -20 /tmp/wm.log 2>/dev/null || true')}",
              file=sys.stderr, flush=True)
    finally:
        with open(f"{OUT}/suite-{name}-{monitors}.log", "w") as file:
            file.write(guest.sh("cat /tmp/wm.log 2>/dev/null || true"))
        try:
            desktop.stop()
        except Failed as err:
            errors.append({"workload": None, "desktop": name, "rep": rep, "error": f"stopping: {err}"})


def run_all(report, chosen, desktops, repeat, runs, seconds, options):
    """Boots the VM and runs everything; what was measured is in `report` and in `options.json` after each session."""
    started = time.monotonic()
    qemu = Vm.start(nice=0)
    try:
        vm = Vm()
        vm.wait_boot()
        guest = Guest(vm, options.size)
        guest.setup()
        print(f"booted and set up in {time.monotonic() - started:.0f} s", file=sys.stderr, flush=True)
        for rep in range(repeat):
            for name in desktops:
                for monitors in sorted({w.monitors for w in chosen}):
                    session = [w for w in chosen if w.monitors == monitors]
                    began = time.monotonic()
                    run_session(guest, vm, name, monitors, session, rep, runs, seconds, options, report["raw"],
                                report["errors"])
                    print(f"{name}, {monitors} monitor(s), round {rep + 1}: {time.monotonic() - began:.0f} s",
                          file=sys.stderr, flush=True)
                    with open(options.json, "w") as file:
                        json.dump(report, file)
    finally:
        qemu.terminate()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--quick", action="store_true", help="only ri3 and the quick workloads; i3 from the baseline")
    parser.add_argument("--check", action="store_true", help="exit with 1 if ri3 broke a limit")
    parser.add_argument("--update-baseline", action="store_true", help="make this run the baseline")
    parser.add_argument("--only", help="these workloads (comma separated)")
    parser.add_argument("--desktops", help="ri3,i3 (default; --quick: ri3)")
    parser.add_argument("--repeat", type=int, help="sessions of each desktop, in turn (default 3; --quick: 1)")
    parser.add_argument("--runs", type=int, help="measured windows of each workload per session, one after the other"
                        " (default 2; --quick: 3)")
    parser.add_argument("--seconds", type=float, help="seconds of each window (default 4; --quick: 3)")
    parser.add_argument("--size", default="1920x1080", help="of each monitor")
    parser.add_argument("--ri3", default="target/release", help="the directory of the ri3 to measure")
    parser.add_argument("--ri3-env", action="append", default=[], metavar="NAME=VALUE",
                        help="for ri3 (and ri3-session), e.g. RUST_LOG=ri3::frames=debug; its log is in"
                        " target/vm/suite-ri3-N.log")
    parser.add_argument("--profile", metavar="WORKLOAD,…", help="sample where ri3's main thread (on i3: Xorg) spends"
                        " its time during these workloads (perf record, cpu-clock, DWARF call graphs), into"
                        " target/vm/profile-DESKTOP-WORKLOAD.txt, and ri3-session's into"
                        " target/vm/profile-ri3-session-WORKLOAD.txt; the sampling costs time, so the numbers of those"
                        " runs do not count")
    parser.add_argument("--trace", metavar="WORKLOAD,…", help="record the system calls and context switches of the"
                        " window manager, its display server and the bar during these workloads (perf trace), with"
                        " the files each had open, into target/vm/trace-DESKTOP-WORKLOAD.txt: what woke them and why;"
                        " tracing costs time, so the numbers of those runs do not count")
    parser.add_argument("--perf", action="store_true", default=True, help=argparse.SUPPRESS)
    parser.add_argument("--json", default=f"{OUT}/suite.json", help="where all results go")
    parser.add_argument("--baseline", default=BASELINE)
    parser.add_argument("--report", metavar="FILE", help="measure nothing: judge the runs saved in FILE (a --json file),"
                        " e.g. after a change of limits")
    options = parser.parse_args()
    desktops = (options.desktops or ("ri3" if options.quick else "ri3,i3")).split(",")
    repeat = options.repeat or (1 if options.quick else 3)
    runs = options.runs or (3 if options.quick else 2)
    seconds = options.seconds or (3 if options.quick else 4)
    width, height = map(int, options.size.split("x"))
    chosen = workloads(width, height)
    WORKLOADS_BY_NAME.update({w.name: w for w in chosen})
    if options.profile:
        PROFILE.update(workloads=options.profile.split(","))
    if options.trace:
        TRACE.update(workloads=options.trace.split(","))
    if options.only:
        wanted = options.only.split(",")
        if unknown := set(wanted) - set(WORKLOADS_BY_NAME):
            sys.exit(f"no such workload: {', '.join(unknown)} (there are: {', '.join(WORKLOADS_BY_NAME)})")
        chosen = [w for w in chosen if w.name in wanted]
    elif options.quick:
        chosen = [w for w in chosen if w.quick]
    try:
        baseline = json.load(open(options.baseline))
    except (OSError, ValueError):
        baseline = {}

    os.makedirs(OUT, exist_ok=True)
    started = time.monotonic()
    commit = subprocess.run(["git", "-C", "/src", "describe", "--always", "--dirty"], capture_output=True,
                            text=True).stdout.strip()
    report = {"date": time.strftime("%Y-%m-%d %H:%M"), "commit": commit, "size": options.size, "seconds": seconds,
              "repeat": repeat, "runs": runs, "quick": options.quick, "desktops": desktops,
              "workloads": [w.name for w in chosen], "errors": [], "raw": []}
    if options.report:
        report = json.load(open(options.report))
        chosen = [w for w in workloads(width, height) if w.name in report["workloads"]]
        desktops, repeat, runs, seconds = report["desktops"], report["repeat"], report["runs"], report["seconds"]
        for entry in report["raw"]:
            entry["numbers"] = summary(entry["probe"])
    else:
        run_all(report, chosen, desktops, repeat, runs, seconds, options)
    raw, errors = report["raw"], report["errors"]

    results = {}
    for workload in chosen:
        for name in desktops:
            runs_of = [r["numbers"] for r in raw if (r["workload"], r["desktop"]) == (workload.name, name)]
            if runs_of:
                results.setdefault(workload.name, {})[name] = combine(runs_of)
    report["results"] = results
    with open(options.json, "w") as file:
        json.dump(report, file, indent=1)

    print(f"\nPer second of each workload, medians of {repeat * runs} run(s) of {seconds:g} s. CPU in ms a second: ri3,"
          " ri3-session, Xwayland and ri3-bar without (own) and with (render) the software renderer, which does what a"
          " GPU does on real hardware; Xorg, i3 and i3bar (Xorg draws with pixman, in its own thread). Clients apart."
          " anon+: MB the side allocated during the workload. What ri3 sent the monitors: frames, redraws of the"
          " primary plane, megapixels drawn.")
    print(table(results, desktops))
    known = baseline.get("known", {})
    problems = check(results, baseline, known)
    problems += [(e["workload"] or "-", "error", f"{e['desktop']}: {e['error'][:300]}", False) for e in errors]
    for name, kind, text, is_known in problems:
        print(f"{'known' if is_known else 'FAIL '} {name}: {kind}: {text}" + (f" ({known[name]})" if is_known else ""))
    failed = [p for p in problems if not p[3]]
    # Only from a full run: a quick one's few short windows can miss what a known excess is about (the clock, say).
    for name in sorted(set(known) & set(results)) if not report["quick"] else []:
        if not any(p[0] == name and p[3] for p in problems) and "ri3" in results[name]:
            print(f"better {name}: known ({known[name]}), but within the limits now: update the baseline")
    if options.update_baseline:
        new = {"date": report["date"], "commit": report["commit"], "size": report["size"], "known": known, "results": {}}
        for name, by_desktop in results.items():
            old = baseline.get("results", {}).get(name, {})
            new["results"][name] = {desktop: by_desktop.get(desktop) or old.get(desktop)
                                    for desktop in ("ri3", "i3") if by_desktop.get(desktop) or old.get(desktop)}
        for name, kept in baseline.get("results", {}).items():
            new["results"].setdefault(name, kept)
        for entry in new["results"].values():
            for numbers in entry.values():
                numbers.pop("threads", None)
        with open(options.baseline, "w") as file:
            json.dump(new, file, indent=1, sort_keys=True)
            file.write("\n")
        print(f"baseline written to {options.baseline}")
    print(f"{len(failed)} problem(s), {len(problems) - len(failed)} known; {time.monotonic() - started:.0f} s")
    give_back(OUT, options.json, options.baseline if options.update_baseline else None)
    if options.check and failed:
        sys.exit(1)


if __name__ == "__main__":
    try:
        main()
    except Failed as err:
        sys.exit(f"failed: {err}")
