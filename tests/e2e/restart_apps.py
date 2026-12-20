#!/usr/bin/env python3
"""What restart-apps.sh compares, from get_tree on stdin.

    restart_apps.py places      every marked window: its workspace, output, whether it floats and where, fullscreen,
                                and which has the focus; and what each output shows
    restart_apps.py black DIR   the marks of shown windows whose picture in DIR/OUTPUT.png (grim) is all black
    restart_apps.py rect MARK   x y of a point in the window marked MARK, 40 px into it from its top left corner
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import png  # noqa: E402


def walk(node, parents=()):
    yield node, parents
    for child in node["nodes"] + node["floating_nodes"]:
        yield from walk(child, (*parents, node))


def find(parents, kind):
    return next((p for p in reversed(parents) if p["type"] == kind), None)


def shown_windows(tree):
    """(window, its output) for every window on a shown workspace, not behind a fullscreen one."""
    for output in tree["nodes"]:
        if output["name"] == "__i3":
            continue
        content = next(c for c in output["nodes"] if c["type"] == "con")
        visible = next((ws for ws in content["nodes"] if ws["id"] == content["focus"][0]), None) if content["focus"] else None
        if not visible:
            continue
        fullscreen = [n for n, _ in walk(visible) if n["fullscreen_mode"] and n is not visible]
        for node, parents in walk(visible):
            if node.get("window_type") is None and not node.get("app_id") and not node.get("window"):
                continue
            if fullscreen and node not in fullscreen and not any(p in fullscreen for p in parents):
                continue
            yield node, output


def main():
    tree = json.load(sys.stdin)
    what = sys.argv[1]
    if what == "places":
        lines = []
        for node, parents in walk(tree):
            if not node["marks"] or node["type"] not in ("con", "floating_con"):
                continue
            ws, output = find(parents, "workspace"), find(parents, "output")
            floating = find(parents, "floating_con")
            place = f"{','.join(node['marks'])} on {ws and ws['name']} ({output and output['name']})"
            if floating:
                r = floating["rect"]
                place += f" floating at {r['x']},{r['y']} {r['width']}x{r['height']}"
            if node["fullscreen_mode"]:
                place += " fullscreen"
            if node["focused"]:
                place += " focused"
            lines.append(place)
        for output in tree["nodes"]:
            content = next((c for c in output["nodes"] if c["type"] == "con"), None)
            if output["name"] != "__i3" and content and content["focus"]:
                shown = next(ws["name"] for ws in content["nodes"] if ws["id"] == content["focus"][0])
                lines.append(f"{output['name']} shows {shown}")
        print("\n".join(sorted(lines)))
    elif what == "black":
        black = []
        pictures = {}
        for node, output in shown_windows(tree):
            name = output["name"]
            if name not in pictures:
                pictures[name] = png.read(os.path.join(sys.argv[2], f"{name}.png"))
            width, height, bpp, rows = pictures[name]
            r, w = node["rect"], node["window_rect"]
            x0, y0 = r["x"] + w["x"] - output["rect"]["x"], r["y"] + w["y"] - output["rect"]["y"]
            points = [(x0 + w["width"] * fx // 8, y0 + w["height"] * fy // 8) for fx in (1, 4, 7) for fy in (1, 4, 7)]
            colors = {bytes(rows[y][x * bpp : x * bpp + 3]) for x, y in points if 0 <= x < width and 0 <= y < height}
            if colors and all(c == bytes(3) for c in colors):
                black.append(",".join(node["marks"]) or node["name"])
        print(" ".join(sorted(black)) or "none")
    elif what == "rect":
        for node, _ in walk(tree):
            if sys.argv[2] in node["marks"]:
                r = node["rect"]
                print(r["x"] + 40, r["y"] + 40)
                return


if __name__ == "__main__":
    main()
