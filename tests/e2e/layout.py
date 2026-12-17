#!/usr/bin/env python3
"""Prints workspace 1 of `ri3-msg -t get_tree` (stdin) in i3's test notation: H[a b* c] (split/tabbed/stacked
containers, `*` after the focused window, F[...] for floating ones). With --rects, window widths/positions too."""
import json
import sys

rects = "--rects" in sys.argv


def show(n):
    if not n["nodes"] and n["type"] == "con":
        r = n["rect"]
        extra = "(%d,%d %dx%d)" % (r["x"], r["y"], r["width"], r["height"]) if rects else ""
        return n["name"] + ("*" if n["focused"] else "") + extra
    letter = {"splith": "H", "splitv": "V", "tabbed": "T", "stacked": "S"}.get(n["layout"], "?")
    return letter + "[" + " ".join(show(c) for c in n["nodes"]) + "]"


def find(n):
    if n["type"] == "workspace" and n["name"] == "1":
        return n
    for c in n["nodes"]:
        w = find(c)
        if w:
            return w


ws = find(json.load(sys.stdin))
out = show(ws)
floating = [show(f["nodes"][0]) for f in ws["floating_nodes"]]
print(out + ("".join(" F[%s]" % f for f in floating)))
