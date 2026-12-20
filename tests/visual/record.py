#!/usr/bin/env python3
"""Records every frame ri3 shows while it does each operation of tests/perf/latency.py, and looks for glitches.
See README.md.

    ./dev cargo build --release --workspace --bins
    ./dev tests/visual/record.py                              all scenarios, into target/visual/TIME
    ./dev tests/visual/record.py --scenarios foot,x11
    ./dev tests/visual/record.py --before target/old          side by side with a ri3 built earlier
    ./dev tests/visual/record.py --mouse                      also focus that follows the mouse, a floating window dragged and resized
    ./dev tests/visual/record.py --before target/release --config 'immediate_resize enabled' --before-config ''
                                                              the same ri3 side by side with another config
    ./dev tests/visual/record.py --analyze target/visual/…    again, recordings kept with --keep
"""
import argparse
import json
import os
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, f"{HERE}/../perf")
import analyze  # noqa: E402
import latency  # noqa: E402

# Backgrounds are never black, so that black on the screen is where no window was drawn.
FOOT = ("", "foot -o colors-dark.background=1d2a3a {text}")
XFCE4 = ("", "xfce4-terminal --color-bg='#1d3a2a' --color-text='#dddddd' -x {text}")
# A session bus of its own, or the second window would be a request to the first one to show itself.
GTK = ("", "dbus-run-session -- gtk3-demo")
CHROMIUM = ("", "chromium {chromium}")
# Draws a new size 150 ms late: ri3 shows the layout without it, its old contents cut off or stretched at the edge.
SLOW = ("", f"{HERE}/../perf/slow_client.py")
XTERM = ("", "xterm -bg rgb:3a/2a/1d -fg rgb:dd/dd/dd -cr rgb:dd/dd/dd -e {text}")
# GTK on X11 says when it has drawn a new size (_NET_WM_SYNC_REQUEST), and its windows have no background of their own.
GTK_X11 = ("", "env GDK_BACKEND=x11 dbus-run-session -- gtk3-demo")

# Like latency.CLIENTS: a foot terminal next to the window that is moved around, one more of which is opened and closed.
# The last number is how long the picture has to stand still to count as finished.
SCENARIOS = {
    "foot": ("two foot terminals", [FOOT, FOOT], FOOT, 0.4),
    "xfce4": ("foot and xfce4-terminal (GTK 3, VTE)", [FOOT, XFCE4], XFCE4, 0.4),
    "xfce4-pair": ("two xfce4-terminal windows in one process", [XFCE4, XFCE4], XFCE4, 0.4),
    "gtk": ("foot and gtk3-demo (GTK 3)", [FOOT, GTK], GTK, 0.6),
    "chromium": ("foot and Chromium", [FOOT, CHROMIUM], CHROMIUM, 0.6),
    "x11": ("foot and xterm (X11, through Xwayland)", [FOOT, XTERM], XTERM, 0.4),
    "gtk-x11": ("foot and gtk3-demo on X11 (through Xwayland)", [FOOT, GTK_X11], GTK_X11, 0.6),
    "slow": ("a window that needs 150 ms to draw next to foot", [SLOW, FOOT], FOOT, 0.6),
}
# Moves the pointer as a mouse does (wlr-virtual-pointer), to thousandths of the screen.
POINTER = "exec --no-startup-id /src/target/release/examples/protocols_client vpointer abs {x} {y}"


def focused(node):
    """The focused container in a tree from ri3."""
    if node.get("focused"):
        return node
    return next(filter(None, map(focused, node["nodes"] + node["floating_nodes"])), None)


def drag(x, y, dx, dy, size=(1920, 1080)):
    """A command that drags with the left button from (the middle of) pixel x,y by dx,dy in 60 motions 4 ms apart."""
    at = POINTER.format(x=f"{(int(x) + 0.5) * 1000 / size[0]:.3f}", y=f"{(int(y) + 0.5) * 1000 / size[1]:.3f}")
    return f"{at} path {dx} {dy} 60 4"


class Recorder(latency.Bench):
    """latency.py's operations, noting when each command was sent instead of timing it."""

    def __init__(self, desktop, mouse=False):
        super().__init__(desktop, emit=None)
        # What is on the screen between one mark and the next belongs to the first.
        self.marks = []
        self.mouse = mouse

    def mark(self, operation=None, commands=()):
        self.marks.append({"operation": operation, "commands": list(commands), "sent": time.monotonic_ns()})

    def command(self, command):
        self.mark()
        super().command(command)

    def still(self, seconds=0.2):
        """Waits until the picture has not changed for a while."""
        picture, since = self.desktop.watcher.look(), time.monotonic()
        while time.monotonic() - since < seconds:
            time.sleep(0.005)
            new = self.desktop.watcher.look()
            if new != picture:
                picture, since = new, time.monotonic()

    def measure(self, operation, *commands):
        self.still()
        self.mark(operation, commands)
        self.desktop.watcher.watch(commands, 0.03, self.quiet)
        if self.mouse and commands == ("floating enable",):
            # The floating window dragged by its title bar and resized by its bottom right corner, at 250 Hz: ri3 lays out
            # a drag once per picture, and a resize once the window drew the size before.
            con = focused(self.desktop.ipc.request(latency.GET_TREE))
            rect = con["rect"]
            self.measure("drag floating", drag(rect["x"] + rect["width"] / 2, rect["y"] + con["deco_rect"]["height"] / 2,
                                               240, 120))
            rect = focused(self.desktop.ipc.request(latency.GET_TREE))["rect"]
            self.measure("resize floating", drag(rect["x"] + rect["width"] - 1, rect["y"] + rect["height"] - 1, 160, 100))
            self.command("move position center")
        if self.mouse and operation == "six quick keys":
            # Onto the left window and back onto the right one. ri3 does not wait for a window to draw its new focus
            # then, as the next motion would end the wait anyway: its border can change a frame before its contents.
            for x in (250, 750):
                self.measure("focus by mouse", POINTER.format(x=x, y=500))


def record(options, programs, config, scenario, directory):
    """Runs one scenario in a fresh ri3 with these config lines that records into `directory`."""
    shutil.rmtree(directory, ignore_errors=True)
    os.makedirs(directory)
    runtime = latency.tempfile.mkdtemp(prefix="ri3-visual-")
    settings = argparse.Namespace(backend="headless", size=options.size, config=config, programs=programs,
                                  program=options.program, timings=False, counters="off", allocations=False)
    desktop = latency.Desktop("ri3", settings, runtime)
    # A blinking cursor would be a change of the picture that no command made.
    with open(f"{runtime}/config.d/gtk-3.0/settings.ini", "a") as file:
        file.write("gtk-cursor-blink=0\n")
    with open(f"{runtime}/config.d/glib-2.0/settings/keyfile", "a") as file:
        file.write("cursor-blink=false\n")
    os.environ["RI3_HEADLESS_RECORD"] = directory
    recorder = Recorder(desktop, options.mouse)
    try:
        desktop.start()
        recorder.run(scenario, rounds=options.rounds)
        recorder.mark()
    except (RuntimeError, AssertionError, OSError) as err:
        log = open(f"{runtime}/log").read().splitlines()[-8:]
        sys.exit("\n".join([line[:200] for line in log] + [f"{scenario}: {err}"]))
    finally:
        desktop.stop()
        shutil.rmtree(runtime, ignore_errors=True)
        del os.environ["RI3_HEADLESS_RECORD"]
    recording = f"{directory}/HEADLESS-1.rec"
    if not os.path.exists(recording) or not os.path.getsize(recording):
        sys.exit(f"{programs} records nothing: it is a ri3 older than the recording, build one that has it")
    with open(f"{directory}/marks.json", "w") as file:
        json.dump(recorder.marks, file, indent=1)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", help="directory for the results (default: target/visual/TIME)")
    parser.add_argument("--scenarios", default=",".join(SCENARIOS), help=", ".join(SCENARIOS))
    parser.add_argument("--rounds", type=int, default=1, help="how often each operation is done, to catch races")
    parser.add_argument("--before", help="also record the ri3 in this directory (a copy of target/release) and compare")
    parser.add_argument("--programs", default="/src/target/release", help="where ri3 is")
    parser.add_argument("--program", default="ri3-session", help="or ri3, without the process that keeps apps")
    parser.add_argument("--size", default="1920x1080", help="of the screen")
    parser.add_argument("--config", default="", help="more lines for ri3's config")
    parser.add_argument("--mouse", action="store_true",
                        help="also focus by mouse (focus_follows_mouse) and drag and resize a floating window with"
                             " it (build the examples too: cargo build --examples)")
    parser.add_argument("--before-config", help="more lines for the config of the ri3 of --before (default: --config)")
    parser.add_argument("--keep", action="store_true", help="keep the recordings (gigabytes) for --analyze")
    parser.add_argument("--frames", action="store_true", help="also save each operation's frames at full size")
    parser.add_argument("--no-video", action="store_true")
    parser.add_argument("--analyze", metavar="DIR", help="only analyze what was recorded there with --keep")
    options = parser.parse_args()
    if options.mouse:
        options.config += "\nfocus_follows_mouse yes\n"
        if options.before_config is not None:
            options.before_config += "\nfocus_follows_mouse yes\n"

    out = options.analyze or options.out or f"/src/target/visual/{time.strftime('%Y%m%d-%H%M%S')}"
    scenarios = options.scenarios.split(",")
    if options.analyze:
        scenarios = [s for s in SCENARIOS if os.path.exists(f"{out}/recordings/now/{s}/HEADLESS-1.rec")]
        if not scenarios:
            sys.exit(f"no recordings in {out}: record with --keep")
    if options.analyze:
        builds = {build: None for build in ("now", "before") if os.path.isdir(f"{out}/recordings/{build}")}
    else:
        builds = {"now": options.programs, **({"before": options.before} if options.before else {})}
    os.makedirs(out, exist_ok=True)
    latency.CLIENTS.update(SCENARIOS)
    processors = os.sched_getaffinity(0)

    results = []
    for scenario in scenarios:
        directories = {build: f"{out}/recordings/{build}/{scenario}" for build in builds}
        if not options.analyze:
            for build, programs in builds.items():
                print(f"recording {scenario} ({build})", file=sys.stderr, flush=True)
                # The one who watches, as in latency.py: away from the processors of ri3 and its programs.
                os.sched_setaffinity(0, {latency.PROCESSORS["ri3"][1]} & processors or processors)
                config = options.before_config if build == "before" and options.before_config is not None else options.config
                record(options, os.path.abspath(programs), config.replace("\\n", "\n"), scenario, directories[build])
        os.sched_setaffinity(0, processors)
        print(f"analyzing {scenario}", file=sys.stderr, flush=True)
        results.append(analyze.scenario(out, scenario, SCENARIOS[scenario][0], directories, video=not options.no_video,
                                       full_size=options.frames))
        # One scenario at a time takes this much disk.
        if not options.keep and not options.analyze:
            for directory in directories.values():
                shutil.rmtree(directory)
    if not options.keep and not options.analyze:
        shutil.rmtree(f"{out}/recordings")
    analyze.summary(out, results)


if __name__ == "__main__":
    main()
