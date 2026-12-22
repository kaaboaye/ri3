#!/usr/bin/env python3
"""How long `ri3-msg restart` holds the desktop, in the virtual machine of tests/vm on the udev backend, under
ri3-session. See README.md ("Restart").

For each restart, from ri3's own log (its clock is the guest's):

  freeze   from the moment the old ri3 leaves (`making room for the next ri3`) to the new one's first picture
           (`the desktop is back on the monitors`): the time nothing on the screen moves and nothing answers
  total    from `ri3-msg restart` to that first picture (the new ri3 gets ready while the old one still runs)
  key      a key pressed 2 ms after the old ri3 left, until the focused terminal (foot) has it, from the leave
  tree     from `ri3-msg restart` until `get_tree` has every window back in its place
  steps    the freeze split up: leave → `ri3 is running` → `GPU added` → handover start → first picture

and whether the monitors kept their signal (the kernel's function tracer, as in the VM scenario `restart`).
"""
import argparse
import json
import os
import re
import statistics
import sys
import time

CONFIG_SIMPLE = """
set $mod Mod4
font pango:DejaVu Sans Mono 10
default_border normal 2
bindsym $mod+Return exec foot
bar {
    position bottom
    colors {
        background #123456
    }
}
"""

# What the developer's desktop has too: icons in the titlebars, X11 and Chromium, windows on another workspace (and in
# `session`, input devices that libinput leaves alone).
CONFIG_REALISTIC = CONFIG_SIMPLE + """
for_window [all] title_window_icon on
for_window [all] title_window_icon padding 2px
"""

# Medians above these (ms) fail `--check`.
FREEZE_LIMIT_MS = {"simple": 120.0, "realistic": 150.0}

# Runs in the guest as root: restarts ri3 `rounds` times and prints what it found as JSON.
GUEST_PROBE = r"""
import datetime, fcntl, glob, json, os, re, struct, subprocess, sys, time

EV_SYN, EV_KEY = 0, 1
UI_SET_EVBIT, UI_SET_KEYBIT = 0x40045564, 0x40045565
UI_DEV_SETUP, UI_DEV_CREATE, UI_DEV_DESTROY = 0x405C5503, 0x5501, 0x5502
LETTERS = {c: code for c, code in zip("qwertyuiopasdfghjklzxcvbnm",
           [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 30, 31, 32, 33, 34, 35, 36, 37, 38, 44, 45, 46, 47, 48, 49, 50])}

def keyboard():
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    fcntl.ioctl(fd, UI_SET_EVBIT, EV_KEY)
    for code in LETTERS.values():
        fcntl.ioctl(fd, UI_SET_KEYBIT, code)
    fcntl.ioctl(fd, UI_DEV_SETUP, struct.pack("=4H80sI", 0x03, 0x1234, 0x567a, 1, b"restart-bench-kbd", 0))
    fcntl.ioctl(fd, UI_DEV_CREATE)
    return fd

def press(fd, letter):
    event = lambda kind, code, value: struct.pack("=qqHHi", 0, 0, kind, code, value)
    code = LETTERS[letter]
    os.write(fd, event(EV_KEY, code, 1) + event(EV_SYN, 0, 0) + event(EV_KEY, code, 0) + event(EV_SYN, 0, 0))

def stamp(line):
    # ri3's log lines start with an RFC 3339 time in UTC.
    try:
        when = datetime.datetime.fromisoformat(line[:27].rstrip("Z") + "+00:00")
    except ValueError:
        return None
    return when.timestamp() * 1000.0

def leaves(node):
    if node.get("window") or node.get("app_id"):
        yield (node["id"], node.get("app_id") or "", json.dumps(node.get("rect")))
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        yield from leaves(child)

class Follow:
    # What a file got since the last look, without reading it all again.
    def __init__(self, path):
        self.file = open(path, errors="replace")
        self.file.seek(0, os.SEEK_END)
        self.text = ""
    def more(self):
        self.text += self.file.read()
        return self.text

def main(rounds):
    env = dict(os.environ, I3SOCK=glob.glob("/run/user/1000/ri3/ipc-socket.*")[0])
    tree = lambda: sorted(leaves(json.loads(subprocess.check_output(["/tmp/bin/ri3-msg", "-t", "get_tree"], env=env))))
    kbd = keyboard()
    time.sleep(0.3)
    before = tree()
    results = []
    try:
        for n in range(rounds):
            letter = "qwertyuiopasdfghjklzxcvbnm"[n % 26]
            log, typed = Follow("/tmp/ri3.log"), Follow("/tmp/key_rx.log")
            start_wall = time.time() * 1000.0
            start = time.monotonic()
            subprocess.run(["/tmp/bin/ri3-msg", "restart"], env=env, check=True, stdout=subprocess.DEVNULL)
            left = pressed = None
            while "the desktop is back on the monitors" not in log.text:
                text = log.more()
                now = time.monotonic()
                if left is None and "making room for the next ri3" in text:
                    left = now
                # A key while nothing answers: it has to arrive anyway, after the first picture.
                if left is not None and pressed is None and now - left >= 0.002:
                    press(kbd, letter)
                    pressed = now
                if now - start > 10:
                    raise RuntimeError("no first picture within 10 s:\n" + text[-3000:])
                time.sleep(0.001)
            while True:
                try:
                    if tree() == before:
                        break
                except subprocess.CalledProcessError:
                    pass
                if time.monotonic() - start > 10:
                    raise RuntimeError(f"windows not back in their places: {before} → {tree()}")
                time.sleep(0.002)
            tree_ms = (time.monotonic() - start) * 1000.0
            while f"'{letter}'" not in typed.more():
                if time.monotonic() - start > 10:
                    raise RuntimeError(f"the key {letter} pressed during the restart never reached the terminal")
                time.sleep(0.002)
            line = next(l for l in typed.text.splitlines() if f"'{letter}'" in l)
            key_wall = float(line.split()[2])

            lines = log.text.splitlines()
            def at(pattern, last=False):
                found = [stamp(l) for l in lines if pattern in l]
                found = [t for t in found if t is not None]
                return (found[-1] if last else found[0]) - start_wall if found else None
            leave, back = at("making room for the next ri3"), at("the desktop is back on the monitors")
            running, gpu = at("ri3 is running"), at("GPU added")
            after = re.search(r"the desktop is back on the monitors after=([0-9.]+)(µs|ms|s)\b", log.text)
            handover = float(after.group(1)) * {"µs": 0.001, "ms": 1.0, "s": 1000.0}[after.group(2)] if after else None
            minus = lambda a, b: a - b if a is not None and b is not None else None
            results.append({
                "freeze": minus(back, leave),
                "total": back,
                "key": minus(key_wall - start_wall, leave),
                "tree": tree_ms,
                "prepare": leave,
                "to_running": minus(running, leave),
                "to_gpu": minus(gpu, running),
                "to_handover": minus(minus(back, handover), gpu),
                "handover": handover,
                "overdue": "the desktop is shown before everything is back" in log.text,
            })
            time.sleep(0.4)
    finally:
        fcntl.ioctl(kbd, UI_DEV_DESTROY)
        os.close(kbd)
    print(json.dumps(results))

main(int(sys.argv[1]))
"""

# Input devices like a desktop's sound card jacks (HDMI/DP audio, front and rear): switches only, which libinput opens
# and leaves alone. Closing them again held up the input after every restart on the developer's desktop, where 15 of
# its 26 input devices are such. Runs as root; keeps them until it is ended.
JACKS = r"""
import fcntl, os, signal, struct, sys
EV_SW = 5
UI_SET_EVBIT, UI_SET_SWBIT = 0x40045564, 0x4004556d
UI_DEV_SETUP, UI_DEV_CREATE = 0x405C5503, 0x5501
fds = []
for n in range(int(sys.argv[1])):
    fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
    fcntl.ioctl(fd, UI_SET_EVBIT, EV_SW)
    for switch in (2, 4, 6, 7):  # headphone, microphone, line out, physical jack
        fcntl.ioctl(fd, UI_SET_SWBIT, switch)
    fcntl.ioctl(fd, UI_DEV_SETUP, struct.pack("=4H80sI", 0x03, 0x1234, 0x5600 + n, 1, f"restart-bench jack {n}".encode(), 0))
    fcntl.ioctl(fd, UI_DEV_CREATE)
    fds.append(fd)
print("ready", flush=True)
signal.pause()
"""
JACK_COUNT = 15

# The focused terminal writes down when each key comes, in wall-clock time.
KEY_RX = r"""
import sys, termios, time, tty
fd = sys.stdin.fileno()
tty.setraw(fd)
with open("/tmp/key_rx.log", "a", buffering=1) as log:
    log.write(f"READY - {time.time() * 1000.0:.3f}\n")
    while True:
        char = sys.stdin.read(1)
        if not char:
            break
        log.write(f"KEY {char!r} {time.time() * 1000.0:.3f}\n")
"""

COLUMNS = ["freeze", "total", "key", "tree", "to_running", "to_gpu", "to_handover", "handover"]


def wait(probe, timeout=20, step=0.05):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if value := probe():
            return value
        time.sleep(step)
    return None


def session(vm, programs, scenario, rounds):
    """Starts ri3-session with `programs` in the guest, opens the scenario's windows and restarts `rounds` times."""
    sh = vm.sh
    msg = lambda args: sh(f"I3SOCK=$(ls /run/user/1000/ri3/ipc-socket.* | head -1) /tmp/bin/ri3-msg {args}")
    has = lambda *names: all(name in msg("-t get_tree")[1] for name in names)
    sh(f"rm -rf /tmp/bin /tmp/chromium && mkdir -p /tmp/bin && cp {programs}/* /tmp/bin/")
    sh(f"cat >/tmp/ri3.config <<'END'\n{CONFIG_SIMPLE if scenario == 'simple' else CONFIG_REALISTIC}\nEND")
    sh("rm -f /tmp/ri3.log /tmp/key_rx.log /tmp/exit /tmp/jacks.log")
    if scenario == "realistic":
        sh(f"nohup python3 /tmp/jacks.py {JACK_COUNT} >/tmp/jacks.log 2>&1 &", root=True)
        assert wait(lambda: "ready" in sh("cat /tmp/jacks.log 2>/dev/null")[1], 10), sh("cat /tmp/jacks.log")[1]
    vm.type("clear; RUST_LOG=info /tmp/bin/ri3-session -c /tmp/ri3.config 2>/tmp/ri3.log; echo $? >/tmp/exit\n")
    assert wait(lambda: "ri3 is running" in sh("cat /tmp/ri3.log 2>/dev/null")[1], 15), sh("cat /tmp/ri3.log")[1]

    msg("'exec foot -T focus_foot python3 /tmp/key_rx.py'")
    assert wait(lambda: "READY" in sh("cat /tmp/key_rx.log 2>/dev/null")[1], 10)
    if scenario == "simple":
        msg("exec foot -T foot2 sleep infinity")
        assert wait(lambda: has("foot2"), 10)
    else:
        msg("exec xfce4-terminal --disable-server -T xfce1 -x sleep infinity")
        msg("exec xterm -T x11term -e sleep infinity")
        msg("'exec chromium --no-sandbox --test-type --no-first-run --no-default-browser-check --disable-gpu "
            "--user-data-dir=/tmp/chromium about:blank'")
        assert wait(lambda: has("focus_foot", "xfce1", "x11term", "Chromium"), 25)
        msg("workspace 2")
        msg("exec foot -T hidden_foot sleep infinity")
        msg("exec xfce4-terminal --disable-server -T hidden_xfce -x sleep infinity")
        assert wait(lambda: has("hidden_foot", "hidden_xfce"), 15)
        msg("workspace 1")
    msg("'[title=focus_foot] focus'")
    time.sleep(0.8)

    sh("python3 /src/tests/vm/kms_trace.py start", root=True)
    code, out = sh(f"python3 /tmp/probe.py {rounds}", root=True, timeout=30 + 15 * rounds)
    _, trace = sh("python3 /src/tests/vm/kms_trace.py stop", root=True)
    assert code == 0, f"the probe failed:\n{out}\nri3's log:\n{sh('tail -n 60 /tmp/ri3.log')[1]}"
    dark = ("virtio_gpu_crtc_atomic_disable", "virtio_gpu_crtc_mode_set_nofb", "virtio_gpu_crtc_atomic_enable",
            "drm_fb_helper_set_par")
    interruptions = [f for _, _, f in json.loads(trace) if f in dark]
    vm.key("ctrl-alt-backspace")
    assert wait(lambda: sh("cat /tmp/exit 2>/dev/null")[1].strip(), 10), "ri3-session did not end"
    sh("pkill -f /tmp/jacks.py", root=True)
    return json.loads(out.strip().splitlines()[-1]), interruptions


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--scenarios", default="simple,realistic", help="simple, realistic or both")
    parser.add_argument("--rounds", type=int, default=5, help="restarts per session")
    parser.add_argument("--repeat", type=int, default=1, help="sessions per build, taken in turns (ABAB)")
    parser.add_argument("--build", action="append", help="NAME=DIR with the programs (repeatable); "
                        "default current=target/release")
    parser.add_argument("--before", help="DIR of an earlier build, compared with target/release")
    parser.add_argument("--check", action="store_true", help="fail on a monitor that lost its picture, a handover "
                        "that ran out of time, or a median freeze above the limit (of the last build)")
    parser.add_argument("--json", help="also write all numbers to this file")
    args = parser.parse_args()
    builds = [b.split("=", 1) for b in args.build] if args.build else \
        [("before", args.before), ("after", "target/release")] if args.before else [("current", "target/release")]
    builds = [(name, path if path.startswith("/") else f"/src/{path}") for name, path in builds]
    scenarios = args.scenarios.split(",")

    sys.path.insert(0, "/src/tests/vm")
    from vm import Vm
    qemu = Vm.start(nice=0)
    data = {s: {name: [] for name, _ in builds} for s in scenarios}
    dark = {s: {name: [] for name, _ in builds} for s in scenarios}
    try:
        vm = Vm()
        vm.wait_boot()
        vm.sh(f"cat >/tmp/key_rx.py <<'END'\n{KEY_RX}\nEND")
        vm.sh(f"cat >/tmp/probe.py <<'END'\n{GUEST_PROBE}\nEND")
        vm.sh(f"cat >/tmp/jacks.py <<'END'\n{JACKS}\nEND")
        assert wait(lambda: "bash" in vm.sh("ps -o comm= -t tty1")[1], 15)
        for scenario in scenarios:
            for _ in range(args.repeat):
                for name, path in builds:
                    rows, interruptions = session(vm, path, scenario, args.rounds)
                    data[scenario][name] += rows
                    dark[scenario][name] += interruptions
    finally:
        qemu.terminate()
        qemu.wait()

    failures = []
    for scenario in scenarios:
        rounds = args.rounds * args.repeat
        print(f"\n{scenario}, {rounds} restarts each, medians in ms (min–max of freeze):")
        print(f"{'build':12}" + "".join(f"{c:>12}" for c in COLUMNS) + "   freeze range  overdue  dark")
        for name, _ in builds:
            rows = data[scenario][name]
            values = lambda c: [r[c] for r in rows if r.get(c) is not None]
            median = lambda c: statistics.median(values(c)) if values(c) else float("nan")
            overdue, interruptions = sum(r["overdue"] for r in rows), len(dark[scenario][name])
            freezes = values("freeze")
            print(f"{name:12}" + "".join(f"{median(c):12.1f}" for c in COLUMNS)
                  + f"   {min(freezes):5.1f}–{max(freezes):<6.1f}  {overdue:7}  {interruptions:4}")
            if args.check and name == builds[-1][0]:
                if overdue:
                    failures.append(f"{scenario}: {overdue} handovers ran out of time")
                if interruptions:
                    failures.append(f"{scenario}: the monitors lost their picture {interruptions} times")
                if median("freeze") > FREEZE_LIMIT_MS[scenario]:
                    failures.append(f"{scenario}: median freeze {median('freeze'):.1f} ms > {FREEZE_LIMIT_MS[scenario]}")
    if args.json:
        path = args.json if args.json.startswith("/") else f"/src/{args.json}"
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as file:
            json.dump({"rounds": args.rounds, "repeat": args.repeat, "data": data}, file, indent=1)
    if failures:
        print("\nFAILED:\n  " + "\n  ".join(failures))
        sys.exit(1)


if __name__ == "__main__":
    main()
