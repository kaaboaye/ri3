#!/usr/bin/env python3
"""How much work programs do: CPU time over all their threads, the processor's own counters (instructions, cycles,
caches, TLB, branches), context switches, page faults, memory and allocations. See README.md.

latency.py counts each of its operations with this module. On its own it looks at programs that run already and
changes nothing in them:

    tests/perf/cpu.py PID...                 what they do in 10 s: all their threads, and what they fork until it execs
    tests/perf/cpu.py --seconds 30 PID...

The processor's counters need perf_event_open(2): in the dev container `RI3_PERF=1 ./dev ...` (README.md). Without
them CPU time, wakeups and page faults come from /proc. With perf_event_paranoid 2 (the host) only what runs in user
mode is counted by the processor; CPU time is complete either way.
"""
import argparse
import contextlib
import ctypes
import os
import platform
import resource
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))

# What draws the picture: the window manager and its display server. Everything else started on a desktop is one of
# its clients (the programs, their shells, D-Bus).
SERVERS = {"i3", "Xvfb", "Xorg", "ri3", "ri3-session", "Xwayland"}
GROUPS = ("wm", "clients")

# The names of what is counted, the same in every JSON file of tests/perf (and tests/vm's efficiency suite):
#   cpu_ms                      CPU time of all threads, user and kernel mode (ms)
#   wakeups                     context switches, voluntary or not (as ./health counts them)
#   migrations                  moves of a thread to another processor
#   faults, major_faults        page faults, all and those that had to read from a disk
#   instructions, cycles        retired instructions and core cycles
#   branch_misses               mispredicted branches
#   cache_references, cache_misses   the processor's own "cache" events: the last level cache (LONGEST_LAT_CACHE on Intel)
#   l1_loads, l1_misses         data loads from the L1 cache, and those it did not have
#   l1i_misses                  instruction fetches the L1 cache did not have
#   llc_loads, llc_misses       loads that reached the last level cache, and those it did not have either
#   tlb_misses                  data loads that missed the TLB
#   allocs, alloc_bytes, frees  calls of malloc and its relatives, the bytes asked for, calls of free (--allocations)
#   rss_mb, anon_mb             memory: resident, and what the program allocated itself (Anonymous, as ./health)
#   waited_ms                   time its threads could have run but waited for a processor (others were busy on it)
SOFTWARE = {"cpu_ms": 1, "wakeups": 3, "migrations": 4, "faults": 2, "major_faults": 6}
HARDWARE = {
    "instructions": (0, 1), "cycles": (0, 0), "branch_misses": (0, 5), "cache_references": (0, 2),
    "cache_misses": (0, 3), "l1_loads": (3, 0x00000), "l1_misses": (3, 0x10000), "l1i_misses": (3, 0x10001),
    "llc_loads": (3, 0x00002), "llc_misses": (3, 0x10002), "tlb_misses": (3, 0x10003),
}
# One set at a time fits the processor's counters (a Raptor Lake core takes six besides the fixed instructions and
# cycles), so nothing is multiplexed and estimated. latency.py counts them in turn, one set per round.
EVENT_SETS = [
    ("instructions", "cycles", "cache_references", "cache_misses", "l1_loads", "l1_misses", "tlb_misses", "branch_misses"),
    ("instructions", "cycles", "llc_loads", "llc_misses", "l1i_misses"),
]

# perf_event_attr
DISABLED, INHERIT, EXCLUDE_KERNEL, EXCLUDE_HV, ENABLE_ON_EXEC, REMOVE_ON_EXEC = 1, 2, 1 << 5, 1 << 6, 1 << 12, 1 << 36
FORMAT = 1 | 2 | 8  # total time enabled, total time running, the whole group
# A process with its threads and what it forks until that execs another program; the programs a process starts, from
# their exec on; a process and everything it starts.
OWN, STARTED, ALL = INHERIT | REMOVE_ON_EXEC, INHERIT | DISABLED | ENABLE_ON_EXEC, INHERIT
SYSCALL = {"x86_64": 298, "aarch64": 241}
PR_SET_CHILD_SUBREAPER, PR_CAP_AMBIENT, CAP_AMBIENT_RAISE, CAP_AMBIENT_CLEAR_ALL = 36, 47, 2, 4
CAP_SYSLOG, CAP_PERFMON = 34, 38

libc = ctypes.CDLL(None, use_errno=True)


def cpulist(text):
    found = set()
    for part in text.strip().split(","):
        first, _, last = part.partition("-")
        found.update(range(int(first), int(last or first) + 1))
    return found


class Perf:
    """perf_event_open(2), through ctypes."""

    def __init__(self):
        self.kernel = True
        # Hybrid Intel processors have two kinds of cores with counters of their own; an event names its kind in the
        # upper half of its config. Others have one, with plain configs.
        self.kinds = []
        for name in ("cpu_core", "cpu_atom"):
            base = f"/sys/bus/event_source/devices/{name}"
            with contextlib.suppress(OSError, ValueError):
                self.kinds.append((int(open(f"{base}/type").read()) << 32, cpulist(open(f"{base}/cpus").read())))
        self.kinds = self.kinds or [(0, None)]
        soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
        resource.setrlimit(resource.RLIMIT_NOFILE, (hard, hard))
        # May everything be counted, or only user mode (perf_event_paranoid 2 without CAP_PERFMON)? Raises OSError
        # where nothing may be counted (the container without RI3_PERF=1).
        try:
            os.close(self.open(1, SOFTWARE["cpu_ms"], 0, -1, 0))
        except PermissionError:
            self.kernel = False
            os.close(self.open(1, SOFTWARE["cpu_ms"], 0, -1, 0))
        # What each kind of core cannot count (the efficiency cores of Raptor Lake have no L1 data misses).
        self.missing = {}
        for extension, _ in self.kinds:
            for name, (kind, config) in HARDWARE.items():
                try:
                    os.close(self.open(kind, config | extension, 0, -1, 0))
                except OSError:
                    self.missing.setdefault(extension, set()).add(name)
        self.unsupported = sorted(set.intersection(*[self.missing.get(e, set()) for e, _ in self.kinds]))

    def open(self, kind, config, tid, group, flags):
        flags |= EXCLUDE_HV | (0 if self.kernel else EXCLUDE_KERNEL)
        attr = struct.pack("=IIQQQQQIIQ", kind, 64, config, 0, 0, FORMAT, flags, 0, 0, 0)
        fd = libc.syscall(ctypes.c_long(SYSCALL[platform.machine()]), attr, ctypes.c_long(tid), ctypes.c_long(-1),
                          ctypes.c_long(group), ctypes.c_ulong(8))  # PERF_FLAG_FD_CLOEXEC
        if fd < 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))
        return fd

    def group(self, tid, events, flags, extension):
        """Opens events [(name, kind, config)] on thread tid as one group; returns their descriptors, leader first."""
        fds = []
        try:
            for name, kind, config in events:
                own = flags if not fds else flags & ~(DISABLED | ENABLE_ON_EXEC)
                fds.append(self.open(kind, config | (extension if kind != 1 else 0), tid, fds[0] if fds else -1, own))
        except OSError:
            for fd in fds:
                os.close(fd)
            raise
        return fds

    def extensions(self, tid):
        """The kinds of cores tid may run on."""
        try:
            allowed = os.sched_getaffinity(tid)
        except OSError:
            allowed = None
        return [e for e, cpus in self.kinds if cpus is None or allowed is None or cpus & allowed] or [self.kinds[0][0]]


def processes(top, exclude=()):
    """{pid: name} of the processes started from top (left out: top itself, and exclude with what they started)."""
    names, children = {}, {}
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        try:
            with open(f"/proc/{entry}/stat", "rb") as file:
                head, tail = file.read().decode(errors="replace").rsplit(")", 1)
        except OSError:
            continue
        if tail.split()[0] == "Z":
            continue
        names[int(entry)] = head.split("(", 1)[1]
        children.setdefault(int(tail.split()[1]), []).append(int(entry))
    found, todo = {}, [p for p in children.get(top, []) if p not in exclude]
    while todo:
        pid = todo.pop()
        found[pid] = names[pid]
        todo += [p for p in children.get(pid, []) if p not in exclude]
    return found


def threads(pid):
    try:
        return [int(tid) for tid in os.listdir(f"/proc/{pid}/task")]
    except OSError:
        return []


def number(path, key):
    """The number after `key` in a file like /proc/PID/status."""
    with open(path) as file:
        for line in file:
            if line.startswith(key):
                return int(line[len(key):].replace(":", " ").split()[0])
    return 0


class Counting:
    """Counts what processes do, in groups.

    find() says which processes there are ({pid: name}), roles(name) how to count one: [(group, flags)] for the
    processor's counters (OWN, STARTED, ALL), group(name) which group /proc counts it in. attach() opens counters on all
    their threads (later threads and children are counted through inheritance), snapshot() reads them and
    difference(before, after) is the work in between: {group: {name: value}}.
    """

    def __init__(self, find, roles, group, source="perf"):
        self.find, self.roles, self.group_of = find, roles, group
        self.perf, self.why, self.groups, self.fds = None, "", [], []
        if source == "perf":
            try:
                self.perf = Perf()
            except (OSError, KeyError) as error:
                self.why = f"perf_event_open: {error}"
        # Without the kernel's part the processor sees no context switches and migrations: /proc has them.
        self.proc = self.perf is None or not self.perf.kernel
        self.events, self.skipped, self.last = (), {}, {}

    def describe(self):
        if not self.perf:
            return f"CPU time, wakeups and page faults from /proc; no processor counters ({self.why or 'not asked for'})"
        mode = "user and kernel mode" if self.perf.kernel else "user mode only (perf_event_paranoid; CPU time is complete)"
        missing = f"; not supported here: {', '.join(self.perf.unsupported)}" if self.perf.unsupported else ""
        return f"processor counters in {mode}{missing}"

    def attach(self, events=EVENT_SETS[0]):
        self.close()
        if not self.perf:
            return
        self.events = [n for n in events if n not in self.perf.unsupported]
        software = [(n, 1, c) for n, c in SOFTWARE.items() if self.perf.kernel or n not in ("wakeups", "migrations")]
        for pid, name in self.find().items():
            for tid in threads(pid):
                extensions = self.perf.extensions(tid)
                sets = [(software, 0)]
                for extension in extensions:
                    hardware = [(n, *HARDWARE[n]) for n in self.events if n not in self.perf.missing.get(extension, ())]
                    sets += [(hardware, extension)] if hardware else []
                try:
                    for group, flags in self.roles(name):
                        for events, extension in sets:
                            fds = self.perf.group(tid, events, flags, extension)
                            self.fds += fds
                            self.groups.append((group, fds, [e[0] for e in events], len(extensions) > 1))
                except OSError as error:
                    # The thread is gone or going (ESRCH, ECHILD): what it did since the last attach is counted already.
                    self.skipped[error.errno] = self.skipped.get(error.errno, 0) + 1

    def proc_snapshot(self):
        found = {}
        for pid, name in self.find().items():
            group = self.group_of(name)
            for tid in threads(pid):
                base = f"/proc/{pid}/task/{tid}"
                try:
                    with open(f"{base}/schedstat") as file:
                        runtime = int(file.read().split()[0])
                    switches = number(f"{base}/status", "voluntary_ctxt_switches") + number(f"{base}/status", "nonvoluntary_ctxt_switches")
                    migrations = number(f"{base}/sched", "se.nr_migrations") if os.path.exists(f"{base}/sched") else 0
                except (OSError, ValueError, IndexError):
                    continue
                found[(group, pid, tid)] = {"cpu_ms": runtime / 1e6, "wakeups": switches, "migrations": migrations}
            try:
                with open(f"/proc/{pid}/stat") as file:
                    fields = file.read().rsplit(")", 1)[1].split()
                found[(group, pid)] = {"faults": int(fields[7]) + int(fields[9]), "major_faults": int(fields[9])}
            except (OSError, IndexError, ValueError):
                continue
        return found

    def snapshot(self):
        counted = {}
        for index, (group, fds, names, hybrid) in enumerate(self.groups):
            # Once its thread has exited, a group falls apart into single events.
            try:
                data = os.read(fds[0], 24 + 8 * len(names))
                parts = [data] if struct.unpack_from("=Q", data)[0] == len(names) else [os.read(fd, 32) for fd in fds]
            except OSError:
                parts = None
            if not parts or any(len(part) < 32 for part in parts):
                for name, value in self.last.get(index, {}).items():  # as it was last time
                    counted[(group, name)] = counted.get((group, name), 0) + value
                continue
            values = []
            for part in parts:
                count, enabled, running = struct.unpack_from("=3Q", part)
                # Counters that had to share the processor's (multiplexed) count part of the time; scaled up, they are
                # an estimate. On hybrid processors running < enabled also means time on the other kind of core, and an
                # event enabled by an exec starts a moment late.
                scale = enabled / running if running and running < 0.98 * enabled and not hybrid else 1
                values += [v * scale for v in struct.unpack_from(f"={count}Q", part, 24)]
            self.last[index] = {name: value / (1e6 if name == "cpu_ms" else 1) for name, value in zip(names, values)}
            for name, value in self.last[index].items():
                counted[(group, name)] = counted.get((group, name), 0) + value
        return {"time": time.monotonic(), "perf": counted, "proc": self.proc_snapshot() if self.proc else None,
                "waited": self.waited()}

    def waited(self):
        """{(group, tid): ns its threads waited for a processor}, from /proc: whether the machine was busy."""
        found = {}
        for pid, name in self.find().items():
            for tid in threads(pid):
                try:
                    with open(f"/proc/{pid}/task/{tid}/schedstat") as file:
                        found[(self.group_of(name), tid)] = int(file.read().split()[1])
                except (OSError, ValueError, IndexError):
                    continue
        return found

    def difference(self, before, after):
        work = {}
        for (group, name), value in after["perf"].items():
            work.setdefault(group, {})[name] = max(0, value - before["perf"].get((group, name), 0))
        for key, value in after.get("waited", {}).items():
            group = work.setdefault(key[0], {})
            group["waited_ms"] = group.get("waited_ms", 0) + max(0, value - before["waited"].get(key, 0)) / 1e6
        if after["proc"] is not None:
            for key, values in after["proc"].items():
                old = before["proc"].get(key, {})
                for name, value in values.items():
                    if self.perf and name not in ("wakeups", "migrations"):
                        continue
                    group = work.setdefault(key[0], {})
                    # A process that is new counts in full; one that is gone is lost (/proc only).
                    group[name] = group.get(name, 0) + max(0, value - old.get(name, 0))
        return work

    def close(self):
        for fd in self.fds:
            os.close(fd)
        self.fds, self.groups, self.last = [], [], {}


def busy(cpus):
    """ns the processors `cpus` spent running anything (/proc/schedstat), to tell what others did there."""
    total = 0
    with open("/proc/schedstat") as file:
        for line in file:
            if line.startswith("cpu"):
                name, *fields = line.split()
                if int(name[3:]) in cpus:
                    total += int(fields[6])
    return total


def thread_wakeups(found):
    """{("process/thread", tid): context switches} from /proc."""
    counts = {}
    for pid, name in found.items():
        for tid in threads(pid):
            base = f"/proc/{pid}/task/{tid}"
            try:
                comm = open(f"{base}/comm").read().strip()
                counts[(f"{name}/{comm}", tid)] = (number(f"{base}/status", "voluntary_ctxt_switches")
                                                   + number(f"{base}/status", "nonvoluntary_ctxt_switches"))
            except OSError:
                continue
    return counts


def memory(found, group_of):
    """{group: {"rss_mb", "anon_mb"}} of the processes {pid: name}."""
    totals = {}
    for pid, name in found.items():
        try:
            rss = number(f"/proc/{pid}/status", "VmRSS:")
            anonymous = number(f"/proc/{pid}/smaps_rollup", "Anonymous:")
        except OSError:
            continue
        group = totals.setdefault(group_of(name), {"rss_mb": 0.0, "anon_mb": 0.0})
        group["rss_mb"] += rss / 1024
        group["anon_mb"] += anonymous / 1024
    return totals


class Allocations:
    """Reads what allocations.c (LD_PRELOAD) counted in each process."""
    RECORD = struct.Struct("=16s3Q")

    def __init__(self, directory, group_of):
        self.directory, self.group_of = directory, group_of

    def snapshot(self):
        found = {}
        for entry in os.listdir(self.directory):
            try:
                with open(f"{self.directory}/{entry}", "rb") as file:
                    name, *values = self.RECORD.unpack(file.read(self.RECORD.size))
            except (OSError, struct.error):
                continue
            found[entry] = (name.split(b"\0")[0].decode(errors="replace"), values)
        return found

    def difference(self, before, after):
        work = {}
        for pid, (name, values) in after.items():
            old = before.get(pid, (name, [0, 0, 0]))[1] if before.get(pid, (None,))[0] == name else [0, 0, 0]
            group = work.setdefault(self.group_of(name), {"allocs": 0, "alloc_bytes": 0, "frees": 0})
            for key, value, was in zip(("allocs", "alloc_bytes", "frees"), values, old):
                group[key] += max(0, value - was)
        return work


def build_allocations(directory):
    """Compiles allocations.c into directory; returns the library."""
    library = f"{directory}/allocations.so"
    subprocess.run(["cc", "-O2", "-shared", "-fPIC", "-o", library, f"{HERE}/allocations.c"], check=True)
    return library


def raise_capabilities():
    """In a child before exec: hands on what `RI3_PERF=1 ./dev` gave this process (for perf)."""
    for capability in (CAP_PERFMON, CAP_SYSLOG):
        libc.prctl(PR_CAP_AMBIENT, CAP_AMBIENT_RAISE, capability, 0, 0)


class Profile:
    """perf record of some processes, enabled only while something interesting happens."""

    def __init__(self, pids, path, event, call_graph, frequency, pages):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        self.directory = tempfile.mkdtemp(prefix="ri3-profile-")
        control, ack = f"{self.directory}/control", f"{self.directory}/ack"
        os.mkfifo(control)
        os.mkfifo(ack)
        self.control, self.ack = os.open(control, os.O_RDWR), os.open(ack, os.O_RDWR)
        self.path, self.error = path, None
        self.process = subprocess.Popen(
            ["perf", "record", "-D", "-1", "--control", f"fifo:{control},{ack}", "-e", event, "-F", str(frequency), "-m", str(pages),
             *(["--call-graph", call_graph] if call_graph != "none" else []), "-o", path, "-p", ",".join(map(str, pids))],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(f"{self.directory}/log", "w"),
            preexec_fn=raise_capabilities)

    def command(self, text):
        """Sends perf "enable" or "disable" and waits for it to answer; gives up on a perf that is gone."""
        if self.error is not None:
            return
        os.write(self.control, text.encode() + b"\n")
        if not select.select([self.ack], [], [], 10)[0] or self.process.poll() is not None:
            self.error = f"perf record stopped ({self.process.poll()}): {open(f'{self.directory}/log').read().strip()}"
            return
        os.read(self.ack, 16)

    def close(self):
        self.process.send_signal(signal.SIGINT)
        try:
            self.process.wait(60)
        except subprocess.TimeoutExpired:
            self.process.kill()
        error = self.error or "\n".join(line for line in open(f"{self.directory}/log").read().splitlines()
                                        if not line.startswith("[ perf record:") and not line.startswith("Events "))
        for fd in (self.control, self.ack):
            os.close(fd)
        shutil.rmtree(self.directory, ignore_errors=True)
        return error


# --- latency.py ---------------------------------------------------------------------------------------------------

def add_arguments(parser):
    group = parser.add_argument_group("work", "what each operation costs the processor (README.md)")
    group.add_argument("--counters", choices=["auto", "proc", "off"], default="auto",
                       help="auto: the processor's counters where allowed (RI3_PERF=1 ./dev), else CPU time from /proc")
    group.add_argument("--uncounted", choices=["i3", "ri3", "before"],
                       help="count nothing on this desktop: next to --before of the same build, what counting does to times")
    group.add_argument("--idle", type=float, default=10, metavar="SECONDS",
                       help="count each desktop doing nothing this long before the operations (0: not)")
    group.add_argument("--allocations", action="store_true",
                       help="also count malloc in every program (a run of its own: it makes everything slower)")
    group.add_argument("--profile", metavar="OPERATION,...",
                       help="perf record the window manager and display server during these operations ('all')")
    group.add_argument("--profile-event", default="cycles", help="what perf record samples, e.g. cache-misses")
    group.add_argument("--profile-call-graph", default="dwarf,16384", help="perf record --call-graph (none: without)")
    group.add_argument("--profile-frequency", type=int, default=20000)
    # Each perf record locks its buffers in memory, one per processor; all of a user's together may take 516 kB a
    # processor (perf_event_mlock_kb), so that i3's and ri3's fit side by side.
    group.add_argument("--profile-mmap-pages", type=int, default=32, help="perf record -m: buffer pages per processor")
    group.add_argument("--profile-dir", default=f"{ROOT}/target/perf", help="perf record writes DESKTOP-CLIENTS.data here")


@contextlib.contextmanager
def starting(options, directory):
    """Around starting a desktop in latency.py's child: programs started meanwhile get what --allocations needs, and
    none of them the capabilities of RI3_PERF=1. Programs whose parent exits (i3 starts programs that way) stay
    children of this process, so that all can be found."""
    libc.prctl(PR_CAP_AMBIENT, CAP_AMBIENT_CLEAR_ALL, 0, 0, 0)
    libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)
    saved = {key: os.environ.get(key) for key in ("LD_PRELOAD", "RI3_ALLOCATIONS")}
    if options.allocations:
        os.makedirs(f"{directory}/allocations")
        os.environ["LD_PRELOAD"] = build_allocations(directory)
        os.environ["RI3_ALLOCATIONS"] = f"{directory}/allocations"
    try:
        yield
    finally:
        for key, value in saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value


def desktop_roles(name):
    return [("wm", OWN), ("clients", STARTED)] if name in SERVERS else [("clients", ALL)]


def desktop_group(name):
    return "wm" if name in SERVERS else "clients"


class Work:
    """What latency.py counts on one desktop: each operation, the desktop doing nothing, and its memory."""

    def __init__(self, desktop, clients):
        options = getattr(desktop, "options", None)
        roots = getattr(desktop, "roots", None)
        self.enabled = roots is not None and options is not None and options.counters != "off"
        self.enabled = self.enabled and options.uncounted != desktop.which
        if not self.enabled:
            return
        self.desktop, self.options = desktop, options
        # Not the desktop: the busy loops of --load and what this module starts itself.
        self.exclude = {p.pid for p in desktop.processes} - set(roots)
        self.counting = Counting(self.find, desktop_roles, desktop_group, "perf" if options.counters == "auto" else "proc")
        directory = f"{desktop.directory}/allocations"
        self.allocations = Allocations(directory, desktop_group) if options.allocations else None
        # The processors of this desktop (latency.py's taskset): what else ran on them meanwhile is `foreign_ms`.
        self.cpus = os.sched_getaffinity(roots[0])
        self.operations = set((options.profile or "").split(",")) - {""}
        self.profile = None
        if self.operations:
            # Not a fork of the window manager that is about to exec: perf gives up on a process that is gone.
            time.sleep(0.2)
            servers = [pid for pid, name in self.find().items() if name in SERVERS and os.path.exists(f"/proc/{pid}")]
            path = f"{options.profile_dir}/{desktop.which}-{clients}.data"
            self.profile = Profile(servers, path, options.profile_event, options.profile_call_graph, options.profile_frequency,
                                   options.profile_mmap_pages)
            self.exclude.add(self.profile.process.pid)

    def find(self):
        return processes(os.getpid(), self.exclude)

    def counted(self):
        return {"counted": self.counting.describe(), "events": list(self.counting.events)}

    def round(self, number):
        """Counts the next round with the next set of the processor's events."""
        if self.enabled:
            self.counting.attach(EVENT_SETS[(number - 1) % len(EVENT_SETS)])

    def begin(self, operation):
        if not self.enabled:
            return None
        if self.profile and (operation in self.operations or "all" in self.operations):
            self.profile.command("enable")
        look = getattr(self.desktop.watcher, "look", None)
        return (self.counting.snapshot(), self.allocations.snapshot() if self.allocations else None,
                look() if look else None, busy(self.cpus))

    def end(self, operation, begun, watcher):
        if not self.enabled:
            return {}
        counted, allocated = self.counting.snapshot(), self.allocations.snapshot() if self.allocations else None
        busy_ms = (busy(self.cpus) - begun[3]) / 1e6
        if self.profile and (operation in self.operations or "all" in self.operations):
            self.profile.command("disable")
        work = self.counting.difference(begun[0], counted)
        if allocated is not None:
            for group, values in self.allocations.difference(begun[1], allocated).items():
                work.setdefault(group, {}).update(values)
        # From the first command to the last change of the picture: "cores" is the CPU time over that.
        result = {"work": work, "span": getattr(watcher, "span", None), "events": list(self.counting.events)}
        # Other programs on this desktop's processors meanwhile (ms): the machine was busy, the times are worth less.
        # `foreign` is their share of those processors over the time counted.
        result["foreign_ms"] = max(0.0, busy_ms - sum(g.get("cpu_ms", 0) for g in work.values()))
        counted_ms = (counted["time"] - begun[0]["time"]) * 1000
        result["foreign"] = result["foreign_ms"] / (counted_ms * len(self.cpus)) if counted_ms > 0 else 0
        if begun[2] is not None:
            result["pixels"] = changed(begun[2], watcher.look())
        return result

    def idle(self, seconds):
        """The desktop doing nothing for `seconds`, each set of events for its share: per second."""
        if not self.enabled or seconds <= 0:
            return None
        totals, durations = {}, {}
        threads_before, begun = thread_wakeups(self.find()), time.monotonic()
        for events in EVENT_SETS:
            self.counting.attach(events)
            before = self.counting.snapshot()
            time.sleep(seconds / len(EVENT_SETS))
            after = self.counting.snapshot()
            for group, values in self.counting.difference(before, after).items():
                for name, value in values.items():
                    totals.setdefault(group, {}).setdefault(name, 0)
                    totals[group][name] += value
                    durations[(group, name)] = durations.get((group, name), 0) + after["time"] - before["time"]
        work = {g: {n: v / durations[(g, n)] for n, v in values.items()} for g, values in totals.items()}
        elapsed, woke = time.monotonic() - begun, {}
        for key, count in thread_wakeups(self.find()).items():
            if count > threads_before.get(key, 0):
                woke[key[0]] = woke.get(key[0], 0) + (count - threads_before.get(key, 0)) / elapsed
        # Which threads woke up, per second ("process/thread"): where to look first.
        return {"operation": "idle", "seconds": seconds, "work": work, "threads": woke, **self.counted()}

    def memory(self):
        return memory(self.find(), desktop_group) if self.enabled else None

    def close(self):
        if not self.enabled:
            return None
        self.counting.close()
        # Programs whose parent exited became children of this process: when they exit, they are this one's to reap.
        for pid, name in processes(os.getpid()).items():
            with contextlib.suppress(OSError):
                if open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[0] == "Z":
                    os.waitpid(pid, os.WNOHANG)
        return self.profile.close() if self.profile else None


def changed(before, after):
    """How many pixels differ between two pictures of Framebuffer.look() (every eighth row): an estimate."""
    count = 0
    for old, new in zip(before, after):
        if old != new:
            count += sum(a != b for a, b in zip(memoryview(old).cast("I"), memoryview(new).cast("I")))
    return count * 8


# --- the report ---------------------------------------------------------------------------------------------------

def median(values):
    return statistics.median(values) if values else None


def fmt(value, width, digits=1, scale=1):
    return f"{'':>{width}}" if value is None else f"{value / scale:>{width}.{digits}f}"


def per_operation(results, desktop, clients, operation, group, name):
    found = [r for r in results if r.get("desktop") == desktop and r.get("clients") == clients
             and r.get("operation") == operation and "work" in r]
    return [r["work"].get(group, {}).get(name) for r in found if r["work"].get(group, {}).get(name) is not None]


def cores(results, desktop, clients, operation, group):
    found = [r for r in results if r.get("desktop") == desktop and r.get("clients") == clients
             and r.get("operation") == operation and r.get("work") and r.get("span")]
    return [r["work"].get(group, {}).get("cpu_ms", 0) / r["span"] for r in found]


def ratio(a, b):
    return a / b if a is not None and b else None


# Columns of the tables: (header, width, function of (results, desktop, clients, operation, group) -> text).
def column(header, width, digits, scale, name):
    return header, width, lambda r, d, c, o, g: fmt(median(per_operation(r, d, c, o, g, name)), width, digits, scale)


WORK_COLUMNS = [
    column("CPU ms", 7, 2, 1, "cpu_ms"),
    column("M inst", 7, 2, 1e6, "instructions"),
    ("IPC", 5, lambda r, d, c, o, g: fmt(ratio(median(per_operation(r, d, c, o, g, "instructions")),
                                              median(per_operation(r, d, c, o, g, "cycles"))), 5, 2)),
    ("cores", 6, lambda r, d, c, o, g: fmt(median(cores(r, d, c, o, g)), 6, 2)),
    column("wakeup", 7, 0, 1, "wakeups"),
    column("faults", 7, 0, 1, "faults"),
]
CACHE_COLUMNS = [
    column("cache", 6, 1, 1e3, "cache_misses"), column("L1", 6, 1, 1e3, "l1_misses"),
    column("LLC", 6, 2, 1e3, "llc_misses"), column("L1i", 6, 1, 1e3, "l1i_misses"),
    column("TLB", 6, 2, 1e3, "tlb_misses"), column("branch", 7, 1, 1e3, "branch_misses"),
]
ALLOC_COLUMNS = [column("allocs", 7, 0, 1, "allocs"), column("kB", 7, 1, 1e3, "alloc_bytes")]


def table(results, desktops, clients, operations, group, columns, title):
    width = sum(w + 1 for _, w, _ in columns)
    print(f"\n  {title}")
    print(f"  {'':18}" + "".join(f"{desktop:^{width}}" for desktop in desktops))
    print(f"  {'':18}" + "".join(" " + "".join(f"{h:>{w}} " for h, w, _ in columns)[:-1] for _ in desktops))
    for operation in operations:
        line = f"  {operation:18}"
        for desktop in desktops:
            line += " " + " ".join(f(results, desktop, clients, operation, group) for _, _, f in columns)
        print(line.rstrip())


def report(results, desktops, titles, operations):
    worked = [r for r in results if "work" in r or r.get("operation") in ("idle", "memory")]
    if not worked:
        return
    counted = next((r["counted"] for r in worked if r.get("counted")), None)
    names = {"wm": "window manager and display server (i3 + Xvfb; ri3 + ri3-session + Xwayland if it runs)",
             "clients": "clients (the terminals and programs; not the same on both sides)"}
    print(f"\nWork per operation, medians. {counted or ''}")
    print("  CPU ms: CPU time of all threads; M inst: millions of instructions; IPC: instructions per cycle; cores: CPU")
    print("  time over the time until the finished picture; wakeup: context switches; faults: page faults.")
    for clients in dict.fromkeys(r["clients"] for r in worked):
        for group in GROUPS:
            table(results, desktops, clients, operations, group, WORK_COLUMNS, f"{titles.get(clients, clients)}: {names[group]}")
        print("\n  cache: misses of the last level cache, L1: L1 data misses, LLC: LLC load misses, L1i: L1 instruction")
        print("  misses, TLB: data TLB misses, branch: mispredicted branches; thousands, each counted in half the rounds")
        for group in GROUPS:
            table(results, desktops, clients, operations, group, CACHE_COLUMNS, f"{titles.get(clients, clients)}: {group}, cache, thousands")
        if any("allocs" in (r.get("work") or {}).get(g, {}) for r in worked for g in GROUPS):
            for group in GROUPS:
                table(results, desktops, clients, operations, group, ALLOC_COLUMNS, f"{titles.get(clients, clients)}: {group}, allocations")
        idle = [r for r in worked if r.get("operation") == "idle" and r["clients"] == clients]
        if idle:
            print(f"\n  {titles.get(clients, clients)}: doing nothing, per second")
            print(f"  {'':18} {'CPU ms':>7} {'M inst':>7} {'wakeup':>7} {'faults':>7} {'cache':>7} {'L1':>7}")
            for r in idle:
                if startup := r.get("startup"):
                    wm = startup["work"].get("wm", {})
                    print(f"  {r['desktop']} clients still active, sampled again"
                          f" (first interval: wm {wm.get('wakeups', 0):.2f} wakeups/s, {wm.get('cpu_ms', 0):.2f} ms CPU/s)")
                for group in GROUPS:
                    w = r["work"].get(group, {})
                    line = f"  {r['desktop'] + ' ' + group:18} {fmt(w.get('cpu_ms'), 7, 2)} {fmt(w.get('instructions'), 7, 2, 1e6)}"
                    line += f" {fmt(w.get('wakeups'), 7, 1)} {fmt(w.get('faults'), 7, 1)} {fmt(w.get('cache_misses'), 7, 0)} {fmt(w.get('l1_misses'), 7, 0)}"
                    print(line.rstrip())
                woke = sorted((r.get("threads") or {}).items(), key=lambda item: -item[1])[:6]
                if woke:
                    print(f"  {'':18} woke: " + ", ".join(f"{name} {count:.1f}" for name, count in woke))
        held = [r for r in worked if r.get("operation") == "memory" and r["clients"] == clients]
        if held:
            print(f"\n  {titles.get(clients, clients)}: memory before the first and after the last round, MB")
            print(f"  {'':18} {'resident':>17} {'own (Anonymous)':>17}")
            for r in held:
                for group in GROUPS:
                    a, b = r["start"].get(group, {}), r["end"].get(group, {})
                    print(f"  {r['desktop'] + ' ' + group:18} {fmt(a.get('rss_mb'), 7, 1)} → {fmt(b.get('rss_mb'), 7, 1)}"
                          f" {fmt(a.get('anon_mb'), 7, 1)} → {fmt(b.get('anon_mb'), 7, 1)}")


# --- on its own ---------------------------------------------------------------------------------------------------

def look(pids, seconds):
    """{name: {metric: per second}} of running processes {pid: name} over `seconds` (their threads and what they fork
    until it execs), each set of the processor's events for its share. Changes nothing in them."""
    counting = Counting(lambda: {p: n for p, n in pids.items() if os.path.exists(f"/proc/{p}")},
                        lambda name: [(name, OWN)], lambda name: name)
    totals, durations = {}, {}
    for events in EVENT_SETS if counting.perf else [()]:
        counting.attach(events)
        before = counting.snapshot()
        time.sleep(seconds / (len(EVENT_SETS) if counting.perf else 1))
        after = counting.snapshot()
        for group, values in counting.difference(before, after).items():
            for name, value in values.items():
                totals.setdefault(group, {})[name] = totals.get(group, {}).get(name, 0) + value
                durations[(group, name)] = durations.get((group, name), 0) + after["time"] - before["time"]
    counting.close()
    return {g: {n: v / durations[(g, n)] for n, v in values.items()} for g, values in totals.items()}, counting.describe()


def print_look(found, described):
    print(described)
    print(f"{'per second':14} {'CPU ms':>7} {'M inst':>8} {'IPC':>5} {'wakeups':>8} {'faults':>7} {'k cache':>8} {'k L1':>7} {'k LLC':>7} {'k TLB':>7}")
    for name, w in found.items():
        print(f"{name:14} {fmt(w.get('cpu_ms'), 7, 2)} {fmt(w.get('instructions'), 8, 2, 1e6)}"
              f" {fmt(ratio(w.get('instructions'), w.get('cycles')), 5, 2)} {fmt(w.get('wakeups'), 8, 1)} {fmt(w.get('faults'), 7, 1)}"
              f" {fmt(w.get('cache_misses'), 8, 1, 1e3)} {fmt(w.get('l1_misses'), 7, 1, 1e3)}"
              f" {fmt(w.get('llc_misses'), 7, 2, 1e3)} {fmt(w.get('tlb_misses'), 7, 2, 1e3)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=10)
    parser.add_argument("pid", type=int, nargs="+")
    options = parser.parse_args()
    pids = {}
    for pid in options.pid:
        with open(f"/proc/{pid}/stat") as file:
            pids[pid] = f"{file.read().split('(', 1)[1].rsplit(')', 1)[0]} {pid}"
    print_look(*look(pids, options.seconds))


if __name__ == "__main__":
    main()
