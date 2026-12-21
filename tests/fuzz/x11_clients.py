#!/usr/bin/env python3
"""Fuzz X11 clients against a private headless ri3 and Xwayland.

    ./dev python3 tests/fuzz/x11_clients.py --seconds 60 --seed 1
    ./dev python3 tests/fuzz/x11_clients.py --show 17
    ./dev python3 tests/fuzz/x11_clients.py --replay tests/fuzz/cases/x11/*.json

Each JSON case is a replayable sequence of X11 operations. A separate Wayland
and X11 client stay connected as witnesses. No host display or bus is inherited.
The small wire client in x11.py deliberately allows malformed properties.
"""
import argparse
import json
import os
import random
import shutil
import struct
import sys
import time
import traceback

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import wayland as wayland_fuzz  # noqa: E402
from wayland import resources, start, witness  # noqa: E402
from wm import TREE, VERSION, WORKSPACES  # noqa: E402
from x11 import ENTER, MOTION, X11  # noqa: E402

SCRATCH = "/tmp/claude-1000/ri3/bughunt7"
wayland_fuzz.SCRATCH = SCRATCH
NUMBERS = [0, 1, 2, 0x7fff, 0x8000, 0x7fffffff, 0xffffffff, 0x80000000]
PROPERTIES = [
    ("WM_NAME", "STRING"), ("_NET_WM_NAME", "UTF8_STRING"), ("WM_CLASS", "STRING"),
    ("WM_HINTS", "WM_HINTS"), ("WM_NORMAL_HINTS", "WM_SIZE_HINTS"),
    ("WM_TRANSIENT_FOR", "WINDOW"), ("_NET_WM_WINDOW_TYPE", "ATOM"),
    ("_NET_WM_STATE", "ATOM"), ("_NET_WM_STRUT", "CARDINAL"),
    ("_NET_WM_STRUT_PARTIAL", "CARDINAL"), ("_MOTIF_WM_HINTS", "_MOTIF_WM_HINTS"),
    ("WM_PROTOCOLS", "ATOM"), ("_NET_WM_PID", "CARDINAL"),
    ("_NET_WM_ICON", "CARDINAL"), ("WM_CLIENT_LEADER", "WINDOW"),
]
MESSAGES = ["_NET_ACTIVE_WINDOW", "_NET_WM_STATE", "_NET_WM_MOVERESIZE",
            "_NET_CLOSE_WINDOW", "WM_CHANGE_STATE", "_NET_REQUEST_FRAME_EXTENTS",
            "XdndEnter", "XdndPosition", "XdndDrop", "XdndLeave"]


def generation(seed, count):
    rng = random.Random(seed)
    steps = [{"op": "create", "window": "a"},
             {"op": "text", "window": "a", "name": "_NET_WM_NAME", "value": "fuzz-a"},
             {"op": "map", "window": "a"},
             {"op": "create", "window": "b"},
             {"op": "text", "window": "b", "name": "_NET_WM_NAME", "value": "fuzz-b"},
             {"op": "map", "window": "b"}]
    family = seed % 5
    for _ in range(count):
        window = rng.choice(["a", "b"])
        if family == 0:
            name, normal = rng.choice(PROPERTIES)
            fmt = rng.choice([8, 16, 32])
            kind = rng.choice([normal, "ATOM", "CARDINAL", "STRING", "WINDOW", "UTF8_STRING"])
            length = rng.choice([0, 1, 2, 3, 5, 9, 18, 32])
            data = bytes(rng.randrange(256) for _ in range(length * fmt // 8))
            if name == "_NET_WM_ICON" and fmt == 32 and length >= 2:
                # Claimed dimensions much larger than the available pixels.
                data = struct.pack("<II", rng.choice(NUMBERS), rng.choice(NUMBERS)) + data[8:]
            steps.append({"op": "property", "window": window, "name": name,
                          "kind": kind, "format": fmt, "hex": data.hex()})
        elif family == 1:
            op = rng.choice(["map", "unmap", "destroy", "configure", "override", "reparent", "reuse"])
            step = {"op": op, "window": window}
            if op == "configure":
                step.update({field: rng.choice(NUMBERS) if field in ("width", "height") else
                             rng.choice([0, 1, -1, 0x7fff, -0x8000, 0x7fffffff, -0x80000000])
                             for field in ("x", "y", "width", "height")})
            elif op == "override":
                step["value"] = rng.randrange(2)
            elif op == "reparent":
                step["parent"] = rng.choice(["root", "a", "b"])
            steps.append(step)
        elif family == 2:
            kind = rng.choice(MESSAGES)
            data = [rng.choice(NUMBERS) for _ in range(5)]
            if kind == "_NET_WM_STATE":
                data[:3] = [rng.randrange(4), rng.choice(["_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_STICKY", 0xffffffff]),
                            rng.choice(["_NET_WM_STATE_DEMANDS_ATTENTION", 0xffffffff])]
            if kind == "_NET_ACTIVE_WINDOW":
                data[0] = rng.choice([0, 1, 2, 0xffffffff])
            steps.append({"op": "message", "window": rng.choice([window, "foreign"]),
                          "name": kind, "data": data})
        elif family == 3:
            op = rng.choice(["transient", "delete", "property", "map", "unmap"])
            if op == "transient":
                steps.append({"op": "transient", "window": window,
                              "parent": rng.choice(["root", "a", "b", "missing"])})
            elif op == "delete":
                steps.append({"op": op, "window": window, "name": rng.choice(PROPERTIES)[0]})
            elif op == "property":
                steps.append({"op": op, "window": window, "name": "WM_NORMAL_HINTS",
                              "kind": "WM_SIZE_HINTS", "format": 32,
                              "hex": struct.pack("<18I", 0x1f0, *[rng.choice(NUMBERS) for _ in range(17)]).hex()})
            else:
                steps.append({"op": op, "window": window})
        else:
            selection = rng.choice(["CLIPBOARD", "PRIMARY", "XdndSelection"])
            op = rng.choice(["own", "convert", "disown", "selection_data"])
            step = {"op": op, "window": window, "selection": selection}
            if op == "selection_data":
                step["size"] = rng.choice([0, 4, 4096, 65536])
                step["kind"] = rng.choice(["STRING", "UTF8_STRING", "INCR"])
            steps.append(step)
    return {"seed": seed, "family": ["properties", "events", "messages", "relations", "selections"][family],
            "steps": steps}


def resolve(value, windows, bad):
    if isinstance(value, str):
        if value == "root":
            return bad.root
        if value == "missing":
            return bad.base | bad.mask
        if value in windows:
            return windows[value]
        return bad.atom(value)
    return value


def perform(wm, bad, step, windows):
    op = step["op"]
    if op == "ipc":
        # ri3 manages a window mapped just before once it has read Xwayland's events about it, which a busy machine
        # delays past the IPC command: its criteria match nothing yet, and such a command changes nothing.
        deadline = time.monotonic() + 2
        while True:
            result = wm.command(step["command"])
            if all(item.get("success") for item in result):
                return
            unmatched = all("criteria don't match" in item.get("error", "") for item in result if not item.get("success"))
            if not unmatched or time.monotonic() > deadline:
                raise AssertionError(f"IPC command failed: {result}")
            time.sleep(0.02)
    if op == "assert_workspace":
        focused = [ws["name"] for ws in wm.ipc.ask(WORKSPACES) if ws["focused"]]
        if focused != [step["name"]]:
            raise AssertionError(f"focused workspace {focused}, expected {step['name']}")
        return
    name = step.get("window", "a")
    if op == "create":
        windows[name] = bad.create(color=0x202020)
        return
    window = resolve(name, windows, bad)
    if op == "property":
        bad.property(window, step["name"], step["kind"], step["format"], bytes.fromhex(step["hex"]))
    elif op == "numbers":
        bad.numbers(window, step["name"], step["kind"], *step["values"])
    elif op == "text":
        bad.text(window, step["name"], step["value"])
    elif op == "delete":
        bad.delete_property(window, step["name"])
    elif op == "map":
        bad.map(window)
    elif op == "unmap":
        bad.unmap(window)
    elif op == "destroy":
        bad.destroy(window)
    elif op == "configure":
        bad.configure(window, *((step[field] + 0x80000000) % 0x100000000 - 0x80000000
                                for field in ("x", "y", "width", "height")))
    elif op == "override":
        bad.request(2, 0, struct.pack("<II", window, 1 << 9) + struct.pack("<I", step["value"]))
    elif op == "reparent":
        bad.request(7, 0, struct.pack("<IIhh", window, resolve(step["parent"], windows, bad), 0, 0))
    elif op == "reuse":
        bad.destroy(window)
        bad.sync()
        bad.create(color=0x202020, xid=window)
        bad.map(window)
    elif op == "transient":
        bad.numbers(window, "WM_TRANSIENT_FOR", "WINDOW", resolve(step["parent"], windows, bad))
    elif op == "message":
        bad.message(window, step["name"], *(resolve(v, windows, bad) for v in step["data"]))
    elif op in ("own", "disown"):
        owner = window if op == "own" else 0
        bad.request(22, 0, struct.pack("<III", owner, bad.atom(step["selection"]), 0))
    elif op == "convert":
        bad.request(24, 0, struct.pack("<IIIII", window, bad.atom(step["selection"]),
                                       bad.atom("UTF8_STRING"), bad.atom("RI3_FUZZ_SELECTION"), 0))
    elif op == "selection_data":
        if step["kind"] == "INCR":
            bad.property(window, "RI3_FUZZ_SELECTION", "INCR", 32, struct.pack("<I", step["size"]))
        else:
            bad.property(window, "RI3_FUZZ_SELECTION", step["kind"], 8, bytes([0x41]) * step["size"])
    else:
        raise ValueError(f"unknown operation: {op}")


def check(wm, wayland, xgood, xgood_id, before):
    if wm.process.poll() is not None:
        raise AssertionError(f"ri3 exited ({wm.process.returncode})")
    wm.ipc.ask(VERSION)
    tree = wm.ipc.ask(TREE)
    wayland.roundtrip()
    xgood.sync()
    names, focused = [], []

    def walk(node):
        if node.get("window") == xgood_id:
            names.append("x11")
        if node.get("name") == "fuzz-witness":
            names.append("wayland")
        if node.get("focused"):
            focused.append(node)
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            walk(child)

    walk(tree)
    if "x11" not in names or "wayland" not in names:
        raise AssertionError(f"a witness disappeared from the tree: {names}")
    if len(focused) != 1:
        raise AssertionError(f"tree has {len(focused)} focused nodes")
    log = wm.log()
    if "panicked at" in log or "panicked" in log and "thread '" in log:
        raise AssertionError("ri3 panicked")
    return resources(wm.process.pid)


def probe_x11_input(wm, xgood, xgood_id, input_, pointer):
    def find(node):
        if node.get("window") == xgood_id:
            return node["rect"]
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            if rect := find(child):
                return rect
        return None

    rect = find(wm.ipc.ask(TREE))
    if not rect or rect["width"] < 1 or rect["height"] < 1:
        raise AssertionError("X11 witness has no visible rectangle")
    xgood.poll()
    pointer.motion_absolute(0, 0, 0, 1280, 720)
    pointer.frame()
    pointer.motion_absolute(1, rect["x"] + rect["width"] // 2, rect["y"] + rect["height"] // 2, 1280, 720)
    pointer.frame()
    input_.roundtrip()
    if not xgood.wait_event(lambda event: event[0] & 127 in (ENTER, MOTION), timeout=1):
        raise AssertionError("X11 witness receives no pointer input")


def one(case, repeat=1, verbose=False):
    # Each replay has a private runtime directory and no inherited host sockets.
    path, wm = start(xwayland=True)
    clients = []
    try:
        wayland, top, input_, vp, received = witness(wm)
        clients.extend([wayland, input_])
        xgood = X11(wm.environment["DISPLAY"])
        clients.append(xgood)
        xgood_id = xgood.create(color=0x00ff00)
        xgood.text(xgood_id, "_NET_WM_NAME", "x11-witness")
        xgood.map(xgood_id)
        xgood.sync()
        foreign = X11(wm.environment["DISPLAY"])
        clients.append(foreign)
        foreign_id = foreign.create(color=0x303030)
        foreign.text(foreign_id, "_NET_WM_NAME", "foreign-target")
        foreign.map(foreign_id)
        foreign.sync()
        if not wm.wait(lambda: xgood_id in wm.names()):
            raise AssertionError("X11 witness was not managed")
        probe_x11_input(wm, xgood, xgood_id, input_, vp)
        baseline = check(wm, wayland, xgood, xgood_id, resources(wm.process.pid))
        warm = None
        for iteration in range(repeat):
            bad = X11(wm.environment["DISPLAY"])
            clients.append(bad)
            windows = {"foreign": foreign_id}
            for index, step in enumerate(case["steps"]):
                if verbose:
                    print(f"{index}: {step}", flush=True)
                perform(wm, bad, step, windows)
                bad.sync()
                check(wm, wayland, xgood, xgood_id, baseline)
            bad.close()
            wm.ipc.ask(VERSION)
            time.sleep(0.1)  # Xwayland and ri3 observe disconnect on a later loop turn.
            after = check(wm, wayland, xgood, xgood_id, baseline)
            probe_x11_input(wm, xgood, xgood_id, input_, vp)
            if iteration == 1:
                warm = after
            if warm and iteration > 1 and (after[0] > warm[0] + 16384 or after[1] > warm[1] + 4):
                raise AssertionError(f"resources grew after disconnect: {warm} -> {after}")
        return None
    except Exception as exc:
        return f"{type(exc).__name__}: {exc}\n{traceback.format_exc()}\nri3 log:\n{wm.log()[-12000:]}"
    finally:
        for client in clients:
            if client.sock.fileno() >= 0:
                client.close()
        wm.stop()
        shutil.rmtree(path, ignore_errors=True)
        try:
            os.rmdir(SCRATCH)
        except OSError:
            pass  # A saved failure or another live test still uses this task's directory.


def shrink(case, signature, seconds=15):
    end = time.monotonic() + seconds
    steps = case["steps"][:]
    size = max(1, len(steps) // 2)
    while size and time.monotonic() < end:
        removed = False
        for at in range(0, len(steps), size):
            trial = {**case, "steps": steps[:at] + steps[at + size:]}
            failure = one(trial)
            if failure and failure.splitlines()[0] == signature:
                steps = trial["steps"]
                removed = True
                break
        if not removed:
            size //= 2
    return {**case, "steps": steps}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--cases", type=int, default=0)
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument("--show", type=int)
    parser.add_argument("--replay", nargs="+")
    parser.add_argument("--out", default="tests/fuzz/cases/x11")
    options = parser.parse_args()
    if options.repeat < 1:
        parser.error("--repeat must be positive")
    if options.show is not None or options.replay:
        failed = 0
        for source in options.replay or [None]:
            case = json.load(open(source)) if source else generation(options.show, options.steps)
            print(json.dumps(case, indent=2))
            failure = one(case, options.repeat, verbose=True)
            print(failure or "all invariants hold")
            failed += bool(failure)
        return int(bool(failed))
    os.makedirs(options.out, mode=0o700, exist_ok=True)
    begun = time.monotonic()
    passed = failed = 0
    seed = options.seed
    while (not options.cases or passed + failed < options.cases) and time.monotonic() - begun < options.seconds:
        case = generation(seed, options.steps)
        failure = one(case, options.repeat)
        if failure:
            failed += 1
            print(f"seed {seed}: {failure.splitlines()[0]}", flush=True)
            case = shrink(case, failure.splitlines()[0])
            file = f"{options.out}/seed-{seed}.json"
            with open(file, "w") as output:
                json.dump(case, output, indent=2)
            print(f"  {file}: {len(case['steps'])} steps", flush=True)
        else:
            passed += 1
            print(f"seed {seed}: passed", flush=True)
        seed += 1
    print(f"{passed + failed} seeds: {passed} passed, {failed} failed")
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
