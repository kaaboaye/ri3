#!/usr/bin/env python3
"""Runs random sequences of commands and windows in the real i3 and in ri3, and shows the shortest one that ends differently.

    i3diff.py --seconds 60 [--seed 1] [--jobs 4] [--steps 40] [--x11 0.3] [--restarts 0.2]    look for differences
    i3diff.py --replay case.json …                                                        cases step by step
    i3diff.py --replay tests/fuzz/cases/*.json                                              what was found and fixed
    i3diff.py --show 133 [--x11 …]                                                       the case of one seed, step by step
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
        fixed = compare.mismatched_urgent_workspaces(i3["tree"])
        not_laid_out = compare.workspaces_not_laid_out(i3["tree"])
        i3_ws = compare.workspaces(*i3["raw_workspaces"], fixed, not_laid_out)
        ri3_ws = compare.workspaces(*ri3["raw_workspaces"], None, not_laid_out)
        if i3_ws == ri3_ws and compare.workspaces(*i3["raw_workspaces"], fixed) != compare.workspaces(*ri3["raw_workspaces"]):
            compare.USED["workspaces: the rectangle of one with a fullscreen window is not compared"] += 1
        if i3_ws == ri3_ws and compare.workspaces(*i3["raw_workspaces"], None, not_laid_out) != ri3_ws:
            compare.USED["i3's urgent flag of a workspace disagrees with its windows (i3/src/con.c:1348, 1483)"] += 1
        if i3_ws != ri3_ws:
            found.append(compare.Difference("workspaces", "workspaces", i3_ws, ri3_ws))
    for key in ("outputs", "marks", "mode"):
        if i3[key] != ri3[key] and not found:
            found.append(compare.Difference(key, key, i3[key], ri3[key]))
    return found + (compare.events(i3["events"], ri3["events"], compare.focus_is_covered(i3["tree"]), compare.any_window_focused(i3["tree"])) if not found else [])


# A command that lays out the tree in i3 and changes nothing: criteria that match no window (cmd_border sets
# needs_tree_render all the same, i3/src/commands.c:696-724).
LAY_OUT = '[con_mark="^i3diff layout$"] border none'


def laid_out_again(wms, states, x11, observe=look, compare_states=differences):
    """Some commands of i3 forget to lay out the tree: `workspace` and `workspace number` for the one it is on end global
    fullscreen and return (i3/src/commands.c:863, 879-881, 916-921), `resize` returns when a later window cannot be
    resized after it resized the ones before (commands.c:552-580). What i3 shows changes only with the next command that
    lays out. When i3 and ri3 differ only in where things are, both lay
    out once more. Returns the new states if they agree then, else None."""
    again = []
    for wm, state in zip(wms, states):
        wm.command(LAY_OUT)
        wm.settle()
        new = observe(wm, x11)
        new["events"] = state["events"] + new["events"]
        again.append(new)
    return None if compare_states(*again) else again

class Result:
    """Where a case went apart: after which step, and how."""

    def __init__(self, step=None, found=(), signature=None, log="", excuse=None):
        self.step, self.found, self.signature, self.log, self.excuse = step, found, signature, log, excuse
        self.used = dict(compare.USED)


def signature(found):
    first = found[0]
    if first.field == "reply":
        return "reply"
    return first.field


def run(case, verbose=False, steps_done=None):
    """Runs a case in both. Returns a Result whose signature is None if they agreed to the end."""
    directory = new_directory()
    compare.USED.clear()
    i3 = ri3 = None
    try:
        # i3 leaves nothing behind: one that fails here is a bug of the test.
        i3 = I3(f"{directory}/i3", case["config"], case["outputs"], like_wayland=not case.get("x11"))
        step = -1
        try:
            restarts = any(s[0] == "restart" for s in case["steps"])
            ri3 = Ri3(f"{directory}/ri3", case["config"], case["outputs"], x11=case.get("x11", False), keeper=restarts)
            states = [None, None]
            withdrawn = {}
            for step, what in enumerate([None, *case["steps"]], -1):
                before = states[0]
                if what and what[0] == "unmap" and case.get("x11"):
                    name = compare.title_of(case, step, what[1])
                    withdrawn[what[1]] = compare.hidden_fullscreen_rects(name, *(s["tree"] for s in states))
                compare.POPUP = compare.config_value(case, step, "popup_during_fullscreen", "smart")
                replies = [perform(wm, what) if what else None for wm in (i3, ri3)]
                if what is None and len(case["outputs"]) > 1:
                    # Which workspace was the previous one at the start depends on how the outputs came up.
                    compared = [look(wm, case.get("x11", False)) for wm in (i3, ri3)]
                    found = compare.trees(*(c["tree"] for c in compared))
                    if found and compare.assigned_to_a_later_output(case):
                        return Result(step, [], None, excuse=compare.FAKE_OUTPUTS_ONE_BY_ONE)
                    if found:
                        return Result(step, found, signature(found))
                    for wm in (i3, ri3):
                        wm.command("focus output {out1}; focus output {out0}")
                found = compare.replies(*replies) if replies[0] is not None or replies[1] is not None else []
                states = [look(wm, case.get("x11", False)) for wm in (i3, ri3)]
                found += differences(*states)
                if what and what[0] == "remap" and (rects := withdrawn.pop(what[1], None)):
                    if len(found) == 1 and found[0].field == "geometry" and (found[0].i3, found[0].ri3) == rects:
                        return Result(step, [], None, excuse=compare.HIDDEN_REMAP)
                if found and {d.field for d in found} <= {"rect", "deco_rect", "window_rect", "workspaces", "events"}:
                    again = laid_out_again((i3, ri3), states, case.get("x11", False))
                    if again:
                        compare.USED["i3 had not laid out the tree after the step yet (i3/src/commands.c:879-881, 916-921, 571, 578)"] += 1
                        found, states = [], again
                if verbose:
                    print(f"{step:3} {json.dumps(what, ensure_ascii=False)}\n      i3  {compare.picture(states[0]['tree'])}")
                    if compare.picture(states[0]["tree"]) != compare.picture(states[1]["tree"]):
                        print(f"      ri3 {compare.picture(states[1]['tree'])}")
                if steps_done is not None:
                    steps_done.value += 1
                hidden = not found and compare.latent(states[0]["tree"], states[1]["tree"], what, before and before["tree"])
                if hidden:
                    return Result(step, [], None, excuse=hidden)
                if found:
                    excuse = compare.excuse(what, case, found, states[0]["tree"], states[1]["tree"], at=step,
                                            i3_before=before and before["tree"])
                    return Result(step, found, None, excuse=excuse) if excuse else Result(step, found, signature(found))
                if "panicked at" in ri3.log():
                    raise Died("panic")
        except Died as err:
            culprit = err.wm or ("i3" if i3.process.poll() is not None else "ri3")
            # i3's handler for a failed assertion keeps the process (it waits to offer a restart), so only its log
            # tells.
            if "Assertion `" in open(f"{directory}/i3/log", errors="replace").read():
                culprit = "i3"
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
    # The mode block stays whole: a `}` alone is an error, and i3 shows i3-nagbar in a dock for it.
    if case["config"][keep : keep + 1] == ['mode "resize" {']:
        keep = case["config"].index("}", keep) + 1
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
    parser.add_argument("--replay", nargs="+")
    parser.add_argument("--show", type=int, help="run the case of this seed step by step")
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
            result = run(case, verbose=True)
            for difference in result.found:
                print(f"  ! {difference}")
            if result.excuse:
                print(f"excused: {result.excuse}")
            print(result.log or ("they agree" if result.signature is None else ""))
            failed += result.signature is not None
        return 1 if failed else 0

    os.makedirs(options.out, exist_ok=True)
    context = multiprocessing.get_context("fork")
    seeds, steps_done, results = context.Value("l", options.seed), context.Value("l", 0), context.Queue()
    end = time.time() + options.seconds
    workers = [context.Process(target=worker, args=(options, seeds, results, steps_done, end)) for _ in range(options.jobs)]
    for w in workers:
        w.start()
    kinds, excused, good, broken = collections.defaultdict(list), collections.Counter(), 0, []
    used, used_seeds = collections.Counter(), collections.defaultdict(list)
    while any(w.is_alive() for w in workers) or not results.empty():
        try:
            seed, case, result = results.get(timeout=0.2)
        except Exception:
            continue
        if case is None:
            broken.append((seed, result))
            continue
        for reason in result.used:
            used[reason] += 1
            used_seeds[reason].append(seed)
        if result.excuse:
            excused[result.excuse] += 1
            used_seeds[result.excuse].append(seed)
        elif result.signature is None:
            good += 1
        else:
            kinds[result.signature].append((case, result))
    different = sum(map(len, kinds.values()))
    print(f"{good + different + excused.total()} cases, {steps_done.value} steps, seeds from {options.seed}: {good} the same to the end, "
          f"{excused.total()} until an intended difference, {different} not")
    for reason, count in excused.most_common():
        print(f"  {count} times (seeds {sorted(used_seeds[reason])[:8]}): {reason}")
    if used:
        print("allowed differences within a tree, by cases that needed them:")
        for reason, count in used.most_common():
            print(f"  {count} cases (seeds {sorted(used_seeds[reason])[:8]}): {reason}")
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
