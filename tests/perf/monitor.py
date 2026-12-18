#!/usr/bin/env python3
"""From a key press to the picture on a monitor that has a vblank: ri3 on KMS against i3 on a real X server without a
compositor (and, if asked for, with picom), in the virtual machine of tests/vm. Started by monitor.sh, see README.md.

    monitor.sh [--rounds N] [--repeat N] [--clients fast,xfce4] [--desktops ri3,i3,i3+picom] [--ri3 NAME=DIR]...
               [--size WxH] [--json FILE]

All draw on the same monitor, the kernel's vkms, at 60 Hz. monitor_probe.py presses the keys and reads the
checksum of every frame the monitor showed, and on X the picture X draws into, which is the one the monitor shows.
Times are until a row of the monitor shows the first and the last change: X's change when scanning reaches the row
next, ri3's from the vblank of its frame on.
"""
import argparse
import json
import os
import re
import statistics
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "vm"))
from vm import Vm  # noqa: E402

OUT = "/src/target/vm"
VKMS = "/sys/kernel/config/vkms/monitor"
# The bindings both window managers get. {open} starts the program that "open" measures.
BINDINGS = """
font pango:DejaVu Sans Mono 10
focus_follows_mouse no
default_border normal 2
bindsym Mod4+Return exec --no-startup-id {open}
bindsym Mod4+q kill
bindsym Mod4+m [con_mark=it] focus
bindsym Mod4+r resize set width 70 ppt
bindsym Mod4+t resize set width 50 ppt
bindsym Mod4+h move left
bindsym Mod4+l move right
bindsym Mod4+j focus left
bindsym Mod4+k focus right
bindsym Mod4+s layout toggle split
bindsym Mod4+w layout tabbed
bindsym Mod4+e layout splith
bindsym Mod4+f floating toggle
bindsym Mod4+1 workspace 1
bindsym Mod4+2 workspace 2
bindsym Mod4+x move container to workspace 2
bindsym Mod4+z [con_mark=it] move container to workspace 1, focus
bindsym Mod4+u fullscreen toggle
"""
# What each round does, as in latency.py, and fullscreen. (operation, keys); no operation: not measured.
ROUND = [("open", "meta+ret"), ("close", "meta+q"), (None, "meta+m"), ("resize", "meta+r"), ("resize", "meta+t"),
         ("swap", "meta+h"), ("swap", "meta+l"), ("focus", "meta+j"), ("focus", "meta+k"),
         ("split direction", "meta+s"), ("split direction", "meta+s"), ("to tabs", "meta+w"),
         ("switch tab", "meta+j"), ("switch tab", "meta+k"), ("to tabs", "meta+e"), ("float", "meta+f"),
         ("float", "meta+f"), ("switch workspace", "meta+2"), ("switch workspace", "meta+1"),
         ("send away", "meta+x"), ("send away", "meta+z"), ("fullscreen", "meta+u"), ("fullscreen", "meta+u")]
OPERATIONS = list(dict.fromkeys(name for name, _ in ROUND if name))
# (description, program on X, program on Wayland, how long nothing may change before the picture counts as finished)
TEXT = "/tmp/text"
CLIENTS = {
    "fast": ("terminals that draw at once (foot on ri3, xterm on i3)",
             f"xterm -fa Monospace -fs 10 -e {TEXT}", f"foot {TEXT}", 0.3),
    "xfce4": ("xfce4-terminal (GTK 3) on both", f"xfce4-terminal -x {TEXT}", f"xfce4-terminal -x {TEXT}", 0.5),
}
XORG = """
Section "ServerFlags"
    Option "AutoAddGPU" "false"
    Option "AutoBindGPU" "false"
EndSection
Section "Device"
    Identifier "vkms"
    Driver "modesetting"
    Option "kmsdev" "/dev/dri/card1"
    # vkms takes 60 times longer to put a picture together that uses the cursor plane. ri3 draws the pointer, too.
    Option "SWcursor" "true"
    # Or with a gamma table, which Xorg sets: see NO_GAMMA.
    Option "UseGammaLUT" "false"
EndSection
Section "Screen"
    Identifier "screen"
    Device "vkms"
    SubSection "Display"
        Modes "{size}"
    EndSubSection
EndSection
"""
# Xorg would set a gamma table (an identity), with which vkms needs some 250 ms for every frame instead of 15.
NO_GAMMA = "int drmModeCrtcSetGamma(int fd, unsigned crtc, unsigned size, void *r, void *g, void *b) { return 0; }"
ENVIRONMENT = "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1"


class Failed(Exception):
    pass


class Guest:
    def __init__(self, vm, size):
        self.vm, self.size = vm, size

    def sh(self, command, root=False, timeout=20):
        code, output = self.vm.sh(command, root=root, timeout=timeout)
        if code:
            raise Failed(f"{command[:200]}: {output.strip()}")
        return output.strip()

    def write(self, path, text, root=False):
        self.sh(f"cat >{path} <<'END'\n{text}\nEND", root=root)

    def wait(self, what, probe, timeout=20):
        deadline = time.monotonic() + timeout
        while not (value := probe()):
            if time.monotonic() > deadline:
                raise Failed(f"waited in vain for {what}")
            time.sleep(0.1)
        return value

    def setup(self):
        """A monitor with a vblank (vkms), the text the terminals show, no animations in GTK."""
        self.sh(f"""set -e; modprobe vkms create_default_dev=0; mkdir {VKMS}; cd {VKMS}
            mkdir planes/primary planes/cursor crtcs/crtc encoders/encoder connectors/connector
            echo 1 >planes/primary/type; echo 2 >planes/cursor/type
            ln -s $PWD/crtcs/crtc planes/primary/possible_crtcs/; ln -s $PWD/crtcs/crtc planes/cursor/possible_crtcs/
            ln -s $PWD/crtcs/crtc encoders/encoder/possible_crtcs/
            ln -s $PWD/encoders/encoder connectors/connector/possible_encoders/
            echo 1 >enabled; udevadm settle""", root=True)
        if "vkms" not in self.sh("cat /sys/kernel/debug/dri/1/name", root=True):
            raise Failed("vkms is not card1")
        self.write(TEXT, "#!/bin/sh\nseq -s ' ' 3000\nexec sleep 1000")
        self.sh(f"chmod +x {TEXT}; mkdir -p ~/.config/gtk-3.0 ~/.config/glib-2.0/settings")
        self.write("~/.config/gtk-3.0/settings.ini", "[Settings]\ngtk-enable-animations=0")
        self.write("~/.config/glib-2.0/settings/keyfile", "[org/gnome/desktop/interface]\nenable-animations=false")
        self.write("/tmp/xorg.conf", XORG.format(size=self.size), root=True)
        self.sh(f"echo '{NO_GAMMA}' | gcc -shared -fPIC -o /tmp/no-gamma.so -x c -")
        self.crtc = int(re.search(r"^crtc\[(\d+)\]", self.sh("cat /sys/kernel/debug/dri/1/state", root=True), re.M)[1])

    def clear_gamma(self):
        """A gamma table left by a previous Xorg would slow vkms down for everyone. Only without a DRM master."""
        self.sh(f"timeout 2 modetest -M vkms -w {self.crtc}:GAMMA_LUT:0 >/dev/null 2>&1; true", root=True)


class Desktop:
    """A window manager on the monitor, with windows to measure on."""

    def __init__(self, guest, name, clients):
        self.guest, self.name, self.clients = guest, name, clients
        self.x11 = name.startswith("i3")
        description, on_x, on_wayland, self.quiet = CLIENTS[clients]
        self.program = on_x if self.x11 else on_wayland

    def config(self):
        return BINDINGS.format(open=self.program)

    def msg(self, command):
        return json.loads(self.guest.sh(f"{self.msg_prefix} {command}"))

    def windows(self):
        def count(node):
            own = node.get("window") or node.get("app_id") or (node.get("window_properties") or {}).get("class")
            return bool(own) + sum(map(count, node["nodes"] + node["floating_nodes"]))
        return count(self.msg("-t get_tree"))

    def command(self, command):
        for result in self.msg(f"'{command}'"):
            if not result["success"]:
                raise Failed(f"{self.name}: {command}: {result}")

    def open(self, count):
        self.command(f"exec --no-startup-id {self.program}")
        self.guest.wait(f"{count} windows", lambda: self.windows() == count)

    def arrange(self):
        """As latency.py: one window on workspace 2, two on workspace 1, the last one marked and focused."""
        self.command("workspace 2")
        self.open(1)
        self.command("workspace 1")
        self.open(2)
        self.open(3)
        self.command("mark it")
        time.sleep(1.5)

    def measure(self, rounds):
        steps = []
        for number in range(rounds + 1):
            for operation, keys in ROUND:
                step = {"keys": keys, "quiet": self.quiet * (2 if operation == "open" else 1)}
                # The first round warms up caches and is not counted.
                if operation and number:
                    step["name"] = operation
                steps.append(step)
        plan = {"crtc": "/sys/kernel/debug/dri/1/crtc-0", "card": "/dev/dri/card1", "steps": steps, "front": self.x11}
        self.guest.write("/tmp/plan.json", json.dumps(plan))
        output = self.guest.sh("python3 /src/tests/perf/monitor_probe.py /tmp/plan.json", root=True, timeout=1200)
        results = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
        health = next(r for r in results if "checksum_delay" in r)
        print(f"  the monitor's checksums came {health['checksum_delay']:.1f} ms after the vblank (median), "
              f"{health['late_checksums']:.0%} more than a refresh late", file=sys.stderr, flush=True)
        return [r for r in results if "name" in r]


class Ri3(Desktop):
    def __init__(self, guest, name, clients, build, vm):
        super().__init__(guest, name, clients)
        programs, _, self.lines = build.partition(":")
        self.programs, self.vm = programs, vm
        self.msg_prefix = f"I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.*) {programs}/ri3-msg"

    def config(self):
        return super().config() + f"output Virtual-1 disable\noutput Virtual-3 mode {self.guest.size}\n{self.lines}\n"

    def start(self):
        self.guest.write("/tmp/wm.config", self.config())
        self.guest.sh("rm -f /tmp/exit")
        # From the console like a user, so that logind gives it the seat. The virtual GPU draws what vkms cannot see.
        environment = f"RI3_PLANES=none RI3_DRM_DEVICE=/dev/dri/card1 GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1"
        # Right after booting, the shell on the console may not be there yet.
        self.guest.wait("the shell on the console", lambda: self.guest.sh("pgrep -t tty1 -x bash || true"))
        time.sleep(0.5)
        self.vm.type(f"clear; cd /src; {environment} {self.programs}/ri3-session -c /tmp/wm.config 2>/tmp/wm.log;"
                     " echo $? >/tmp/exit\n")
        self.guest.wait("ri3", lambda: self.guest.sh("ls /run/user/1000/ri3/ipc-socket.* 2>/dev/null || true"))
        time.sleep(1)

    def timings(self):
        return self.msg("-t timings")

    def stop(self):
        self.vm.key("ctrl-alt-backspace")
        self.guest.wait("ri3 to exit", lambda: self.guest.sh("cat /tmp/exit 2>/dev/null || true"))
        self.guest.sh("pkill -u dev -x foot; pkill -u dev xfce4-terminal; true")
        time.sleep(1)


class I3(Desktop):
    msg_prefix = f"DISPLAY=:1 i3-msg"

    def start(self):
        self.guest.write("/tmp/wm.config", self.config())
        self.guest.sh("LD_PRELOAD=/tmp/no-gamma.so setsid -f /usr/lib/Xorg :1 -config /tmp/xorg.conf -nolisten tcp"
                      " -s 0 -dpms vt7 </dev/null >/tmp/xorg.out 2>&1", root=True)
        self.guest.wait("Xorg", lambda: self.guest.sh("ls /tmp/.X11-unix/X1 2>/dev/null || true"))
        self.guest.sh(f"DISPLAY=:1 {ENVIRONMENT} setsid -f i3 -c /tmp/wm.config </dev/null >/tmp/wm.log 2>&1")
        self.guest.wait("i3", lambda: "1" in self.guest.sh(f"{self.msg_prefix} -t get_version 2>/dev/null || true"))
        if self.name == "i3+picom":
            # Without the distribution's config: no shadows, no fading. It shows a frame once per refresh, at vblank.
            self.guest.sh("DISPLAY=:1 setsid -f picom --config /dev/null --backend xrender --vsync </dev/null"
                          " >/tmp/picom.log 2>&1")
            time.sleep(1)
        time.sleep(1)

    def timings(self):
        return None

    def stop(self):
        self.guest.sh(f"{self.msg_prefix} exit >/dev/null 2>&1; pkill -x picom; sleep 0.5; pkill -x Xorg;"
                      " pkill -u dev -x xterm; pkill -u dev xfce4-terminal; true", root=True)
        self.guest.wait("the console", lambda: self.guest.sh("fgconsole", root=True) == "1")
        time.sleep(1)


def percentile(values, share):
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, round(share * (len(ordered) - 1)))]


def report(results, desktops):
    for clients in dict.fromkeys(r["clients"] for r in results):
        print(f"\n{CLIENTS[clients][0]}, ms from the key press until the middle of the monitor shows the first change"
              " (median) | the finished picture (median, p95)")
        print(f"  {'':18}" + "".join(f"{desktop:>26}" for desktop in desktops))
        for operation in OPERATIONS:
            line = f"  {operation:18}"
            for desktop in desktops:
                times = [r for r in results if (r["desktop"], r["clients"], r["name"]) == (desktop, clients, operation)]
                seen = [t["rows"]["middle"] for t in times if t.get("rows")]
                if not seen:
                    line += f"{'nothing happened' if times else '':>26}"
                    continue
                first, last = [t[0] for t in seen], [t[1] for t in seen]
                missed = f" -{len(times) - len(seen)}" if len(seen) < len(times) else ""
                line += f"{statistics.median(first):>10.1f} |{statistics.median(last):>6.1f}{percentile(last, 0.95):>7.1f}{missed:1}"
            print(line.rstrip())
        for where in ("top", "middle", "bottom"):
            line = f"  {'mean, ' + where:18}"
            for desktop in desktops:
                seen = [r["rows"][where] for r in results if (r["desktop"], r["clients"]) == (desktop, clients)
                        and r["name"] != "open" and r.get("rows")]
                if seen:
                    line += f"{statistics.mean(t[0] for t in seen):>10.1f} |{statistics.mean(t[1] for t in seen):>6.1f}{'':7}"
            print(line.rstrip())


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--repeat", type=int, default=1, help="measure the desktops in turn this often, so that a"
                        " machine that gets busier or quieter meanwhile does not favor one of them")
    parser.add_argument("--clients", default="fast,xfce4", help=", ".join(CLIENTS))
    parser.add_argument("--desktops", default="ri3,i3", help="ri3, i3, i3+picom")
    parser.add_argument("--ri3", action="append", default=[],
                        help="NAME=DIR[:CONFIG]: a ri3 to measure (a desktop of that name), with one more line for its"
                        " config if given; default ri3=target/release")
    parser.add_argument("--size", default="1024x768", help="of the monitor; everybody draws with the processor here, which"
                        " takes longer the larger it is")
    parser.add_argument("--json", help="also write all results to this file")
    options = parser.parse_args()
    builds = dict(entry.split("=", 1) for entry in options.ri3) or {"ri3": "target/release"}
    desktops = [name for entry in options.desktops.split(",") for name in (builds if entry == "ri3" else [entry])]

    os.makedirs(OUT, exist_ok=True)
    qemu = Vm.start()
    results, timings = [], {}
    try:
        vm = Vm()
        vm.wait_boot()
        guest = Guest(vm, options.size)
        guest.setup()
        turns = [(clients, name) for clients in options.clients.split(",") for _ in range(options.repeat) for name in desktops]
        for clients, name in turns:
            desktop = Ri3(guest, name, clients, builds[name], vm) if name in builds else I3(guest, name, clients)
            print(f"{name}, {clients}...", file=sys.stderr, flush=True)
            try:
                guest.clear_gamma()
                desktop.start()
                desktop.arrange()
                for result in desktop.measure(options.rounds):
                    results.append({"desktop": name, "clients": clients, **result})
                timings.setdefault(f"{name} {clients}", []).extend(desktop.timings() or [])
            except Failed:
                print(guest.sh("tail -20 /tmp/wm.log 2>/dev/null || true"), file=sys.stderr)
                raise
            finally:
                with open(f"{OUT}/monitor-{name}-{clients}.log", "w") as file:
                    file.write(guest.sh("cat /tmp/wm.log 2>/dev/null || true"))
                desktop.stop()
    finally:
        qemu.terminate()
    if options.json:
        with open(options.json, "w") as file:
            json.dump({"results": results, "timings": timings}, file)
    report(results, desktops)
    print("\nThe means leave out \"open\". X without a compositor draws into the picture the monitor shows: a row shows"
          " a change when scanning reaches it next, with tearing. ri3 shows whole frames from a vblank on, from the top"
          " down; a row lower down later, by up to one refresh at the bottom.")


if __name__ == "__main__":
    try:
        main()
    except Failed as err:
        sys.exit(f"failed: {err}")
