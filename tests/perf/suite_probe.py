#!/usr/bin/env python3
"""Plays one workload of the efficiency suite inside the virtual machine of tests/vm (as root) and counts what it cost.
Started by suite.py, see README.md.

    suite_probe.py PLAN    PLAN: JSON, {"seconds", "runs", "extra", "steal", "warmup", "input", "groups", "frames",
                                         "trigger", "perf", "profile", "trace"}

The input comes from a mouse and a keyboard of the probe's own (uinput), written at a fixed rate by a process of its
own, so that both desktops get the same events at the same moments and the counting does not hold them up. After
`warmup` seconds of it, the probe reads what the processes of `groups` used so far from /proc, and again every
`seconds`, until `runs` windows were quiet (the host took at most `steal` ms a second from the guest) or `runs + extra`
were measured (what asking ri3 for its frames between two windows costs is in neither); it prints the differences as a
JSON list of objects:

    {"seconds": …, "quiet": …, "system": {"cpu_ms", "steal_ms"}, "input": {"events", "late"},
     "processes": {NAME: {"group", "count", "cpu_ms", "render_cpu_ms", "wakeups", "render_wakeups", "voluntary",
                          "faults", "anon_mb", "anon_growth_mb", "rss_mb", "threads": [[THREAD, cpu_ms], …],
                          "instructions", "cycles", "cache_misses"}},
     "frames": the difference of two answers of `ri3-msg -t frames`, if `frames` is a command that gives one}

CPU time is the scheduler's (`/proc/PID/task/*/schedstat`, nanoseconds, all threads); wakeups are context switches,
voluntary (a thread waited for something and was woken up) or not, as `./health` and cpu.py count them; faults are
minor and major page faults; anon is the memory a process allocated itself (`Anonymous` in smaps_rollup). Threads that
ended within the window are missing. `render_cpu_ms` and `render_wakeups` are the part of Mesa's software renderer
(llvmpipe), which does what a GPU would.
"""
import fcntl
import json
import math
import os
import re
import signal
import struct
import subprocess
import sys
import time

# linux/input-event-codes.h
EV_SYN, EV_KEY, EV_REL = 0, 1, 2
REL_X, REL_Y, REL_WHEEL = 0, 1, 8
BUTTONS = {"left": 0x110, "right": 0x111, "middle": 0x112}
KEYS = {"esc": 1, **{str(n): 1 + n for n in range(1, 10)}, "0": 11, "minus": 12, "equal": 13, "backspace": 14,
        "tab": 15, "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22, "i": 23, "o": 24, "p": 25, "ret": 28,
        "ctrl": 29, "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36, "k": 37, "l": 38, "shift": 42,
        "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50, "comma": 51, "dot": 52, "slash": 53, "alt": 56,
        "space": 57, "meta": 125}
# linux/uinput.h
UI_SET_EVBIT, UI_SET_KEYBIT, UI_SET_RELBIT = 0x40045564, 0x40045565, 0x40045566
UI_DEV_SETUP, UI_DEV_CREATE, UI_DEV_DESTROY = 0x405C5503, 0x5501, 0x5502
CLOCK_TICKS = os.sysconf("SC_CLK_TCK")
# Threads of Mesa's software renderer, which draws what a GPU would on real hardware.
RENDERER = ("llvmpipe", "lp:")


class Device:
    """A keyboard or a mouse of uinput."""

    def __init__(self, name, keys, relative=()):
        self.fd = os.open("/dev/uinput", os.O_WRONLY | os.O_NONBLOCK)
        fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_KEY)
        for code in keys:
            fcntl.ioctl(self.fd, UI_SET_KEYBIT, code)
        if relative:
            fcntl.ioctl(self.fd, UI_SET_EVBIT, EV_REL)
            for code in relative:
                fcntl.ioctl(self.fd, UI_SET_RELBIT, code)
        fcntl.ioctl(self.fd, UI_DEV_SETUP, struct.pack("=4H80sI", 0x03, 0x1234, 0x5679, 1, name.encode(), 0))
        fcntl.ioctl(self.fd, UI_DEV_CREATE)

    def send(self, *events):
        """(type, code, value) events and a SYN after them, in one write."""
        data = b"".join(struct.pack("=qqHHi", 0, 0, *event) for event in events)
        os.write(self.fd, data + struct.pack("=qqHHi", 0, 0, EV_SYN, 0, 0))

    def close(self):
        fcntl.ioctl(self.fd, UI_DEV_DESTROY)
        os.close(self.fd)


class Input:
    def __init__(self):
        self.mouse = Device("efficiency suite mouse", BUTTONS.values(), (REL_X, REL_Y, REL_WHEEL))
        self.keyboard = Device("efficiency suite keyboard", KEYS.values())
        self.position = (0.0, 0.0)  # Where the pointer was sent, unrounded.
        self.sent = (0, 0)

    def keys(self, combination, down):
        codes = [KEYS[k] for k in combination.split("+")]
        for code in codes if down else reversed(codes):
            self.keyboard.send((EV_KEY, code, int(down)))

    def press(self, combination):
        self.keys(combination, True)
        time.sleep(0.01)
        self.keys(combination, False)

    def button(self, name, down):
        self.mouse.send((EV_KEY, BUTTONS[name], int(down)))

    def home(self, x, y):
        """To (x, y), counted from the top left corner of the leftmost monitor, which the pointer stops at."""
        for _ in range(4):
            self.mouse.send((EV_REL, REL_X, -20000), (EV_REL, REL_Y, -20000))
            time.sleep(0.01)
        self.position, self.sent = (0.0, 0.0), (0, 0)
        self.move_to(x, y)

    def move_to(self, x, y):
        """Sends the motion to (x, y) in whole pixels; the remainder goes with the next one."""
        target = (round(x), round(y))
        dx, dy = target[0] - self.sent[0], target[1] - self.sent[1]
        self.position, self.sent = (x, y), target
        if dx or dy:
            self.mouse.send(*[(EV_REL, code, value) for code, value in ((REL_X, dx), (REL_Y, dy)) if value])
            return True
        return False

    def close(self):
        self.mouse.close()
        self.keyboard.close()


def position(pattern, t):
    """Where the pointer is `t` seconds into a pattern."""
    kind = pattern["kind"]
    if kind == "circle":
        angle = 2 * math.pi * t * pattern["speed"] / (2 * math.pi * pattern["radius"])
        return pattern["x"] + pattern["radius"] * math.cos(angle), pattern["y"] + pattern["radius"] * math.sin(angle)
    if kind == "sweep":
        # Back and forth between x0 and x1, with a slow wave up and down.
        width = pattern["x1"] - pattern["x0"]
        along = (t * pattern["speed"]) % (2 * width)
        x = pattern["x0"] + (along if along < width else 2 * width - along)
        return x, pattern["y"] + pattern.get("wave", 40) * math.sin(2 * math.pi * t / 1.7)
    raise ValueError(f"no such pattern: {kind}")


def play(pattern, until, stats):
    """Writes the pattern's events until `until` (CLOCK_MONOTONIC seconds) or SIGTERM on a fixed schedule; how many it
    wrote and how many ticks came more than a tick late go to `stats` (a pipe)."""
    device = INPUT
    kind, hz = pattern["kind"], pattern.get("hz", 1000)
    stopped = []
    signal.signal(signal.SIGTERM, lambda *_: stopped.append(True))
    start = time.monotonic()
    events = late = tick = 0
    while True:
        due = start + tick / hz
        now = time.monotonic()
        if due >= until or stopped:
            break
        if due > now:
            time.sleep(due - now)
        elif now - due > 1 / hz:
            late += 1
        t = tick / hz
        if kind in ("circle", "sweep"):
            events += device.move_to(*position(pattern, t))
        elif kind == "keys":
            device.press(pattern["keys"][tick % len(pattern["keys"])])
            events += 1
        elif kind == "type":
            text = pattern["text"]
            char = text[tick % len(text)]
            device.press({" ": "space", "\n": "ret", ".": "dot", ",": "comma"}.get(char, char))
            events += 1
        elif kind == "scroll":
            # A notch at a time, `flip` notches down, as many up.
            direction = 1 if (tick // pattern["flip"]) % 2 == 0 else -1
            device.mouse.send((EV_REL, REL_WHEEL, -direction))
            events += 1
        tick += 1
    os.write(stats, json.dumps({"events": events, "late": late, "hz": events / max(1e-9, time.monotonic() - start)}).encode())


# ----- counting -----

def name_of(pid):
    try:
        exe = os.path.basename(os.readlink(f"/proc/{pid}/exe")).removesuffix(" (deleted)")
    except OSError:
        return None
    if exe.startswith(("python", "bash", "sh")):
        return open(f"/proc/{pid}/comm").read().strip()
    return exe


def find(names):
    """{pid: name} of the processes with these names."""
    found = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        name = name_of(pid)
        if name in names:
            found[int(pid)] = name
    return found


def read(path):
    try:
        with open(path) as file:
            return file.read()
    except OSError:
        return None


def sample(pids):
    taken = {}
    for pid in pids:
        stat = read(f"/proc/{pid}/stat")
        rollup, status = read(f"/proc/{pid}/smaps_rollup"), read(f"/proc/{pid}/status")
        if not stat or rollup is None or not status:
            continue
        fields = stat.rsplit(")", 1)[1].split()
        threads = {}
        for tid in os.listdir(f"/proc/{pid}/task"):
            schedstat = read(f"/proc/{pid}/task/{tid}/schedstat")
            comm, task_status = read(f"/proc/{pid}/task/{tid}/comm"), read(f"/proc/{pid}/task/{tid}/status")
            if not schedstat or not comm or not task_status:
                continue
            switches = dict(re.findall(r"^(voluntary|nonvoluntary)_ctxt_switches:\s+(\d+)", task_status, re.M))
            threads[int(tid)] = (comm.strip(), int(schedstat.split()[0]), int(switches.get("voluntary", 0)),
                                 int(switches.get("nonvoluntary", 0)))
        anon = re.search(r"^Anonymous:\s+(\d+)", rollup, re.M)
        rss = re.search(r"^VmRSS:\s+(\d+)", status, re.M)
        taken[pid] = {"threads": threads, "faults": int(fields[7]) + int(fields[9]),
                      "anon_kb": int(anon.group(1)) if anon else 0, "rss_kb": int(rss.group(1)) if rss else 0}
    return taken


def system():
    """{tid: CPU time} of every task of the guest, kernel threads included, and the time the host gave the guest's
    processors to others (steal), ms. The busy times of /proc/stat and /proc/schedstat miss most of the work in this
    guest."""
    tasks = {}
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            tids = os.listdir(f"/proc/{pid}/task")
        except OSError:
            continue
        for tid in tids:
            schedstat = read(f"/proc/{pid}/task/{tid}/schedstat")
            if schedstat:
                tasks[int(tid)] = int(schedstat.split()[0]) / 1e6
    steal = int(open("/proc/stat").readline().split()[8])
    return tasks, steal * 1000 / CLOCK_TICKS


def system_difference(before, after):
    (tasks0, steal0), (tasks1, steal1) = before, after
    cpu = sum(ms - tasks0.get(tid, 0.0) for tid, ms in tasks1.items())
    return {"cpu_ms": round(cpu, 1), "steal_ms": round(steal1 - steal0, 1)}


def difference(before, after, names, groups):
    group_of = {name: group for group, members in groups.items() for name in members}
    result = {}
    for pid, new in after.items():
        old = before.get(pid, {"threads": {}, "faults": 0, "anon_kb": new["anon_kb"], "rss_kb": 0})
        name = names[pid]
        entry = result.setdefault(name, {"group": group_of[name], "count": 0, "cpu_ms": 0.0, "render_cpu_ms": 0.0,
                                         "wakeups": 0, "render_wakeups": 0, "voluntary": 0, "faults": 0, "anon_mb": 0.0, "anon_growth_mb": 0.0,
                                         "rss_mb": 0.0, "threads": {}})
        entry["count"] += 1
        for tid, (comm, run, voluntary, involuntary) in new["threads"].items():
            _, run0, voluntary0, involuntary0 = old["threads"].get(tid, (comm, 0, 0, 0))
            ms = (run - run0) / 1e6
            entry["cpu_ms"] += ms
            if comm.startswith(RENDERER):
                entry["render_cpu_ms"] += ms
                entry["render_wakeups"] += voluntary - voluntary0 + involuntary - involuntary0
            entry["wakeups"] += voluntary - voluntary0 + involuntary - involuntary0
            entry["voluntary"] += voluntary - voluntary0
            entry["threads"][comm] = entry["threads"].get(comm, 0.0) + ms
        entry["faults"] += new["faults"] - old["faults"]
        entry["anon_mb"] += new["anon_kb"] / 1024
        entry["anon_growth_mb"] += (new["anon_kb"] - old["anon_kb"]) / 1024
        entry["rss_mb"] += new["rss_kb"] / 1024
    for entry in result.values():
        busiest = sorted(entry["threads"].items(), key=lambda item: -item[1])
        entry["threads"] = [[comm, round(ms, 2)] for comm, ms in busiest if ms >= 0.05][:8]
        for key in ("cpu_ms", "render_cpu_ms", "anon_mb", "anon_growth_mb", "rss_mb"):
            entry[key] = round(entry[key], 3)
    return result


def frames(command):
    if not command:
        return None
    try:
        return json.loads(subprocess.run(command, shell=True, capture_output=True, text=True, timeout=5).stdout)
    except (ValueError, subprocess.TimeoutExpired):
        return None


def asked(command):
    """When the frames were asked for (the middle of the question), and the answer."""
    started = time.monotonic()
    answer = frames(command)
    return (started + time.monotonic()) / 2, answer


def frames_difference(before, after, share=1.0):
    """What ri3 sent the monitors between two answers, times `share`: the part of that time the window had."""
    if not before or not after:
        return None
    outputs = {}
    for name, counts in after["outputs"].items():
        old = before["outputs"].get(name, {})
        outputs[name] = {key: round((value - old.get(key, 0)) * share, 3) for key, value in counts.items()}
    return {"pointer_motions": round((after["pointer_motions"] - before["pointer_motions"]) * share, 3),
            "outputs": outputs}


def trace_start(pids, names):
    """`perf trace` of the processes' threads: every system call and every context switch (`sched_switch`, which is
    what `wakeups` counts), into /tmp/suite-trace.txt, and before it what each process has open and which threads it
    has, into /tmp/suite-trace-fds.txt, so that the fds in the trace can be told apart."""
    with open("/tmp/suite-trace-fds.txt", "w") as out:
        for pid in pids:
            threads = " ".join(f"{tid}:{(read(f'/proc/{pid}/task/{tid}/comm') or '').strip()}"
                               for tid in sorted(os.listdir(f"/proc/{pid}/task"), key=int))
            out.write(f"# {names[pid]} {pid} threads {threads}\n")
            for fd in sorted(os.listdir(f"/proc/{pid}/fd"), key=int):
                try:
                    out.write(f"#   fd {fd} -> {os.readlink(f'/proc/{pid}/fd/{fd}')}\n")
                except OSError:
                    pass
        sockets = subprocess.run(["ss", "-xpn"], capture_output=True, text=True).stdout
        out.write("".join(f"# {line}\n" for line in sockets.splitlines()))
    return subprocess.Popen(["perf", "trace", "-T", "--sort-events", "-o", "/tmp/suite-trace.txt", "--syscalls",
                             "-e", "sched:sched_switch",
                             "-p", ",".join(map(str, pids))], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


# ----- the processor's counters -----

PERF_EVENTS = {"instructions": "instructions", "cycles": "cycles", "cache_misses": "cache-misses"}


def has_pmu():
    return any(os.path.exists(f"/sys/bus/event_source/devices/{pmu}/events/instructions")
               for pmu in ("cpu", "cpu_core", "cpu_atom"))


def perf_start(pids):
    """`perf stat` for each process, if the guest has a PMU."""
    if not has_pmu():
        return {}
    running = {}
    for pid in pids:
        out = f"/tmp/perf-{pid}.csv"
        running[pid] = (subprocess.Popen(["perf", "stat", "-x", ",", "-o", out, "-e", ",".join(PERF_EVENTS.values()),
                                          "-p", str(pid)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL), out)
    return running


def perf_stop(running, names):
    counted = {}
    for pid, (process, out) in running.items():
        process.send_signal(signal.SIGINT)
        process.wait(timeout=10)
        entry = counted.setdefault(names[pid], {key: 0 for key in PERF_EVENTS})
        for line in (read(out) or "").splitlines():
            fields = line.split(",")
            if len(fields) < 3 or line.startswith("#"):
                continue
            for key, event in PERF_EVENTS.items():
                if fields[2].split(":")[0] == event and entry.get(key) is not None:
                    entry[key] = entry[key] + int(fields[0]) if fields[0].isdigit() else None
        os.unlink(out)
    return counted


INPUT = None


def main():
    global INPUT
    plan = json.load(open(sys.argv[1]))
    os.sched_setaffinity(0, {os.cpu_count() - 1})
    INPUT = Input()
    pattern = plan.get("input") or {"kind": "none"}
    try:
        # Until the window manager has found the new devices.
        time.sleep(0.7)
        if "at" in pattern:
            INPUT.home(*pattern["at"])
        elif pattern["kind"] in ("circle", "sweep"):
            INPUT.home(*position(pattern, 0))
        for key in pattern.get("hold_keys", []):
            INPUT.keys(key, True)
        if pattern.get("hold_button"):
            time.sleep(0.05)
            INPUT.button(pattern["hold_button"], True)
        if plan.get("trigger"):
            subprocess.run(plan["trigger"], shell=True, timeout=10, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        runs = plan.get("runs", 1)
        start = time.monotonic()
        until = start + plan["warmup"] + plan["seconds"] * (runs + plan.get("extra", 0)) + 0.5
        reader, writer = os.pipe()
        child = None
        if pattern["kind"] != "none":
            child = os.fork()
            if child == 0:
                os.close(reader)
                try:
                    play(pattern, until, writer)
                finally:
                    os._exit(0)
        os.close(writer)
        time.sleep(max(0.0, start + plan["warmup"] - time.monotonic()))

        groups = plan["groups"]
        wanted = {name for members in groups.values() for name in members}
        names = find(wanted)
        windows = []
        profiler = None
        if plan.get("profile"):
            # Only the window manager's own processes: what ri3 and ri3-session (or Xorg) do with their time, sampled
            # by the clock (the guest has no PMU), with DWARF call graphs (Rust keeps no frame pointers).
            wm = [str(pid) for pid, name in names.items() if name in plan["profile"]]
            profiler = subprocess.Popen(["perf", "record", "-q", "-e", "cpu-clock", "-F", "499", "--call-graph",
                                         "dwarf,32768", "-o", "/tmp/suite-perf.data", "-p", ",".join(wm)],
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        tracer = None
        if plan.get("trace"):
            tracer = trace_start([pid for pid, name in names.items() if name in plan["trace"]], names)
        (frames_at, frames_before), system_before, before = asked(plan.get("frames")), system(), sample(names)
        began = time.monotonic()
        # The windows follow each other without a gap (where nothing happens but the bar's clock, they stay in step
        # with it), but what ri3 and the others did is counted from after the question for the frames between two
        # windows: `ri3-msg -t frames` wakes ri3 twice (the connection and its end), which is the probe's doing, and i3
        # is not asked anything (counted, it was 0.4 of ri3's wakeups a second where nothing happens). The frames come
        # from one question to the next, a little longer: they are counted for the window's time.
        ends = began
        # Windows in which the host took more than `steal` ms a second from the guest's processors are noisy: up to
        # `runs` more are measured, while the input goes on, until `runs` of them were quiet.
        for run in range(runs + plan.get("extra", 0)):
            if sum(w["quiet"] for w in windows) >= runs:
                break
            wm = [pid for pid, name in names.items() if name in groups.get("wm", [])]
            counters = perf_start(wm) if plan.get("perf", True) else {}
            ends += plan["seconds"]
            time.sleep(max(0.0, ends - time.monotonic()))
            ended = time.monotonic()
            system_after = system()
            names.update(find(wanted))
            after = sample(names)
            counted = perf_stop(counters, names)
            frames_at_end, frames_after = asked(plan.get("frames"))
            processes = difference(before, after, names, groups)
            for name, values in counted.items():
                processes[name].update(values)
            took = system_difference(system_before, system_after)
            share = (ended - began) / (frames_at_end - frames_at) if frames_at_end > frames_at else 1.0
            windows.append({"seconds": round(ended - began, 3), "system": took, "pmu": has_pmu(),
                            "quiet": took["steal_ms"] <= plan.get("steal", 1e9) * (ended - began),
                            "processes": processes,
                            "frames": frames_difference(frames_before, frames_after, share)})
            frames_at, frames_before, system_before, before, began = frames_at_end, frames_after, system_after, after, ended
            if plan.get("frames"):
                system_before, before, began = system(), sample(names), time.monotonic()

        if profiler:
            profiler.send_signal(signal.SIGINT)
            profiler.wait(timeout=60)
        if tracer:
            tracer.send_signal(signal.SIGINT)
            tracer.wait(timeout=60)
        played = {}
        if child:
            os.kill(child, signal.SIGTERM)
            os.waitpid(child, 0)
            played = json.loads(os.read(reader, 4096) or b"{}")
        os.close(reader)
    finally:
        if pattern.get("hold_button"):
            INPUT.button(pattern["hold_button"], False)
        for key in reversed(pattern.get("hold_keys", [])):
            INPUT.keys(key, False)
        time.sleep(0.05)
        INPUT.close()

    for window in windows:
        window["input"] = played
    print(json.dumps(windows))


if __name__ == "__main__":
    main()
