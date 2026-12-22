#!/usr/bin/env python3
"""Windows nobody sees are told the layout again only where it changes something for them (`show_layout` in
crates/ri3/src/layout.rs). What they were told last is what counts, not the layout shown before (hidden-windows.sh):

1. A window on another workspace is told it has the focus by a layout that is never shown on its own: its windows answer
   after the next one is queued, and the answer of a floating window on the other monitor lays that one out anew
   right in the middle of showing the first (`finish_layout`). The window is hidden again where it was before, but it
   has to hear that it lost the focus.
2. A window nobody sees takes itself off the screen while its last picture waits for its time (commit-timing): from
   that request on it has to ask for a size anew, and ri3 leaves it alone until it does.

    hidden_windows.py [focus|unmap]…   (all by default)
"""
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, "/src/tests/fuzz")
from wl import Buffer, Toplevel, Wayland  # noqa: E402

M = "/src/target/debug/ri3-msg"
ACTIVATED = 4
fails = 0


def check(description, got, want):
    global fails
    if got == want:
        print(f"ok   {description}: {got}")
    else:
        fails += 1
        print(f"FAIL {description}: got {got!r}, want {want!r}")


def msg(*args):
    return subprocess.run([M, *args], capture_output=True, text=True, timeout=10)


def command(text):
    result = msg(text)
    if '"success":true' not in result.stdout.replace(" ", ""):
        print(f"command {text!r}: {result.stdout.strip()} {result.stderr.strip()}", file=sys.stderr)


def windows():
    """{app_id: (workspace, floating)} of the windows in the tree."""
    found = {}

    def walk(node, workspace):
        if node.get("type") == "workspace":
            workspace = node.get("name")
        if node.get("app_id"):
            found[node["app_id"]] = (workspace, str(node.get("floating")).endswith("_on"))
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            walk(child, workspace)

    walk(json.loads(msg("-t", "get_tree").stdout), None)
    return found


def alive():
    return msg("-t", "get_version").returncode == 0


def settle(conn, seconds=0.3):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        conn.dispatch(0.02)


def until(conn, condition, seconds=3.0):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if condition():
            return True
        conn.dispatch(0.02)
    return condition()


def open_window(conn, app_id, color):
    window = Toplevel(conn, app_id=app_id, title=app_id, color=color)
    until(conn, lambda: app_id in windows())
    settle(conn)
    return window


def main():
    phases = sys.argv[1:] or ["focus", "unmap"]
    conn = Wayland(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
    # The first monitor shows workspace 1, the second 2. W and U go to workspace 5 on the first, F floats on the second.
    command("workspace 5")
    w = open_window(conn, "hidden-w", 0x1565C0)
    u = open_window(conn, "hidden-u", 0x2E7D32)
    command('[class="^hidden-w$"] focus')
    command("workspace 1")
    command("workspace 2")
    f = open_window(conn, "hidden-f", 0xC62828)
    command('[class="^hidden-f$"] floating enable')
    settle(conn, 0.5)
    where = windows()
    check("W and U are on workspace 5, F floats on 2",
          (where.get("hidden-w", (None,))[0], where.get("hidden-u", (None,))[0], where.get("hidden-f")),
          ("5", "5", ("2", True)))
    check("F has the focus, W not", (ACTIVATED in f.states, ACTIVATED in w.states), (True, False))

    if "focus" in phases:
        print("== a window that had the focus in a layout that was never shown on its own")
        # W and F answer what they are told only when the script says so. The layout waits for their new focus (up to
        # RI3_FOCUS_WAIT_MS).
        w.draws = f.draws = False
        told = (w.configures, f.configures)
        command("workspace 5")
        until(conn, lambda: w.configures > told[0] and f.configures > told[1])
        check("W is told it has the focus, F that it lost it", (ACTIVATED in w.states, ACTIVATED in f.states),
              (True, False))
        if w.configures == told[0] or f.configures == told[1]:
            print(f"== {fails + 1} failures: W and F were not told anything")
            return 1
        # Back before they answered: queued after the layout in flight.
        command("workspace 1")
        settle(conn, 0.1)
        # W answers with its picture as it was, F with a larger one: a floating window gets the size it draws, which
        # lays the queued layout out anew while the one they answered is shown.
        w.xdg.ack_configure(w.serial)
        w.draw()
        width, height = f.width, f.height
        f.limits((width + 60, height + 40), None)
        f.xdg.ack_configure(f.serial)
        f.draw()
        conn.flush()
        w.draws = f.draws = True
        lost = until(conn, lambda: ACTIVATED not in w.states)
        check("ri3 is still there", alive(), True)
        check("W, on workspace 5 again, is told it lost the focus", lost, True)
        settle(conn)
        check("F has the size it drew", (f.width, f.height), (width + 60, height + 40))

    if "unmap" in phases and alive():
        print("== a window nobody sees takes itself off the screen while its last picture waits for its time")
        command("workspace 1")
        settle(conn)
        timer = conn.bind("wp_commit_timing_manager_v1").get_timer(u.surface)
        due = time.clock_gettime_ns(time.CLOCK_MONOTONIC) + 2_000_000_000
        seconds = due // 1_000_000_000
        timer.set_timestamp(seconds >> 32, seconds & 0xFFFFFFFF, due % 1_000_000_000)
        u.attach(Buffer(conn, u.width, u.height, 0x66BB6A))
        u.surface.commit()
        # Its role starts anew with this request, while the commit waits behind the one before.
        u.unmap()
        conn.flush()
        told = u.configures
        settle(conn, 0.1)
        # Another layout that changes nothing for the windows nobody sees: the title of F.
        f.toplevel.set_title("hidden-f again")
        conn.flush()
        settle(conn, 0.5)
        check("ri3 is still there", alive(), True)
        check("U is not told anything while it is on its way off the screen", u.configures, told)
        gone = until(conn, lambda: "hidden-u" not in windows(), 4.0)
        check("U is gone once its pictures had their time", gone, True)
        u.remap()
        conn.flush()
        back = until(conn, lambda: u.configures > told and "hidden-u" in windows())
        check("U asks again and is told its place", back, True)

    print(f"== {fails} failures")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
