#!/usr/bin/env python3
"""Whether ri3 got slower or does more work: the medians of a latency.py run against a baseline file, against i3 in
the same run, and against budgets of what an operation has to cost. See README.md.

    RI3_PERF=1 ./dev tests/perf/latency.py --clients fast,xfce4 --rounds 10 --check tests/perf/baseline.json
    tests/perf/baseline.py write tests/perf/baseline.json RUN.json...   a baseline: medians over runs saved with --json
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
    "wm.instructions": (0.12, 1e6),       # what it executed: barely depends on the machine
    "wm.wakeups": (0.5, 10),
    "clients.instructions": (0.15, 3e6),  # what the programs do because of ri3 (configures, frame callbacks, buffers)
    "wm.allocs": (0.2, 100),
}
# Doing nothing, per second.
IDLE_LIMITS = {"wm.cpu_ms": (0.5, 0.3), "wm.instructions": (0.5, 0.3e6), "wm.wakeups": (0.5, 3)}
WHO = "ri3"

# What an operation has to cost at most, whatever i3 does: limits of ri3's own work (window manager and display server)
# from what the operation needs. With `fast` (foot next to foot, 1920x1080):
#   - a command over IPC, a new layout, configures to the windows it changes, their answers;
#   - titlebars it changes drawn again (a title is about 0.1 M instructions with pango and cairo);
#   - the pixels that change composited once (pixman: about 2 instructions per pixel from a client's buffer);
#   - a handful of wakeups: the command, each window's answer, a frame.
# A focus change between two terminals: two titlebars, two windows that draw their cursor anew, one composition of
# those few thousand pixels, so 2 M instructions and 12 wakeups are plenty. Only checked where the baseline was within
# its budget; the others are what to work on (`baseline.py budgets`).
BUDGETS = {}


def median(values):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def round4(value):
    return None if value is None else float(f"{value:.4g}")


def summarize(results):
    """{"clients/operation": {desktop: {metric: median}}}, and {"clients/idle": ...} per second."""
    found = {}
    for r in results:
        if r.get("operation") in (None, "memory"):
            continue
        key = f"{r['clients']}/{r['operation']}"
        metrics = found.setdefault(key, {}).setdefault(r["desktop"], {})
        if r.get("times"):
            metrics.setdefault("first", []).append(r["times"][0])
            metrics.setdefault("final", []).append(r["times"][1])
        elif "times" in r:
            metrics.setdefault("nothing", []).append(1)
        for group, values in (r.get("work") or {}).items():
            for name, value in values.items():
                metrics.setdefault(f"{group}.{name}", []).append(value)
        if r.get("pixels") is not None:
            metrics.setdefault("pixels", []).append(r["pixels"])
    return {key: {desktop: {m: round4(median(v)) for m, v in metrics.items()} for desktop, metrics in desktops.items()}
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
    problems = compare(now, baseline["medians"], who)
    # A budget the baseline kept has to be kept; the others are listed.
    kept = {(k, m) for k, d, m, v, l in budgets(baseline["medians"]) if d == who}
    for key, desktop, metric, value, limit in budgets(now):
        if desktop == who and (key, metric) not in kept:
            problems.append(f"{key}: {metric} {show(metric, value)}, budget {show(metric, limit)}")
    compared = sum(1 for key in baseline["medians"] if now.get(key, {}).get(who))
    print(f"\n{who} against {path} ({baseline.get('made', '')}): {compared} operations compared")
    for problem in problems:
        print(f"! {problem}")
    if not compared:
        print("! nothing to compare: other clients or operations than the baseline's")
    elif not problems:
        print("no regression")
    return 1 if problems or not compared else 0


def write(results, path, made):
    medians = summarize(results)
    with open(path, "w") as file:
        json.dump({"made": made, "medians": medians}, file, indent=1, sort_keys=True)
        file.write("\n")


def add_arguments(parser):
    group = parser.add_argument_group("regressions", "a standing check against a baseline (README.md)")
    group.add_argument("--check", metavar="BASELINE", help="exit with 1 if ri3 regressed against this baseline file")
    group.add_argument("--write-baseline", metavar="FILE", help="write this run's medians as a new baseline")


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
    action = actions.add_parser("write", help="a baseline from saved runs")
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
