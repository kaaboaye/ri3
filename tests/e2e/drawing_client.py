#!/usr/bin/env python3
"""A Wayland window that draws without pause, like a game or a video: a new picture at every frame callback. How it
answers a new size (tests/fuzz/wl.py on the wire):

    drawing_client.py TITLE [--ack now|draw] [--late MS]

`now` acknowledges a configure when it comes, `draw` (as toolkits that lay out at their next frame do) only with the
picture of the new size, at the next frame callback. `--late MS` draws the new size only at the first frame callback
that much after the configure came (and acknowledges it then too with `draw`), as an app that needs time to lay itself
out does. Prints `answer WIDTHxHEIGHT after N pictures, MS ms, waited W ms, turn after R ms, let draw at T T …` for
each size it drew: N pictures of the old size since the configure; W, how long it waited for its turn to draw (a frame
callback) while it was ready to draw the new size; R, how soon it had its turn after a picture of the old size at the
quickest (the compositor's and its own answer time, which grows on a busy machine); and when it was let draw, the last
time for the new size, in ms since the configure.
"""
import argparse
import os
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "fuzz"))
from wl import Buffer, Toplevel, Wayland  # noqa: E402


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("title")
    parser.add_argument("--ack", choices=["now", "draw"], default="now")
    parser.add_argument("--late", type=float, default=0)
    args = parser.parse_args()
    path = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"])
    conn = Wayland(path)
    window = Toplevel(conn, app_id="drawing", title=args.title, color=0x1565C0, draw=False)
    state = {"buffer": None, "size": None, "asked": None, "since": None, "pictures": 0, "serial": None, "acked": None,
             "let": [], "turns": [], "committed": 0}

    def configured(serial):
        width, height = window.asked
        state["serial"] = serial
        if (width, height) != state["size"] and width and height:
            state["asked"], state["since"], state["pictures"], state["let"] = (width, height), time.monotonic(), 0, []
            state["turns"] = []
        if args.ack == "now" or state["buffer"] is None:
            window.xdg.ack_configure(serial)
            state["acked"] = serial
        if state["buffer"] is None:
            draw()

    def draw():
        now = time.monotonic()
        if state["since"] is not None and state["asked"] != state["size"]:
            if state["let"]:
                state["turns"].append(now - state["committed"])
            state["let"].append(f"{(now - state['since']) * 1000:.1f}")
        asked = state["asked"]
        ready = asked and (state["size"] is None or now - state["since"] >= args.late / 1000)
        if ready and asked != state["size"]:
            waited = now - max(state["since"] + args.late / 1000, state["committed"]) if state["since"] else 0
            if state["acked"] != state["serial"]:
                window.xdg.ack_configure(state["serial"])
                state["acked"] = state["serial"]
            if state["buffer"]:
                old = state["buffer"]
                old.wl.on["release"] = old.destroy
            state["buffer"] = Buffer(conn, *asked, 0x1565C0)
            if state["size"] is not None:
                took = (time.monotonic() - state["since"]) * 1000
                let = " ".join(state["let"])
                turn = min(state["turns"][:-1], default=0) * 1000
                print(f"answer {asked[0]}x{asked[1]} after {state['pictures']} pictures, {took:.1f} ms,"
                      f" waited {max(waited, 0) * 1000:.1f} ms, turn after {turn:.1f} ms, let draw at {let}", flush=True)
            state["size"] = asked
        elif state["size"] is not None and state["asked"] != state["size"]:
            state["pictures"] += 1
        buffer = state["buffer"]
        window.surface.attach(buffer.wl, 0, 0)
        window.surface.damage(0, 0, buffer.width, buffer.height)
        window.surface.frame().on["done"] = lambda _: draw()
        window.surface.commit()
        conn.flush()
        state["committed"] = time.monotonic()

    window.xdg.on["configure"] = configured
    while not window.closed:
        conn.dispatch(1.0)


if __name__ == "__main__":
    main()
