#!/usr/bin/env python3
"""Whether ri3 got slower or does more work: a latency.py run against a baseline file, against i3 in the same run, and
against budgets of what an operation has to cost. See README.md.

    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10 --check tests/perf/baseline.json
    tests/perf/baseline.py write tests/perf/baseline.json RUN.json...   a baseline from runs saved with --json
    tests/perf/baseline.py check tests/perf/baseline.json RUN.json...   runs saved before, each against it
"""
import argparse
import json
import statistics
import sys

# What is compared, and how much more is still not a regression: a share of the baseline plus an amount. A metric
# regressed only if it is over its limit against the baseline and also against the baseline scaled by how i3 did in
# the same run (when i3 ran): a busy machine slows both down, a change in ri3 only ri3.
LIMITS = {
    "first": (0.35, 2.0),                 # ms until the picture first changes
    "final": (0.35, 2.0),                 # ms until the picture is finished
    "wm.cpu_ms": (0.3, 0.5),              # CPU time of ri3 with ri3-session (and Xwayland)
    "wm.instructions": (0.2, 1e6),        # what it executed (xfce4-terminal redraws more or less from run to run)
    "wm.wakeups": (0.5, 10),
    "clients.instructions": (0.3, 5e6),   # what the programs do because of ri3 (configures, frame callbacks, buffers)
    "wm.allocs": (0.2, 100),
}
# Operations whose windows draw their new state just about within the focus wait (`RI3_FOCUS_WAIT_MS`), so that ri3
# shows it in one frame or, where they miss the wait, in two: xfce4-terminal with a change of tab or workspace (14 or
# 24 M; on a busy machine mostly the second). On top of the limits above, what the second frame may take: the whole
# screen composited anew (OVER, 8.9 M) with its titlebars, its CPU time, and the finished picture a refresh later.
TWO_FRAMES = {
    "xfce4/switch tab": {"wm.instructions": 10e6, "wm.cpu_ms": 2.0, "final": 17.0},
    "xfce4/switch workspace": {"wm.instructions": 10e6, "wm.cpu_ms": 2.0, "final": 17.0},
}
# Doing nothing, per second. Now and then ri3 unmaps a client's memory pool while it counts (1 ms).
IDLE_LIMITS = {"wm.cpu_ms": (0.5, 1.0), "wm.instructions": (0.5, 10e6), "wm.wakeups": (0.5, 3)}
WHO = "ri3"

# What an operation has to cost at most, whatever i3 does: limits of the window manager's work (with its display
# server) from what the operation needs, with `fast` (foot next to foot, 1920x1080, drawn by the processor):
#   - the area to composite anew: windows whose content or place changed, even where their pixels look alike (the
#     terminals show the same text). An opaque window is copied: pixman's SRC takes 0.8 instructions a pixel on the
#     performance cores (OVER takes 4.3 for an opaque source, 11 for a translucent one; tests/perf/README.md);
#   - a titlebar drawn anew: 0.3 M (pango and cairo); the command over IPC with its new layout: 0.3 M; each window
#     told something (a configure, its answer, a frame callback): 0.1 M;
#   - wakeups: the command, about four for each window told something (ri3-session passes everything on), a frame.
# Then about half as much again. A focus change between two terminals: two titlebars (0.6 M), two windows drawing their
# cursor (0.2 M), the command (0.3 M) and compositing those 40 thousand pixels: 1.1 M, budget 2 M and 16 wakeups.
# Doing nothing: nothing (i3 and Xvfb do not wake up at all). A budget the baseline kept is checked;
# `baseline.py budgets RUN.json` lists the others, which are what is still to do.
BUDGETS = {
    # No idle timer. Allow up to three late switches from client startup in ten seconds.
    "fast/idle": {"wm.wakeups": 0.3, "wm.cpu_ms": 0.05},
    "xfce4/idle": {"wm.wakeups": 0.3, "wm.cpu_ms": 0.05},
    "fast/focus": {"wm.instructions": 2.0e6, "wm.wakeups": 16},
    # Both windows in each other's place, 2.07 M pixels (1.7 M), two titlebars, the command: 2.6 M; no client draws.
    "fast/swap": {"wm.instructions": 4.0e6, "wm.wakeups": 8},
    # The whole monitor anew (1.7 M), one titlebar, the command, three windows that lose or get focus or show: 2.6 M.
    "fast/switch workspace": {"wm.instructions": 4.0e6, "wm.wakeups": 24},
    # The other window under the tab bar (1.7 M), the tab bar with two titles, the command, two windows: 2.8 M.
    "fast/switch tab": {"wm.instructions": 4.0e6, "wm.wakeups": 24},
    # Both windows at their new sizes (1.7 M), two titlebars, the command, two configures with their answers: 2.8 M.
    "fast/resize": {"wm.instructions": 4.0e6, "wm.wakeups": 24},
}


def typical(values):
    """The mean of the middle 80 %: steadier than a median where an operation has two kinds of rounds (to workspace 2
    and back to 1 are both "switch workspace"), and a hiccup does not count."""
    values = sorted(v for v in values if v is not None)
    cut = len(values) // 10
    values = values[cut:len(values) - cut]
    return statistics.mean(values) if values else None


def round4(value):
    return None if value is None else float(f"{value:.4g}")


# Times only count from rounds in which other programs took no more than this share of the desktop's processors
# (`foreign`): on a machine busy with other work they say nothing about ri3. Agents' builds and tests take about 4 %
# in the background, a load of 59 on 20 processors half. Without enough such rounds the times of an operation are not
# compared.
FOREIGN = 0.1
QUIET_ROUNDS = 4


def foreign(r):
    return r.get("foreign", 0)


def summarize(results):
    """{"clients/operation": {desktop: {metric: typical value}}}, and {"clients/idle": ...} per second."""
    found, quiet = {}, {}
    for r in results:
        if r.get("operation") not in (None, "memory", "idle") and foreign(r) <= FOREIGN:
            key = (r["clients"], r["operation"], r["desktop"])
            quiet[key] = quiet.get(key, 0) + 1
    for r in results:
        if r.get("operation") in (None, "memory"):
            continue
        key = f"{r['clients']}/{r['operation']}"
        metrics = found.setdefault(key, {}).setdefault(r["desktop"], {})
        if r.get("times"):
            if foreign(r) <= FOREIGN and quiet.get((r["clients"], r["operation"], r["desktop"]), 0) >= QUIET_ROUNDS:
                metrics.setdefault("first", []).append(r["times"][0])
                metrics.setdefault("final", []).append(r["times"][1])
        elif "times" in r:
            metrics.setdefault("nothing", []).append(1)
        for group, values in (r.get("work") or {}).items():
            for name, value in values.items():
                metrics.setdefault(f"{group}.{name}", []).append(value)
        if r.get("pixels") is not None:
            metrics.setdefault("pixels", []).append(r["pixels"])
    return {key: {desktop: {m: round4(typical(v)) for m, v in metrics.items()} for desktop, metrics in desktops.items()}
            for key, desktops in found.items()}


def compare(now, baseline, who=WHO):
    """Regressions of `who` in the summary `now` against the summary `baseline`: [text]."""
    problems = []
    for key, desktops in baseline.items():
        base, current = desktops.get(who), now.get(key, {}).get(who)
        if not base or not current:
            continue
        i3_base, i3_now = desktops.get("i3", {}), now.get(key, {}).get("i3", {})
        limits = IDLE_LIMITS if key.endswith("/idle") else LIMITS
        for metric, (share, amount) in limits.items():
            if base.get(metric) is None or current.get(metric) is None:
                continue
            amount += TWO_FRAMES.get(key, {}).get(metric, 0)
            limit = base[metric] * (1 + share) + amount
            if current[metric] <= limit:
                continue
            if i3_base.get(metric) and i3_now.get(metric) is not None:
                scaled = base[metric] * i3_now[metric] / i3_base[metric] * (1 + share) + amount
                if current[metric] <= scaled:
                    continue
                limit = max(limit, scaled)
                context = f", i3 {show(metric, i3_base[metric])} → {show(metric, i3_now[metric])}"
            else:
                context = ""
            problems.append(f"{key}: {metric} {show(metric, current[metric])}, limit {show(metric, limit)} "
                            f"(baseline {show(metric, base[metric])}{context})")
    return problems


def budgets(now, budget=BUDGETS):
    """[(key, desktop, metric, value, budget)] where work is over budget."""
    over = []
    for key, limits in budget.items():
        for desktop, metrics in now.get(key, {}).items():
            for metric, limit in limits.items():
                if metrics.get(metric) is not None and metrics[metric] > limit:
                    over.append((key, desktop, metric, metrics[metric], limit))
    return over


def show(metric, value):
    if "instructions" in metric:
        return f"{value / 1e6:.2f} M"
    return f"{value:.2f}" if value < 100 else f"{value:.0f}"


def check(results, path, who=WHO):
    """Prints what regressed against the baseline file; returns 1 if anything did."""
    baseline = json.load(open(path))
    now = summarize(results)
    problems = compare(now, baseline["values"], who)
    # A budget the baseline kept has to be kept; `baseline.py budgets` lists the others.
    over_before = {(k, m) for k, d, m, v, l in budgets(baseline["values"]) if d == who}
    for key, desktop, metric, value, limit in budgets(now):
        # The old baseline includes the unconditional hidden-window timer.
        idle_wakeups = key.endswith("/idle") and metric == "wm.wakeups"
        if desktop == who and (idle_wakeups or (key, metric) not in over_before):
            problems.append(f"{key}: {metric} {show(metric, value)}, budget {show(metric, limit)}")
    compared = sum(1 for key in baseline["values"] if now.get(key, {}).get(who))
    busy = sum(1 for key, desktops in baseline["values"].items()
               if "final" in desktops.get(who, {}) and now.get(key, {}).get(who) and "final" not in now[key][who])
    print(f"\n{who} against {path} ({baseline.get('made', '')}): {compared} operations compared")
    if busy:
        print(f"the times of {busy} not: in too many rounds other programs took ri3's processors (a busy machine)")
    for problem in problems:
        print(f"! {problem}")
    if not compared:
        print("! nothing to compare: other clients or operations than the baseline's")
    elif not problems:
        print("no regression")
    return 1 if problems or not compared else 0


def write(results, path, made):
    # What is checked, and a little to understand it by.
    kept = {*LIMITS, *IDLE_LIMITS, *(m for limits in BUDGETS.values() for m in limits), "pixels", "clients.cpu_ms", "wm.cycles"}
    values = {key: {desktop: {m: v for m, v in metrics.items() if m in kept} for desktop, metrics in desktops.items()}
               for key, desktops in summarize(results).items()}
    with open(path, "w") as file:
        json.dump({"made": made, "values": values}, file, indent=1, sort_keys=True)
        file.write("\n")


def add_arguments(parser):
    group = parser.add_argument_group("regressions", "a standing check against a baseline (README.md)")
    group.add_argument("--check", metavar="BASELINE", help="exit with 1 if ri3 regressed against this baseline file")
    group.add_argument("--write-baseline", metavar="FILE", help="write this run as a new baseline")


def finish(options, results, complete):
    """After latency.py's report: --write-baseline and --check. Returns the exit status."""
    if options.write_baseline:
        write(results, options.write_baseline, " ".join(sys.argv[1:]))
    if options.check:
        return check(results, options.check) or (0 if complete else 1)
    return 0


def print_budgets(summary):
    for key, desktop, metric, value, limit in budgets(summary):
        print(f"{key:28} {desktop:6} {metric:20} {show(metric, value):>10} over {show(metric, limit)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    actions = parser.add_subparsers(dest="action", required=True)
    action = actions.add_parser("write", help="a baseline from saved runs (all their rounds together)")
    action.add_argument("baseline")
    action.add_argument("runs", nargs="+", help="JSON files of latency.py --json")
    action.add_argument("--made", default="", help="what it was made of")
    action = actions.add_parser("check", help="saved runs against a baseline")
    action.add_argument("baseline")
    action.add_argument("runs", nargs="+")
    action = actions.add_parser("budgets", help="where saved runs are over budget")
    action.add_argument("runs", nargs="+")
    options = parser.parse_args()
    runs = [json.load(open(path)) for path in options.runs]
    if options.action == "write":
        write([r for run in runs for r in run], options.baseline, options.made)
        return 0
    if options.action == "budgets":
        print_budgets(summarize([r for run in runs for r in run]))
        return 0
    return max(check(run, options.baseline) for run in runs)


if __name__ == "__main__":
    sys.exit(main())
