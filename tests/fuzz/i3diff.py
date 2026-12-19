#!/usr/bin/env python3
"""Runs random sequences of commands and windows in the real i3 and in ri3, and shows the shortest one that ends differently.

    i3diff.py --seconds 60 [--seed 1] [--jobs 4] [--steps 40] [--x11 0.3] [--restarts 0.2]    look for differences
    i3diff.py --replay case.json [--keep]                                                 one case, step by step
"""
import argparse
import collections
import json
import multiprocessing
import os
import random
import sys
import time
import traceback

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import compare  # noqa: E402
from generate import Generator  # noqa: E402
from wm import I3, MARKS, MODE, OUTPUTS, TREE, WORKSPACES, Died, Ri3, new_directory, remove_directory  # noqa: E402


def perform(wm, step):
    """Does one step and returns the reply to a command."""
    action, *args = step
    reply = None
    if action == "open":
        wm.open(args[0])
    elif action == "command":
        reply = wm.command(args[0])
    elif action == "reload":
        wm.write_config(args[0])
        reply = wm.command("reload")
    elif action == "restart":
        wm.restart()
    elif action == "close":
        wm.on_window(args[0], "destroy")
    else:
        wm.on_window(args[0], action, *args[1:])
    wm.settle()
    return reply


def look(wm, x11):
    names = wm.output_names()
    tree = compare.simplify(wm.ipc.ask(TREE), names, x11)
    state = {"tree": tree, "raw_workspaces": (wm.ipc.ask(WORKSPACES), names)}
    state["outputs"] = compare.outputs(wm.ipc.ask(OUTPUTS), names)
    state["marks"] = sorted(wm.ipc.ask(MARKS))
    state["mode"] = wm.ipc.ask(MODE).get("name")
    state["events"] = [compare.event_line(kind, event, names) for kind, event in wm.take_events()]
    return state


def differences(i3, ri3):
    found = compare.trees(i3["tree"], ri3["tree"])
    if not found:
        stale_fs = compare.stale_fs_rect_workspaces(i3["tree"])
        i3_ws = compare.workspaces(*i3["raw_workspaces"], compare.mismatched_urgent_workspaces(i3["tree"]), stale_fs)
        ri3_ws = compare.workspaces(*ri3["raw_workspaces"], None, stale_fs)
        if i3_ws != ri3_ws:
            found.append(compare.Difference("workspaces", "workspaces", i3_ws, ri3_ws))
    for key in ("outputs", "marks", "mode"):
        if i3[key] != ri3[key] and not found:
            found.append(compare.Difference(key, key, i3[key], ri3[key]))
    return found + (compare.events(i3["events"], ri3["events"], compare.focus_is_covered(i3["tree"]), compare.any_window_focused(i3["tree"])) if not found else [])


class Result:
    """Where a case went apart: after which step, and how."""

    def __init__(self, step=None, found=(), signature=None, log="", excuse=None):
        self.step, self.found, self.signature, self.log, self.excuse = step, found, signature, log, excuse


def signature(found):
    first = found[0]
    if first.field == "reply":
        return "reply"
    return first.field


def run(case, verbose=False, steps_done=None):
    """Runs a case in both. Returns a Result whose signature is None if they agreed to the end."""
    directory = new_directory()
    i3 = ri3 = None
    try:
        # i3 leaves nothing behind: one that fails here is a bug of the test.
        i3 = I3(f"{directory}/i3", case["config"], case["outputs"], like_wayland=not case.get("x11"))
        step = -1
        try:
            restarts = any(s[0] == "restart" for s in case["steps"])
            ri3 = Ri3(f"{directory}/ri3", case["config"], case["outputs"], x11=case.get("x11", False), keeper=restarts)
            for step, what in enumerate([None, *case["steps"]], -1):
                replies = [perform(wm, what) if what else None for wm in (i3, ri3)]
                if what is None and len(case["outputs"]) > 1:
                    # Which workspace was the previous one at the start depends on how the outputs came up.
                    compared = [look(wm, case.get("x11", False)) for wm in (i3, ri3)]
                    found = compare.trees(*(c["tree"] for c in compared))
                    if found:
                        return Result(step, found, signature(found))
                    for wm in (i3, ri3):
                        wm.command("focus output {out1}; focus output {out0}")
                found = compare.replies(*replies) if replies[0] is not None or replies[1] is not None else []
                states = [look(wm, case.get("x11", False)) for wm in (i3, ri3)]
                found += differences(*states)
                if verbose:
                    print(f"{step:3} {json.dumps(what, ensure_ascii=False)}\n      i3  {compare.picture(states[0]['tree'])}")
                    if compare.picture(states[0]["tree"]) != compare.picture(states[1]["tree"]):
                        print(f"      ri3 {compare.picture(states[1]['tree'])}")
                if steps_done is not None:
                    steps_done.value += 1
                if found:
                    excuse = compare.excuse(what, case, found, states[0]["tree"], states[1]["tree"])
                    return Result(step, found, None, excuse=excuse) if excuse else Result(step, found, signature(found))
                if "panicked at" in ri3.log():
                    raise Died("panic")
        except Died as err:
            culprit = err.wm or ("i3" if i3.process.poll() is not None else "ri3")
            log = open(f"{directory}/{culprit}/log", errors="replace").read()
            if culprit == "i3":
                assertion = next((line.strip() for line in log.splitlines() if "Assertion `" in line), None)
                if assertion:
                    return Result(step, [compare.Difference("i3", "i3 died", assertion, "")], None, excuse=f"upstream i3 crashed: {assertion}")
                return Result(step, [compare.Difference("i3", "i3 died", str(err), "")], "i3 died", log[-1500:])
            panic = next((line + " " + next(iter(log.splitlines()[i + 1 :]), "") for i, line in enumerate(log.splitlines()) if "panicked at" in line), str(err))
            return Result(step, [compare.Difference("ri3", "died", "", panic)], "died " + panic[-60:], log[-3000:])
        return Result()
    finally:
        for wm in (i3, ri3):
            if wm:
                wm.stop()
        if not os.environ.get("RI3_FUZZ_KEEP"):
            remove_directory(directory)


def shrink(case, wanted, seconds=60):
    """The shortest case that still goes apart in the same way."""
    end = time.monotonic() + seconds

    def fails(candidate):
        return time.monotonic() < end and run(candidate).signature == wanted

    def without(items, build):
        """Takes out as many items as possible, large pieces first."""
        size = max(len(items) // 2, 1)
        while True:
            at = 0
            while at < len(items):
                fewer = items[:at] + items[at + size :]
                if fails(build(fewer)):
                    items = fewer
                else:
                    at += size
            if size == 1:
                return items
            size = max(size // 2, 1)

    result = run(case)
    if result.signature != wanted:
        return case, None
    case = {**case, "steps": case["steps"][: result.step + 1]}
    case["steps"] = without(case["steps"], lambda steps: {**case, "steps": steps})
    # The font and fuzzer-invariant settings stay: without them, i3 uses a different font height,
    # keeps urgency hints for 500ms, or focuses by pointer position.
    keep = sum(
        1 for line in case["config"][:3]
        if line.startswith(("font ", "force_display_urgency_hint ", "focus_follows_mouse "))
    )
    header, config = case["config"][:keep], case["config"][keep:]
    case["config"] = header + without(config, lambda config: {**case, "config": header + config})
    if len(case["outputs"]) > 1 and fails({**case, "outputs": case["outputs"][:1]}):
        case["outputs"] = case["outputs"][:1]
    for i, step in enumerate(case["steps"]):
        def replaced(new, i=i):
            return {**case, "steps": case["steps"][:i] + [new] + case["steps"][i + 1 :]}
        if step[0] == "open":
            for key in [k for k in step[1] if k not in ("name", "class", "size")]:
                fewer = ["open", {k: v for k, v in case["steps"][i][1].items() if k != key}]
                if fails(replaced(fewer)):
                    case = replaced(fewer)
        elif step[0] == "command" and (";" in step[1] or "," in step[1]):
            for part in [p.strip() for p in step[1].replace(",", ";").split(";") if p.strip()]:
                if fails(replaced(["command", part])):
                    case = replaced(["command", part])
                    break
    return case, run(case)


def case_for(seed, options):
    r = random.Random(seed)
    x11 = r.random() < options.x11
    case = Generator(r, x11=x11, restarts=r.random() < options.restarts).case(options.steps)
    return {"seed": seed, "x11": x11, **case}


def describe(case, result):
    print(f"outputs {case['outputs']}{' x11' if case.get('x11') else ''} seed {case.get('seed')}")
    for line in case["config"]:
        print(f"    {line}")
    for step in case["steps"]:
        print(f"    {json.dumps(step, ensure_ascii=False)}")
    if result:
        for difference in list(result.found)[:8]:
            print(f"  ! {difference}")
        if result.log:
            print("   log: " + result.log.replace("\n", "\n        "))


def worker(options, seeds, results, steps_done, end):
    while time.time() < end:
        with seeds.get_lock():
            seed = seeds.value
            seeds.value += 1
        if options.cases and seed >= options.seed + options.cases:
            return
        try:
            case = case_for(seed, options)
            results.put((seed, case, run(case, steps_done=steps_done)))
        except Exception:
            results.put((seed, None, traceback.format_exc()))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seconds", type=float, default=60)
    parser.add_argument("--cases", type=int, default=0, help="stop after this many")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--steps", type=int, default=40)
    parser.add_argument("--x11", type=float, default=0.6, help="share of the cases with X11 windows in ri3 too")
    parser.add_argument("--restarts", type=float, default=0.1, help="share of the cases with restarts")
    parser.add_argument("--shrink", type=float, default=15, help="seconds to spend on making each kind of difference short")
    parser.add_argument("--kinds", type=int, default=12, help="how many kinds of differences to show")
    parser.add_argument("--out", default="/src/target/fuzz")
    parser.add_argument("--replay")
    options = parser.parse_args()
    if options.replay:
        case = json.load(open(options.replay))
        result = run(case, verbose=True)
        for difference in result.found:
            print(f"  ! {difference}")
        print(result.log or ("they agree" if result.signature is None else ""))
        return 0 if result.signature is None else 1

    os.makedirs(options.out, exist_ok=True)
    context = multiprocessing.get_context("fork")
    seeds, steps_done, results = context.Value("l", options.seed), context.Value("l", 0), context.Queue()
    end = time.time() + options.seconds
    workers = [context.Process(target=worker, args=(options, seeds, results, steps_done, end)) for _ in range(options.jobs)]
    for w in workers:
        w.start()
    kinds, excused, good, broken = collections.defaultdict(list), collections.Counter(), 0, []
    while any(w.is_alive() for w in workers) or not results.empty():
        try:
            seed, case, result = results.get(timeout=0.2)
        except Exception:
            continue
        if case is None:
            broken.append((seed, result))
        elif result.excuse:
            excused[result.excuse] += 1
        elif result.signature is None:
            good += 1
        else:
            kinds[result.signature].append((case, result))
    different = sum(map(len, kinds.values()))
    print(f"{good + different + excused.total()} cases, {steps_done.value} steps, seeds from {options.seed}: {good} the same to the end, "
          f"{excused.total()} until an intended difference, {different} not")
    for reason, count in excused.most_common():
        print(f"  {count} times: {reason}")
    for seed, text in broken:
        print(f"the test itself failed with seed {seed}: {text}")
    found = sorted(kinds.items(), key=lambda k: -len(k[1]))[: options.kinds]
    shortest = [min(cases, key=lambda f: f[1].step) for _, cases in found]
    with context.Pool(options.jobs) as pool:
        shrunk = pool.starmap(shrink, [(case, kind, options.shrink) for (kind, _), (case, _) in zip(found, shortest)], chunksize=1)
    for (kind, cases), (_, first), (case, result) in zip(found, shortest, shrunk):
        print(f"\n=== {kind}: {len(cases)} times, e.g. seeds {[c['seed'] for c, _ in cases[:6]]}")
        if result is None:
            print("(not again with the same seed)")
        describe(case, result or first)
        path = f"{options.out}/{''.join(c if c.isalnum() else '-' for c in kind)[:40]}.json"
        json.dump(case, open(path, "w"), indent=1, ensure_ascii=False)
        print(f"    i3diff.py --replay {path}")
    return 1 if kinds or broken else 0


if __name__ == "__main__":
    sys.exit(main())
