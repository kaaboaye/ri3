#!/usr/bin/env python3
"""Prints `ri3-msg -t get_tree` (stdin) in one line: the windows of every workspace by name, `*` after the focused one,
with their place if they are fullscreen, e.g. `3: left T[a b*(1280x720+1280+0)]`."""
import json
import sys


def show(n):
    inner = " ".join(filter(None, map(show, n["nodes"] + n["floating_nodes"])))
    if n["type"] == "workspace":
        return f"{n['name']}: {inner}" if inner else ""
    if n["type"] not in ("con", "floating_con") or n["name"] == "content":
        return inner
    r = n["rect"]
    place = f"({r['width']}x{r['height']}+{r['x']}+{r['y']})" if n["fullscreen_mode"] else ""
    if not n["nodes"]:
        return n["name"].removesuffix(" - Chromium") + "*" * n["focused"] + place
    return {"tabbed": "T", "stacked": "S", "splitv": "V"}.get(n["layout"], "H") + f"[{inner}]{place}"


print(show(json.load(sys.stdin)))
