#!/usr/bin/env python3
"""Monitors that come and go between windows and commands: ri3 is checked after every step, and compared with the real
i3 (on Xvfb, with RandR 1.5 monitors) as long as i3 is meant to end the same.

    outputs.py --seconds 60 [--seed 1] [--jobs 4] [--steps 40] [--x11 0.3] [--restarts 0.1] [--no-i3]   look for bugs
    outputs.py --replay case.json …                                                                 cases step by step
    outputs.py --replay tests/fuzz/cases/outputs/*.json                                            what was found and fixed
    outputs.py --show 133                                                                     the case of one seed

A case has every monitor it uses in `monitors` ([width, height, x, y]), the ones connected at the start first
(`outputs`). Steps besides those of i3diff.py (see generate.py):

    ["plug", 2]  ["unplug", 2]                         monitor 2 is connected or disconnected (the headless backend's
                                                       test message; RandR monitors in i3)
    ["randr", 1, {"mode": [w, h]}]                     wlr-randr: also {"scale": 1.5}, {"pos": [x, y]},
                                                       {"transform": "90"}, {"off": true}, {"on": true}
    ["power", 1, false]                                `output NAME power off`: the monitor sleeps (DPMS), nothing moves

What has to hold after every step in ri3 (`check`): no window is lost or there twice, every workspace is on a monitor
that is on and every monitor shows one, the focus is on a visible workspace, a fullscreen window covers its monitor,
a floating window stays on its monitor when monitors change, windows were told the size they have and the scale of
their monitor, and ri3's log has no panic, error or warning. i3 runs the same steps with its monitors set to where ri3
put them; the trees are compared until a step that ri3 is meant to do otherwise (a monitor that comes back gets its
workspaces back, the last one going away keeps them).
"""
import argparse
import collections
import json
import math
import multiprocessing
import os
import random
import re
import subprocess
import sys
import time
import traceback

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare  # noqa: E402
import i3diff  # noqa: E402
from generate import Generator  # noqa: E402
from wm import I3, OUTPUTS, TREE, WORKSPACES, Died, Ri3, new_directory, remove_directory  # noqa: E402

HEADLESS_OUTPUTS = 0x7269_0030
SIZES = [(1280, 720), (1920, 1080), (1024, 768), (1080, 1920), (2560, 1440), (800, 600)]
SCALES = [1, 2, 1.5, 1.25]
TRANSFORMS = ["normal", "90", "180", "270"]
OUTPUT_STEPS = ("plug", "unplug", "randr", "power")
POSITIONS_X, POSITIONS_Y = [0, 640, 800, 1024, 1280, 1920, 2560], [0, 0, 0, 300, 720, 1080]
ROOM = (5120, 3640)


# ----- what runs it -----

class Ri3Monitors(Ri3):
    """ri3 on the headless backend with outputs that tests plug in and unplug."""

    def __init__(self, directory, case, **kwargs):
        self.gtk4 = {}
        self.monitors = case["monitors"]
        # The next ri3 of a restart starts with the monitors that are plugged in then, not those of the case's start.
        env = {"RI3_HEADLESS_MONITORS": f"{directory}/monitors"}
        super().__init__(directory, case["config"], case["outputs"], x11=case.get("x11", False), env=env, **kwargs)

    def output_names(self):
        return [f"HEADLESS-{i + 1}" for i in range(len(self.monitors))]

    def own_config(self):
        # Every monitor has its place, as RandR monitors in i3 do.
        return [f"output HEADLESS-{i + 1} position {x} {y}" for i, (_, _, x, y) in enumerate(self.monitors)]

    def open(self, spec):
        # A real Wayland entry for monitor/restart replays. i3 gets the
        # equivalent tiled X11 window. Only the synthetic clients can be
        # driven by the generator's protocol-specific window operations.
        if not spec.get("gtk4"):
            return super().open(spec)
        name = spec["name"]
        env = dict(self.environment, GDK_BACKEND="wayland", GSK_RENDERER="cairo")
        self.gtk4[name] = subprocess.Popen(["/src/tests/e2e/entry_gtk.py", name, "gtk4"], env=env)
        if not self.wait(lambda: name in self.names(), timeout=5):
            raise Died("GTK 4 window did not appear")
        self.settle()

    def stop(self):
        for app in self.gtk4.values():
            app.kill()
            app.wait()
        super().stop()

    def make_window(self, client, spec, parent):
        window = super().make_window(client, spec, parent)
        top = getattr(window, "top", None)
        if top is not None:
            # What it was told about the scale of its monitor (wl_surface.preferred_buffer_scale).
            top.surface.on["preferred_buffer_scale"] = lambda scale: setattr(top, "buffer_scale", scale)
        return window

    def plug(self, index):
        w, h, _, _ = self.monitors[index]
        request = {"plug": self.output_names()[index], "size": [w, h], "serial": f"monitor {index}"}
        return self.ipc.ask(HEADLESS_OUTPUTS, json.dumps(request))

    def unplug(self, index):
        return self.ipc.ask(HEADLESS_OUTPUTS, json.dumps({"unplug": self.output_names()[index]}))

    def randr(self, index, change):
        """wlr-randr, as kanshi or wdisplays would change a monitor. Returns whether it worked."""
        args = ["wlr-randr", "--output", self.output_names()[index]]
        for key, value in change.items():
            if key == "mode":
                args += ["--custom-mode", f"{value[0]}x{value[1]}"]
            elif key == "pos":
                args += ["--pos", f"{value[0]},{value[1]}"]
            elif key in ("scale", "transform"):
                args += [f"--{key}", str(value)]
            elif key in ("on", "off"):
                args.append(f"--{key}")
        env = {**os.environ, "WAYLAND_DISPLAY": self.wayland, "XDG_RUNTIME_DIR": self.directory}
        done = subprocess.run(args, env=env, capture_output=True, text=True, timeout=10)
        return done.returncode == 0

    def power(self, index, on):
        return self.command(f"output {self.output_names()[index]} power {'on' if on else 'off'}")


class I3Monitors(I3):
    """i3 whose monitors are RandR 1.5 monitors without outputs, changed to be where ri3 has its outputs."""

    def __init__(self, directory, case):
        # The X screen grows with the monitors (`follow`) only as far as it was at the start: as far as a case can put them.
        names = {f"fake-{i}": monitor for i, monitor in enumerate(case["monitors"])}
        names_and_room = {**names, "room": [*ROOM, 0, 0]}
        super().__init__(directory, case["config"], case["outputs"], like_wayland=not case.get("x11"), monitors=names,
                         screen=names_and_room.values())
        self.shown = {name: tuple(o) for name, o in zip(names, [(x, y, w, h) for w, h, x, y in case["outputs"]])}

    def make_window(self, client, spec, parent):
        if spec.get("gtk4"):
            return self.x_window(client, spec, parent)
        return super().make_window(client, spec, parent)

    def follow(self, rects):
        """Sets the monitors to `rects` ({name: (x, y, width, height)}) at once: i3 asks for the monitors only after."""
        x = self.sync_client
        x.request(36)  # GrabServer
        for name in [n for n in self.shown if n not in rects or rects[n] != self.shown[n]]:
            x.delete_monitor(name)
            del self.shown[name]
        for name, (left, top, width, height) in rects.items():
            if name not in self.shown:
                x.set_monitor(name, left, top, width, height)
                self.shown[name] = (left, top, width, height)
        if rects:
            # As xrandr does: the screen reaches as far as the monitors, i3 makes global fullscreen that large.
            x.screen_size(max(r[0] + r[2] for r in rects.values()), max(r[1] + r[3] for r in rects.values()))
        x.request(37)  # UngrabServer
        x.sync()
        self.settle()


# ----- cases -----

class OutputsGenerator(Generator):
    """i3diff's windows and commands, with monitors that come and go in between."""

    def __init__(self, random, monitors, connected, x11=False, restarts=False):
        super().__init__(random, x11=x11, restarts=restarts)
        self.monitors, self.connected = monitors, set(range(connected))
        self.off = set()

    def output(self):
        return "{out%d}" % self.random.randrange(len(self.monitors))

    def command(self):
        r, p = self.random, self.pick
        if self.chance(0.35):
            command = r.choice([
                lambda: f"move workspace to output {self.output()}", lambda: f"focus output {self.output()}",
                lambda: f"move container to output {self.output()}", lambda: f"workspace {r.choice(['1', '2', '3', '4', 'mail'])}",
                lambda: f"move container to workspace {r.choice(['1', '2', '3', '4', 'mail'])}", lambda: "fullscreen toggle",
                lambda: "fullscreen toggle global", lambda: "floating toggle", lambda: "move scratchpad", lambda: "scratchpad show",
                lambda: "sticky toggle", lambda: f"move position {p('0 0', '100 100', '1500 200', 'center')}",
                lambda: f"move workspace to output {p('left', 'right', 'up', 'down', 'next')}",
            ])()
        else:
            command = super().command()
        # i3's RandR monitors have no primary one.
        return re.sub(r"\bprimary\b", self.output(), command)

    def config(self):
        lines = super().config()
        lines = [re.sub(r"\bprimary\b", "{out0}", line) for line in lines if not line.startswith("mouse_warping")]
        for _ in range(self.random.randint(0, 3)):
            outputs = " ".join(self.random.sample([f"{{out{i}}}" for i in range(len(self.monitors))], self.random.randint(1, 2)))
            lines.append(f"workspace {self.random.choice(['1', '2', '3', '4', 'mail'])} output {outputs}")
        # One assignment for each workspace: ri3 says that a second is an error.
        assigned, kept = set(), []
        for line in lines:
            match = re.match(r'workspace (".*?"|\S+) output ', line)
            if match and match.group(1).strip('"') in assigned:
                continue
            if match:
                assigned.add(match.group(1).strip('"'))
            kept.append(line)
        return kept

    def output_step(self):
        r = self.random
        index = r.randrange(len(self.monitors))
        roll = r.random()
        if index not in self.connected:
            self.connected.add(index)
            return ["plug", index]
        if roll < 0.3:
            self.connected.discard(index)
            return ["unplug", index]
        if roll < 0.4:
            return ["power", index, self.chance(0.5)]
        if roll < 0.55:
            on = index in self.off
            (self.off.discard if on else self.off.add)(index)
            return ["randr", index, {"on": True} if on else {"off": True}]
        kind = r.choice(["mode", "mode", "scale", "pos", "pos", "transform"])
        if kind == "mode":
            value = list(r.choice(SIZES))
        elif kind == "scale":
            value = r.choice(SCALES)
        elif kind == "pos":
            value = [r.choice(POSITIONS_X), r.choice(POSITIONS_Y)]
        else:
            value = r.choice(TRANSFORMS)
        return ["randr", index, {kind: value}]

    def step(self):
        roll = self.random.random()
        if roll < 0.22 and self.names:
            return self.output_step()
        while True:
            step = super().step()
            if step[0] not in ("reload", "title"):
                return step


def case_for(seed, options):
    r = random.Random(seed)
    x11 = r.random() < options.x11
    count = r.choice([2, 3, 3, 4])
    # Side by side or below, so that no two are in the same place (i3 would take them for clones), within ROOM (the X
    # screen of i3 is as large).
    monitors, x = [], 0
    for i in range(count):
        w, h = r.choice(SIZES)
        below = max((m[1] + m[3] for m in monitors), default=0)
        if (i and r.random() < 0.25 or x + w > ROOM[0]) and below + h <= ROOM[1]:
            monitors.append([w, h, r.choice([0, 640]), below])
        elif x + w <= ROOM[0]:
            monitors.append([w, h, x, 0])
            x += w
        else:
            break
    connected = r.choice([1, 2, 2, count])
    generator = OutputsGenerator(r, monitors, connected, x11=x11, restarts=r.random() < options.restarts)
    config = generator.config()
    steps = [generator.step() for _ in range(options.steps)]
    return {"seed": seed, "x11": x11, "monitors": monitors, "outputs": monitors[:connected], "config": config, "steps": steps}


# ----- what has to hold -----

class Problem(compare.Difference):
    def __init__(self, kind, text):
        super().__init__(kind, kind, text, "")

    def __str__(self):
        return f"{self.field}: {self.i3}"


def walk(node, parents=()):
    yield node, parents
    for child in node["nodes"] + node["floating_nodes"]:
        yield from walk(child, (*parents, node))


def center(r):
    return r["x"] + r["width"] // 2, r["y"] + r["height"] // 2


def contains(r, point):
    return r["x"] <= point[0] < r["x"] + r["width"] and r["y"] <= point[1] < r["y"] + r["height"]


def overlap(a, b):
    return min(a["x"] + a["width"], b["x"] + b["width"]) > max(a["x"], b["x"]) and min(a["y"] + a["height"], b["y"] + b["height"]) > max(a["y"], b["y"])


def logical(size, scale, transform):
    w, h = size
    if transform in ("90", "270", "flipped-90", "flipped-270"):
        w, h = h, w
    return math.ceil(w / scale), math.ceil(h / scale)


class Monitors:
    """What the case did to the monitors, and so what ri3 should show."""

    def __init__(self, case):
        self.case = case
        self.connected = set(range(len(case["outputs"])))
        self.enabled = set(range(len(case["monitors"])))
        self.sizes = [tuple(m[:2]) for m in case["monitors"]]
        self.scales = [1] * len(case["monitors"])
        self.transforms = ["normal"] * len(case["monitors"])
        self.gone = set()      # was on and is off now: what comes back gets its workspaces back in ri3
        self.returned = None   # why the comparison with i3 ended

    def on(self):
        return self.connected & self.enabled

    def apply(self, step, worked):
        before = self.on()
        kind, index = step[0], step[1]
        if kind == "plug" and worked:
            self.connected.add(index)
        elif kind == "unplug" and worked:
            self.connected.discard(index)
        elif kind == "randr" and worked:
            change = step[2]
            if change.get("off"):
                self.enabled.discard(index)
            if change.get("on"):
                self.enabled.add(index)
                # A monitor that is off has no mode, scale or transform a client could keep: the config's come back.
                self.sizes[index], self.scales[index], self.transforms[index] = tuple(self.case["monitors"][index][:2]), 1, "normal"
            if "mode" in change:
                self.sizes[index] = tuple(change["mode"])
            if "scale" in change:
                self.scales[index] = change["scale"]
            if "transform" in change:
                self.transforms[index] = change["transform"]
        after = self.on()
        if after & self.gone and not self.returned:
            self.returned = "a monitor that comes back gets its workspaces back in ri3, in i3 only the ones assigned to it (i3/src/randr.c:456-536)"
        if not after and not self.returned:
            self.returned = "ri3 keeps the workspaces of the last monitor until another comes, i3 falls back to the root window (i3/src/randr.c:937-946)"
        self.gone |= before - after
        self.gone -= after

    def size(self, index):
        return logical(self.sizes[index], self.scales[index], self.transforms[index])


def check(ri3, monitors, before, output_step, log_start):
    """Everything that has to hold in ri3 now. `before` is what this found after the last step, and is updated."""
    problems = []
    tree, workspaces, outputs = ri3.ipc.ask(TREE), ri3.ipc.ask(WORKSPACES), ri3.ipc.ask(OUTPUTS)
    names = ri3.output_names()
    on = {names[i] for i in monitors.on()}
    reported = {o["name"]: o for o in outputs if o["active"]}

    # The monitors.
    if on and set(reported) != on:
        problems.append(Problem("outputs", f"on are {sorted(reported)}, should be {sorted(on)}"))
    if not on and len(reported) > 1:
        problems.append(Problem("outputs", f"all are off, but {sorted(reported)} are there"))
    for name in set(reported) & on:
        rect, (w, h) = reported[name]["rect"], monitors.size(names.index(name))
        if (rect["width"], rect["height"]) != (w, h):
            problems.append(Problem("output size", f"{name} is {rect['width']}x{rect['height']}, should be {w}x{h}"))

    # Workspaces: each on an output that is there, each output shows one.
    by_name = {w["name"]: w for w in workspaces}
    for w in workspaces:
        if w["output"] not in reported:
            problems.append(Problem("workspace", f"{w['name']} is on {w['output']}, which is not there"))
    for name, output in reported.items():
        shown = [w["name"] for w in workspaces if w["output"] == name and w["visible"]]
        if len(shown) != 1 or output["current_workspace"] not in shown:
            problems.append(Problem("visible", f"{name} shows {shown}, says {output['current_workspace']}"))
    if sum(w["focused"] for w in workspaces) != 1:
        problems.append(Problem("focus", f"focused workspaces: {[w['name'] for w in workspaces if w['focused']]}"))

    # The tree: outputs, focus, windows.
    tree_outputs = {o["name"] for o in tree["nodes"] if o["name"] != "__i3"}
    if tree_outputs != set(reported):
        problems.append(Problem("tree", f"outputs in the tree {sorted(tree_outputs)}, in get_outputs {sorted(reported)}"))
    focused = [(n, p) for n, p in walk(tree) if n["focused"]]
    if len(focused) != 1:
        problems.append(Problem("focus", f"{len(focused)} focused containers"))
    for node, parents in focused:
        ws = next((p for p in [*parents, node] if p["type"] == "workspace"), None)
        if not ws or ws["name"] == "__i3_scratch" or not by_name.get(ws["name"], {}).get("visible"):
            problems.append(Problem("focus", f"the focus is on {node['name']} on {ws and ws['name']}, which is not shown"))
    titles = collections.Counter()
    root = tree["rect"]
    seen = {}
    # Under global fullscreen nothing else is laid out, in i3 neither (i3/src/render.c:286-290).
    global_fullscreen = [n for n, _ in walk(tree) if n["type"] in ("con", "floating_con") and n["fullscreen_mode"] == 2]
    for node, parents in walk(tree):
        if node.get("window_type") is not None or (node["type"] == "con" and node.get("window")):
            titles[node["name"]] += 1
        output = next((p for p in parents if p["type"] == "output"), None)
        ws = next((p for p in [*parents, node] if p["type"] == "workspace"), None)
        if not output or output["name"] == "__i3" or not ws:
            continue
        visible = by_name.get(ws["name"], {}).get("visible")
        # (Negative outer gaps put a workspace's edges outside its output. One with a fullscreen window is not laid out,
        # as in i3: i3/src/render.c:347-353.)
        fullscreen = node["type"] == "workspace" and any(n["fullscreen_mode"] for n, _ in walk(node) if n is not node)
        if node["type"] == "workspace" and visible and not fullscreen and not global_fullscreen and not contains(output["rect"], center(node["rect"])):
            problems.append(Problem("workspace rect", f"{node['name']} at {node['rect']} is not within {output['name']} {output['rect']}"))
        covering = [p for p in parents if p["type"] in ("con", "floating_con") and p["fullscreen_mode"]]
        # (Moved across outputs, a fullscreen window can join another on a workspace, in i3 too: one of them shows.)
        several = len([n for n, _ in walk(ws) if n["fullscreen_mode"] == 1 and n["type"] in ("con", "floating_con")]) > 1
        if node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 1 and visible and not covering and not global_fullscreen and not several:
            if compare.rect(node["rect"]) != compare.rect(output["rect"]):
                problems.append(Problem("fullscreen", f"{node['name']} is fullscreen at {compare.rect(node['rect'])}, its output {output['name']} is at {compare.rect(output['rect'])}"))
        if node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 2 and not covering:
            if compare.rect(node["rect"]) != compare.rect(root):
                problems.append(Problem("fullscreen", f"{node['name']} is fullscreen globally at {compare.rect(node['rect'])}, all outputs are {compare.rect(root)}"))
        if node["type"] == "floating_con" and ws["name"] != "__i3_scratch":
            # Monitors that change keep a window's middle where it was relative to them (floating_fix_coordinates), so
            # one whose middle was on its monitor stays on it.
            label = node["nodes"][0]["name"] if node["nodes"] else "?"
            seen[label] = contains(output["rect"], center(node["rect"]))
            if output_step and before.get(label) and not overlap(node["rect"], output["rect"]):
                problems.append(Problem("floating", f"{label} at {compare.rect(node['rect'])} left {output['name']} {compare.rect(output['rect'])}"))
    before.clear()
    before.update(seen)
    expected = {w.spec["name"] for w in ri3.windows.values() if not w.gone and not getattr(w, "unmapped", False)}
    expected.update(ri3.gtk4)
    lost, twice = expected - set(titles), [t for t, n in titles.items() if n > 1]
    if lost:
        problems.append(Problem("lost", f"windows not in the tree: {sorted(lost)}"))
    if twice:
        problems.append(Problem("twice", f"windows in the tree twice: {sorted(twice)}"))
    if not ri3.x11:
        problems += told(ri3, tree, by_name, reported, monitors)

    log = ri3.log()[log_start:]
    bad = [line for line in log.splitlines() if re.search(r"panicked at|\b(WARN|ERROR)\b", line) and not caused_by_the_case(line)]
    if bad:
        problems.append(Problem("log", bad[0][-300:]))
    return problems


# What ri3 rightly warns about because of what the case asked for: a config the generator made, commands with names that
# are not there.
CASE_WARNINGS = ["ri3::config", "no such binding mode"]


def caused_by_the_case(line):
    return any(text in line for text in CASE_WARNINGS)


def told(ri3, tree, by_name, reported, monitors):
    """Wayland windows on shown workspaces know their size and the scale of their output."""
    problems = []
    windows = {w.spec["name"]: w for w in ri3.windows.values() if not w.gone and hasattr(w, "top")}
    names = ri3.output_names()
    for node, parents in walk(tree):
        window = windows.get(node["name"])
        output = next((p for p in parents if p["type"] == "output"), None)
        ws = next((p for p in parents if p["type"] == "workspace"), None)
        if not window or node.get("window_type") is None or not output or not ws or not by_name.get(ws["name"], {}).get("visible"):
            continue
        others = [n for n, _ in walk(tree) if n["type"] != "workspace" and n is not node and not any(n is p for p in parents)]
        if any(n["fullscreen_mode"] == 2 for n in others) or any(n["fullscreen_mode"] for n, _ in walk(ws) if n in others):
            continue  # behind a fullscreen window: not laid out
        size = (node["window_rect"]["width"], node["window_rect"]["height"])
        if window.top.asked != size and window.top.asked != (0, 0):
            problems.append(Problem("configure", f"{node['name']} is {size[0]}x{size[1]} in the tree, was told {window.top.asked[0]}x{window.top.asked[1]}"))
        if output["name"] in reported and output["name"] in names:
            index = names.index(output["name"])
            scale = math.ceil(monitors.scales[index])
            told_scale = getattr(window.top, "buffer_scale", None)
            if told_scale is not None and told_scale != scale:
                problems.append(Problem("scale", f"{node['name']} on {output['name']} (scale {monitors.scales[index]}) was told scale {told_scale}"))
    return problems


# ----- running a case -----

class Result(i3diff.Result):
    pass


def perform(wm, step, monitors=None):
    """One step in ri3 or i3; output steps only in ri3 (i3 follows). Returns whether an output step worked."""
    action = step[0]
    if action not in OUTPUT_STEPS:
        if action in ("unmap", "remap") and step[1] in wm.windows:
            wm.windows[step[1]].unmapped = action == "unmap"
        i3diff.perform(wm, step)
        return None
    index = step[1]
    if action == "plug":
        worked = wm.plug(index).get("success")
    elif action == "unplug":
        worked = wm.unplug(index).get("success")
    elif action == "randr":
        worked = wm.randr(index, step[2])
    else:
        worked = all(r.get("success") for r in wm.power(index, step[2]))
    wm.settle()
    return worked


def follow(i3, ri3):
    """Puts i3's monitors where ri3 has its outputs."""
    names = dict(zip(ri3.output_names(), i3.output_names()))
    rects = {names[o["name"]]: compare.rect(o["rect"]) for o in ri3.ipc.ask(OUTPUTS) if o["active"] and o["name"] in names}
    i3.follow(rects)


def i3_apart(i3, ri3):
    """Why i3 goes another way from here after a change of the monitors, None if it does not."""
    places = collections.Counter((o["rect"]["x"], o["rect"]["y"]) for o in ri3.ipc.ask(OUTPUTS) if o["active"])
    if any(n > 1 for n in places.values()):
        return "i3 takes two monitors at the same place for clones and keeps one (i3/src/randr.c:942-990)"
    for output in i3.ipc.ask(TREE)["nodes"]:
        content = next((c for c in output["nodes"] if c["type"] == "con"), None)
        if not content or output["name"] == "__i3":
            continue
        if sum(ws["fullscreen_mode"] == 1 for ws in content["nodes"]) > 1:
            return "i3 has two workspaces marked visible on one output after a monitor went (move_content, i3/src/randr.c:878-895)"
        if any(not ws["nodes"] and not ws["floating_nodes"] and not ws["fullscreen_mode"] and not ws["focused"] for ws in content["nodes"]):
            return ("i3 keeps the empty workspace that was shown on the output that took the focused one of a monitor that "
                    "went: move_content's workspace_show hides it, but returns before closing it as the focus is there "
                    "already (i3/src/randr.c:893-894, workspace.c:441-462)")
    return None


def output_excuse(step, found, i3_before, i3_tree):
    """Why i3 ends a change of the monitors otherwise, None if it must not."""
    fields = {d.field for d in found}
    comes = step[0] == "plug" or (step[0] == "randr" and step[2].get("on"))
    urgent = [d for d in found if d.field == "urgent"]
    layout = [d for d in found if d.field in ("rect", "deco_rect", "window_rect")]
    if urgent and len(urgent) + len(layout) == len(found) and all(d.i3 is False and d.ri3 is True for d in urgent) and (
            not layout or compare.centered_on_nothing(i3_tree, layout)):
        return ("i3 shows the workspace that is left on the output a workspace moves from and focuses it for a moment, "
                "which ends the urgency of its window (workspace_move_to_output, i3/src/workspace.c:1115-1123)")
    if comes and fields <= {"focused", "focus"}:
        return ("i3 shows the new output's workspace and then the focused one again with workspace_show, which focuses "
                "what that one's focus stack has first, not what had the focus (init_ws_for_output, i3/src/randr.c:521-535)")
    fullscreen = any(n["fullscreen_mode"] == 1 and n["type"] in ("con", "floating_con") for n, _ in walk(i3_before))
    def floats(where):
        node, parents = compare.node_at(i3_tree, where)
        return node is not None and any(p["type"] == "floating_con" for p in [*parents, node])
    floating_only = all(floats(d.where) for d in found)
    if fields <= {"rect", "deco_rect", "window_rect"} and fullscreen and floating_only:
        return ("i3 moves floating windows from the rectangle a workspace or output content had when it was last laid "
                "out, which a fullscreen window keeps old (i3/src/randr.c:552, workspace.c:1129; render.c:347-353)")
    return None


def step_excuse(case, at, found, states):
    """Why i3 ends a step of windows or commands otherwise in a case with monitors that come and go."""
    what = case["steps"][at]
    command = what[1] if what[0] == "command" else ""
    back_and_forth = re.search(r"\bback_and_forth\b", command) or (
        re.search(r"\bworkspace (number )?\S", command) and "workspace_auto_back_and_forth yes" in case["config"])
    if back_and_forth and any(s[0] in OUTPUT_STEPS for s in case["steps"][:at]):
        return ("i3 showed the workspace of a monitor that came for a moment, which made it the previous one for "
                "back_and_forth (init_ws_for_output, i3/src/randr.c:521-535; workspace.c:476-480)")
    fields = {d.field for d in found}
    if (not case.get("x11") and re.search(r"\bmove (absolute )?position\b", command) and fields == {"reply"}
            and "out of bounds" in str(found[0].i3)):
        return ("a floating Wayland window that did not choose its size is half the workspace, an X11 one as large as it "
                "asked, so one reaches an output from where the other does not (floating_reposition, i3/src/floating.c:757)")
    if fields <= {"rect", "deco_rect", "window_rect"}:
        outputs = [o for o in states[1]["raw_outputs"][0] if o["active"]]
        width, height = sum(o["rect"]["width"] for o in outputs), sum(o["rect"]["height"] for o in outputs)
        # (The window itself has that size, its container a few pixels more for borders.)
        clamped = [d for d in found if (width <= d.ri3[2] <= width + 8 and d.ri3[2] < d.i3[2])
                   or (height <= d.ri3[3] <= height + 30 and d.ri3[3] < d.i3[3])]
        if clamped:
            return ("i3 limits a floating window to the outputs it has ever seen together, inactive ones and the root "
                    "window's included (total_outputs_dimensions, i3/src/floating.c:22-35, 209-232)")
    return None


def outputs_compared(reply, names):
    return sorted(o[:2] + o[3:] for o in compare.outputs([o for o in reply if o["active"]], names))


def differences(i3_state, ri3_state):
    i3_state = {**i3_state, "outputs": outputs_compared(*i3_state["raw_outputs"])}
    ri3_state = {**ri3_state, "outputs": outputs_compared(*ri3_state["raw_outputs"])}
    return i3diff.differences(i3_state, ri3_state)


def by_output(tree):
    """The simplified tree with its outputs in the order of their names: in which order they are in the tree is up to the
    order RandR or the backend has them in."""
    nodes = tree["nodes"]
    order = sorted(range(len(nodes)), key=lambda i: (nodes[i]["name"] != "__i3", nodes[i]["name"]))
    place = {old: new for new, old in enumerate(order)}
    return {**tree, "nodes": [nodes[i] for i in order], "focus": [place.get(f, f) for f in tree["focus"]]}


def look(wm, x11):
    state = i3diff.look(wm, x11)
    state["tree"] = by_output(state["tree"])
    names = wm.output_names()
    workspaces, _ = state["raw_workspaces"]
    state["raw_workspaces"] = (sorted(workspaces, key=lambda w: names.index(w["output"]) if w["output"] in names else -1), names)
    state["raw_outputs"] = (wm.ipc.ask(OUTPUTS), wm.output_names())
    # A monitor that comes or goes is an output event in both, but i3 sends one for each RandR event.
    state["events"] = [e for e in state["events"] if not e.startswith("output ")]
    return state


def run(case, verbose=False, steps_done=None, with_i3=True, checks=True):
    directory = new_directory("ri3-outputs-")
    compare.USED.clear()
    i3 = ri3 = None
    x11 = case.get("x11", False)
    step = -1
    try:
        restarts = any(s[0] == "restart" for s in case["steps"])
        ri3 = Ri3Monitors(f"{directory}/ri3", case, keeper=restarts)
        try:
            i3 = I3Monitors(f"{directory}/i3", case) if with_i3 else None
        except Died:
            i3 = None
        monitors = Monitors(case)
        comparing, before, ended = i3 is not None, {}, None
        log_start = 0
        for step, what in enumerate([None, *case["steps"]], -1):
            output_step = bool(what) and what[0] in OUTPUT_STEPS
            previous = comparing and look(i3, x11)
            replies = [None, None]
            if what:
                compare.POPUP = compare.config_value(case, step, "popup_during_fullscreen", "smart")
                if output_step:
                    worked = perform(ri3, what)
                    monitors.apply(what, worked)
                    if comparing and monitors.returned:
                        ended, comparing = monitors.returned, False
                    if comparing:
                        follow(i3, ri3)
                        ended = i3_apart(i3, ri3)
                        comparing = not ended
                else:
                    replies[1] = ri3.command(what[1]) if what[0] == "command" else perform(ri3, what)
                    if comparing:
                        replies[0] = i3.command(what[1]) if what[0] == "command" else perform(i3, what)
                    if what[0] == "command":
                        ri3.settle()
                        if comparing:
                            i3.settle()
            elif comparing and len(case["outputs"]) > 1:
                # Which workspace was the previous one at the start depends on how the outputs came up.
                for wm in (i3, ri3):
                    wm.command("focus output {out1}; focus output {out0}")
                    wm.settle()
            if not x11:
                for window in ri3.windows.values():
                    if not window.gone:
                        window.connection.roundtrip()
            if "panicked at" in ri3.log():
                raise Died("panic", wm="ri3")
            problems = check(ri3, monitors, before, output_step, log_start) if checks else []
            log_start = len(ri3.log())
            if steps_done is not None:
                steps_done.value += 1
            if verbose:
                tree = compare.simplify(ri3.ipc.ask(TREE), ri3.output_names(), x11)
                outputs = " ".join(f"{o['name']}:{compare.rect(o['rect'])}" for o in ri3.ipc.ask(OUTPUTS))
                print(f"{step:3} {json.dumps(what, ensure_ascii=False)}\n      ri3 {compare.picture(tree)}  [{outputs}]")
            if problems:
                return Result(step, problems, problems[0].field, ri3.log()[-3000:])
            if not comparing:
                if i3 is not None:
                    i3.stop()
                    i3 = None
                continue
            states = [look(wm, x11) for wm in (i3, ri3)]
            if output_step:
                # i3 shows the new output's workspace for a moment and then the one that had the focus again
                # (init_ws_for_output, i3/src/randr.c:521-535); after the step both are where they were.
                for state in states:
                    state["events"] = [e for e in state["events"] if not e.startswith("workspace focus")]
                # i3 closes the empty workspaces of a monitor that goes and moves the others without a word
                # (tree_close_internal and con_attach in move_content, i3/src/randr.c:874-881); ri3 says `empty` and
                # `move`, as for those commands.
                for kind in ("workspace empty", "workspace move"):
                    if not any(e.startswith(kind) for e in states[0]["events"]):
                        states[1]["events"] = [e for e in states[1]["events"] if not e.startswith(kind)]
                # i3 takes the workspaces that move in the order it made them, ri3 in the order of the tree.
                if sorted(states[0]["events"]) == sorted(states[1]["events"]):
                    states[1]["events"] = states[0]["events"]
            found = compare.replies(*replies) if replies[0] is not None or replies[1] is not None else []
            found += differences(*states)
            if found and {d.field for d in found} <= {"rect", "deco_rect", "window_rect", "workspaces", "events"}:
                again = i3diff.laid_out_again((i3, ri3), states, x11)
                if again:
                    found, states = [], again
            if verbose and compare.picture(states[0]["tree"]) != compare.picture(states[1]["tree"]):
                print(f"      i3  {compare.picture(states[0]['tree'])}")
            if found:
                if output_step:
                    excuse = output_excuse(what, found, previous["tree"], states[0]["tree"])
                else:
                    excuse = compare.excuse(what, case, found, states[0]["tree"], states[1]["tree"], at=step,
                                            i3_before=previous and previous["tree"]) or step_excuse(case, step, found, states)
                if excuse:
                    ended, comparing = excuse, False
                    continue
                return Result(step, found, "i3: " + i3diff.signature(found))
        return Result(excuse=ended)
    except Died as err:
        culprit = err.wm or ("ri3" if ri3 and ri3.process.poll() is not None else "i3")
        log = open(f"{directory}/{culprit}/log", errors="replace").read() if os.path.exists(f"{directory}/{culprit}/log") else ""
        if culprit == "i3":
            return Result(step, [], None, excuse=f"i3 ended: {err}")
        panic = next((line for line in log.splitlines() if "panicked at" in line), str(err))
        return Result(step, [Problem("died", panic)], "died " + panic[-60:], log[-3000:])
    finally:
        for wm in (i3, ri3):
            if wm:
                wm.stop()
        if not os.environ.get("RI3_FUZZ_KEEP"):
            remove_directory(directory)
        else:
            print(f"kept {directory}")


def shrink(case, wanted, seconds=60, with_i3=True):
    """The shortest case that still fails in the same way."""
    end = time.monotonic() + seconds

    def fails(candidate):
        return time.monotonic() < end and run(candidate, with_i3=with_i3).signature == wanted

    def without(items, build):
        size = max(len(items) // 2, 1)
        while True:
            at = 0
            while at < len(items):
                fewer = items[:at] + items[at + size:]
                if fails(build(fewer)):
                    items = fewer
                else:
                    at += size
            if size == 1:
                return items
            size = max(size // 2, 1)

    result = run(case, with_i3=with_i3)
    if result.signature != wanted:
        return case, None
    case = {**case, "steps": case["steps"][: result.step + 1]}
    case["steps"] = without(case["steps"], lambda steps: {**case, "steps": steps})
    keep = 6 if case["config"][3:4] == ['mode "resize" {'] else 3
    header, config = case["config"][:keep], case["config"][keep:]
    case["config"] = header + without(config, lambda config: {**case, "config": header + config})
    return case, run(case, with_i3=with_i3)


def describe(case, result):
    print(f"monitors {case['monitors']}, {len(case['outputs'])} at the start{' x11' if case.get('x11') else ''} seed {case.get('seed')}")
    for line in case["config"]:
        print(f"    {line}")
    for step in case["steps"]:
        print(f"    {json.dumps(step, ensure_ascii=False)}")
    if result:
        for problem in list(result.found)[:8]:
            print(f"  ! {problem}")


def worker(options, seeds, results, steps_done, end):
    while time.time() < end:
        with seeds.get_lock():
            seed = seeds.value
            seeds.value += 1
        if options.cases and seed >= options.seed + options.cases:
            return
        try:
            case = case_for(seed, options)
            results.put((seed, case, run(case, steps_done=steps_done, with_i3=not options.no_i3)))
        except Exception:
            results.put((seed, None, traceback.format_exc()))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--cases", type=int, default=0, help="stop after this many")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--steps", type=int, default=40)
    parser.add_argument("--x11", type=float, default=0.3, help="share of the cases with X11 windows in ri3 too")
    parser.add_argument("--restarts", type=float, default=0.1, help="share of the cases with restarts")
    parser.add_argument("--no-i3", action="store_true", help="only check ri3, without comparing with i3")
    parser.add_argument("--no-check", action="store_true", help="only compare with i3 (to see whether i3 ends so too)")
    parser.add_argument("--shrink", type=float, default=30, help="seconds to spend on making each kind of problem short")
    parser.add_argument("--kinds", type=int, default=12)
    parser.add_argument("--out", default="/src/target/fuzz/outputs")
    parser.add_argument("--replay", nargs="+")
    parser.add_argument("--show", type=int)
    options = parser.parse_args()
    if options.replay or options.show is not None:
        failed = 0
        for path in options.replay or [None]:
            case = json.load(open(path)) if path else case_for(options.show, options)
            if path and len(options.replay) > 1:
                print(f"=== {path}")
            if options.show is not None:
                os.makedirs(options.out, exist_ok=True)
                json.dump(case, open(f"{options.out}/seed-{options.show}.json", "w"), indent=1, ensure_ascii=False)
                describe(case, None)
            result = run(case, verbose=True, with_i3=not options.no_i3, checks=not options.no_check)
            for problem in result.found:
                print(f"  ! {problem}")
            if result.excuse:
                print(f"compared with i3 until: {result.excuse}")
            print(result.log or ("all good" if result.signature is None else ""))
            failed += result.signature is not None
        return 1 if failed else 0

    os.makedirs(options.out, exist_ok=True)
    context = multiprocessing.get_context("fork")
    seeds, steps_done, results = context.Value("l", options.seed), context.Value("l", 0), context.Queue()
    end = time.time() + options.seconds
    workers = [context.Process(target=worker, args=(options, seeds, results, steps_done, end)) for _ in range(options.jobs)]
    for w in workers:
        w.start()
    kinds, ended, good, broken = collections.defaultdict(list), collections.Counter(), 0, []
    while any(w.is_alive() for w in workers) or not results.empty():
        try:
            seed, case, result = results.get(timeout=0.2)
        except Exception:
            continue
        if case is None:
            broken.append((seed, result))
            continue
        if result.signature is None:
            good += 1
            if result.excuse:
                ended[result.excuse] += 1
        else:
            kinds[result.signature].append((case, result))
    bad = sum(map(len, kinds.values()))
    print(f"{good + bad} cases, {steps_done.value} steps, seeds from {options.seed}: {good} good, {bad} not")
    for reason, count in ended.most_common():
        print(f"  compared with i3 until, {count} times: {reason}")
    for seed, text in broken:
        print(f"the test itself failed with seed {seed}: {text}")
    found = sorted(kinds.items(), key=lambda k: -len(k[1]))[: options.kinds]
    shortest = [min(cases, key=lambda f: f[1].step) for _, cases in found]
    with context.Pool(options.jobs) as pool:
        shrunk = pool.starmap(shrink, [(case, kind, options.shrink, not options.no_i3) for (kind, _), (case, _) in zip(found, shortest)], chunksize=1)
    for (kind, cases), (_, first), (case, result) in zip(found, shortest, shrunk):
        print(f"\n=== {kind}: {len(cases)} times, e.g. seeds {[c['seed'] for c, _ in cases[:6]]}")
        if result is None:
            print("(not again with the same seed)")
        describe(case, result or first)
        path = f"{options.out}/{''.join(c if c.isalnum() else '-' for c in kind)[:40]}.json"
        json.dump(case, open(path, "w"), indent=1, ensure_ascii=False)
        print(f"    outputs.py --replay {path}")
    return 1 if kinds or broken else 0


if __name__ == "__main__":
    sys.exit(main())
