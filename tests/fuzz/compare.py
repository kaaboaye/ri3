"""What has to be the same in i3 and ri3, and the list of what may differ, with the reasons."""

import collections
import copy
import math
import re

# Which allowed differences of `same_tree` and `workspaces` were needed so far in this process, for the summary.
USED = collections.Counter()

FIELDS = ["type", "name", "layout", "orientation", "workspace_layout", "last_split_layout", "percent", "border", "current_border_width",
          "rect", "deco_rect", "window_rect", "geometry", "marks", "urgent", "focused", "fullscreen_mode", "sticky", "floating",
          "scratchpad_state", "num", "gaps", "title_format", "window_icon_padding", "window_type", "output"]
PROPERTIES = ["class", "instance", "title", "window_role"]


def rect(r):
    # i3 writes the unsigned numbers of its C structure in some replies.
    return tuple((r[k] + 2**31) % 2**32 - 2**31 for k in ("x", "y", "width", "height"))


class Difference:
    def __init__(self, where, field, i3, ri3):
        self.where, self.field, self.i3, self.ri3 = where, field, i3, ri3

    def __str__(self):
        return f"{self.where}: {self.field}: i3 {self.i3!r}, ri3 {self.ri3!r}"


NOT_A_NUMBER = "not a number"


def rename(text, names):
    """`text` with the outputs called outputN, also inside it (a workspace renamed to `{out0}`)."""
    for name, generic in names.items():
        text = text.replace(name, generic)
    return text


def simplify(tree, names, x11=True):
    """The tree with only what is compared, containers known by their position instead of their id."""
    names = {name: f"output{i}" for i, name in enumerate(names)}

    def walk(node):
        out = {}
        if node["name"] == "__i3":
            # ri3 gives its internal output the (empty) dock areas every output has.
            node = {**node, "nodes": [c for c in node["nodes"] if c["type"] != "dockarea"]}
            node["focus"] = [c["id"] for c in node["nodes"]]
        for field in FIELDS:
            value = node.get(field)
            if field in ("rect", "deco_rect", "window_rect", "geometry"):
                value = rect(value)
            elif field == "percent" and isinstance(value, str):
                # i3's share became NaN or infinite: yajl writes no number, so the next key is its value.
                value = NOT_A_NUMBER
            elif field == "percent" and value is not None:
                # Kept exact: `trees` takes the same share computed in another order (1e-9 apart) as the same.
                value = float(value)
            elif field == "gaps" and value:
                value = tuple(sorted(value.items()))
            out[field] = rename(value, names) if isinstance(value, str) else value
        out["window"], out["x11"] = node.get("window_type") is not None, x11
        # Not compared (`trees` leaves out what starts with "_"): what popup_during_fullscreen looks at.
        out["_id"], out["_transient"] = node.get("window"), (node.get("window_properties") or {}).get("transient_for")
        properties = node.get("window_properties") or {}
        for key in PROPERTIES:
            out[f"window {key}"] = properties.get(key)
        children = node["nodes"] + node["floating_nodes"]
        places = {child["id"]: i for i, child in enumerate(children)}
        out["focus"] = [places.get(c, "?") for c in node["focus"]]
        if node["type"] == "root":
            # How the outputs not focused follow each other, and whether the internal one was ever, says nothing.
            out["focus"] = out["focus"][:1]
        elif node["type"] == "output":
            out["focus"] = []
        out["nodes"] = [walk(c) for c in node["nodes"]]
        out["floating_nodes"] = [walk(c) for c in node["floating_nodes"]]
        return out
    return walk(tree)


# ----- what may differ -----
#
# Every reason names the lines of i3 4.25.1 (./i3) that make i3 behave so, and checks as much of the situation as it can
# see, so that it does not hide a difference of another kind.

LAYOUT = ("rect", "deco_rect", "window_rect")


def has_output_fullscreen(node):
    return (node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 1) or any(
        has_output_fullscreen(c) for c in node["nodes"] + node["floating_nodes"]
    )


def has_global_fullscreen(node):
    return (node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 2) or any(
        has_global_fullscreen(c) for c in node["nodes"] + node["floating_nodes"]
    )


def floats(node, parents):
    return any(p["type"] == "floating_con" for p in [*parents, node])


def workspace_in(parents):
    return next((p for p in parents if p["type"] == "workspace"), None)


def covered_by_fullscreen(node, parents):
    """Whether `node` is a tiling container behind a fullscreen one, which i3 does not lay out: render_con returns after the
    fullscreen container (i3/src/render.c:132-143), render_output too (render.c:347-353), and render_root lays out no
    output under global fullscreen (render.c:286-290). ri3 neither, but i3 also lays out in the middle of some commands
    (tree_close_internal, tree.c:294), so what such a container had last differs."""
    if not parents or floats(node, parents):
        return False
    if any(p["type"] in ("con", "floating_con") and p["fullscreen_mode"] for p in [*parents, node]):
        return False
    if has_global_fullscreen(parents[0]):
        return node["type"] not in ("root", "output", "dockarea", "workspace")
    ws = workspace_in(parents)
    return bool(ws and has_output_fullscreen(ws))


# popup_during_fullscreen of the config in force, set by i3diff before each comparison.
POPUP = "smart"


def fullscreen_con(con, mode):
    """i3's con_get_fullscreen_con: breadth first, tiling before floating, not `con` itself."""
    queue = [con]
    while queue:
        current = queue.pop(0)
        if current is not con and current["type"] in ("con", "floating_con") and current["fullscreen_mode"] == mode:
            return current
        queue += current["nodes"] + current["floating_nodes"]
    return None


def descend_focused(node):
    while node["focus"] and node["focus"][0] != "?":
        node = (node["nodes"] + node["floating_nodes"])[node["focus"][0]]
    return node


def transient_for(start, target, root):
    """i3's con_find_transient_for_window."""
    by_id = {w["_id"]: w for w, _ in windows(root) if w["_id"] is not None}
    current, seen = start, set()
    while current is not None and current["_transient"] and id(current) not in seen:
        if current["_transient"] == target:
            return True
        seen.add(id(current))
        current = by_id.get(current["_transient"])
    return False


def floating_not_laid_out(node, parents):
    """A window in a floating container that a fullscreen window keeps from being drawn: render_root skips it
    (fullscreen_blocks_floating_render, i3/src/render.c:253-271, 296-302), so it keeps the rectangles of whenever it was
    laid out last, which differs (ri3 lays out hidden workspaces at once, i3 in the middle of some commands). The
    floating container's own rectangle is compared: it is where the window goes, not a result of laying out."""
    fc = next((p for p in parents if p["type"] == "floating_con"), None)
    ws = workspace_in(parents)
    if fc is None or ws is None or not ws["fullscreen_mode"]:
        return False
    fs = fullscreen_con(parents[0], 2) or fullscreen_con(ws, 1)
    if fs is None:
        return False
    if POPUP in ("leave_fullscreen", "ignore"):
        return True
    if POPUP == "all":
        return not any(p is fc for p in path_to(parents[0], fs))
    return not fs["window"] or not transient_for(descend_focused(fc), fs["_id"], parents[0])


def path_to(tree, target, parents=()):
    """The parents of `target`."""
    if tree is target:
        return list(parents)
    for child in tree["nodes"] + tree["floating_nodes"]:
        found = path_to(child, target, (*parents, tree))
        if found is not None:
            return found
    return None


def same_tree(node, other, field, parents, other_parents):
    """Why i3 and ri3 may differ here, None if they must not."""
    kind, mine, theirs = node["type"], node[field], other[field]
    shown = all(p["fullscreen_mode"] for p in [*parents, node] if p["type"] == "workspace")
    if not shown and field in LAYOUT:
        return "i3 lays out a workspace when it is shown, ri3 at once: its windows are ready then, and it can be shared"
    if field in LAYOUT and covered_by_fullscreen(node, parents):
        return "a tiling container behind a fullscreen one is not laid out (i3/src/render.c:132-143, 347-353)"
    if field in LAYOUT and floating_not_laid_out(node, parents):
        return "a floating window behind a fullscreen one is not laid out (i3/src/render.c:253-271, 296-302)"
    if field == "percent" and {mine, theirs} == {None, 1.0} and parents and len(parents[-1]["nodes"]) == 1:
        return "an only child has all the space, whether it says so or not"
    if not node["x11"] and floats(node, parents) and field in LAYOUT:
        return "a Wayland window does not say how large it would like to be; with X11 windows this is compared"
    if field == "geometry" and not node["x11"]:
        return "where a window wanted to be before it was managed: on Wayland it cannot say"
    if field == "percent" and kind == "workspace":
        return "workspaces do not share their output"
    if field == "deco_rect" and node["fullscreen_mode"] and kind != "workspace":
        return "a fullscreen container has no titlebar"
    internal = any(p["name"] == "__i3" for p in [*parents, node])
    if kind in ("root", "output", "dockarea") or (kind == "con" and parents and parents[-1]["type"] == "output"):
        if field in ("orientation", "last_split_layout", "border", "layout", "percent", *LAYOUT):
            return "outputs, their content and dock areas are not laid out by the user"
    if internal and field in (*LAYOUT, "output", "orientation"):
        return "nothing is drawn on the internal output"
    if kind == "workspace" and field == "urgent" and mine != any_urgent(node) and theirs == any_urgent(other):
        # i3 updates the flag of the workspace a container leaves only if the container itself was urgent (`urgent =
        # con->urgent`, i3/src/con.c:1348, 1483-1486), not a floating one around an urgent window (`move scratchpad`).
        return "i3's urgent flag of a workspace disagrees with its windows (i3/src/con.c:1348, 1483)"
    if kind == "workspace" and field == "rect" and not_laid_out_workspace(node, parents):
        return "a workspace with a fullscreen window keeps the rectangle of when it was last laid out (i3/src/render.c:286-290, 347-353): i3 lays out a hidden one when it shows it or a window comes (manage.c:601-608), ri3 always"
    if field in LAYOUT and double_inset(node, other, parents, other_parents):
        return "i3 insets the focused child of a tabbed or stacked workspace twice (i3/src/render.c:200-207)"
    return None


def not_laid_out_workspace(ws, parents):
    """Whether i3 leaves out the workspace `ws` when it lays out the tree: it has an output fullscreen window, or a
    window is fullscreen globally."""
    return has_output_fullscreen(ws) or bool(parents and has_global_fullscreen(parents[0]))


def workspaces_not_laid_out(tree):
    """The names of the workspaces of `not_laid_out_workspace`."""
    return {ws["name"] for ws, parents in all_workspaces(tree) if not_laid_out_workspace(ws, parents)}


def all_workspaces(tree, parents=()):
    if tree["type"] == "workspace":
        yield tree, parents
        return
    for child in tree["nodes"]:
        yield from all_workspaces(child, (*parents, tree))


def any_urgent(node):
    return any(c["urgent"] or any_urgent(c) for c in node["nodes"] + node["floating_nodes"])


def double_inset(node, other, parents, other_parents):
    """render_con lays out the focused child of a tabbed or stacked container a second time (i3/src/render.c:200-207);
    gaps_should_inset_con is true for the children of a workspace (gaps.c:62-67), and render_con insets con->rect itself
    (render.c:79-84), so the inner gaps of the focused child of a tabbed or stacked workspace count twice, also for what
    is in it."""
    at = next((i for i, p in enumerate(parents) if p["type"] == "workspace"), None)
    if at is None:
        return False
    ws = parents[at]
    if ws["layout"] not in ("tabbed", "stacked") or not ws["focus"] or ws["focus"][0] >= len(ws["nodes"]):
        return False
    chain, others = [*parents, node][at + 1 :], [*other_parents, other][at + 1 :]
    if chain[0] is not ws["nodes"][ws["focus"][0]]:
        return False
    x, y, w, h = others[0]["rect"]
    gap = chain[0]["rect"][0] - x
    return gap > 0 and chain[0]["rect"] == (x + gap, y + gap, w - 2 * gap, h - 2 * gap)


def rect_inside(inner, outer):
    ix, iy, iw, ih = inner
    ox, oy, ow, oh = outer
    return iw > 0 and ih > 0 and ix >= ox and iy >= oy and ix + iw <= ox + ow and iy + ih <= oy + oh


def output_rects(tree):
    return [o["rect"] for o in tree["nodes"] if o["type"] == "output" and o["name"] != "__i3"]


def contains(rect, x, y):
    return rect[0] <= x < rect[0] + rect[2] and rect[1] <= y < rect[1] + rect[3]


def i3_takes_last_output(rect, outputs):
    """Whether i3 finds another output for `rect` than the one that has most of it: get_output_from_rect asks
    output_containing_rect when its middle is on no output (i3/src/randr.c:145-150), and that one takes the last output
    with any of it, as `max_area` is a constant 0 in the loop (randr.c:205)."""
    x, y, w, h = rect
    if any(contains(o, x + w // 2, y + h // 2) for o in outputs):
        return False
    areas = []
    for i, (ox, oy, ow, oh) in enumerate(outputs):
        width, height = min(x + w, ox + ow) - max(x, ox), min(y + h, oy + oh) - max(y, oy)
        if width > 0 and height > 0:
            areas.append((width * height, i))
    return len(areas) > 1 and areas[-1][1] != max(areas)[1]


def windows(tree, parents=()):
    """(window, its parents) for every window."""
    if tree["window"]:
        yield tree, parents
    for child in tree["nodes"] + tree["floating_nodes"]:
        yield from windows(child, (*parents, tree))


def title_of(case, at, name):
    """The title of the window the case calls `name` before step `at`: `title` steps change it."""
    titles = [s[2] for s in case["steps"][:at] if s[0] == "title" and s[1] == name]
    return titles[-1] if titles else name


def focused_workspace(tree, parents=()):
    """The name of the workspace with the focus."""
    if tree["focused"]:
        return tree["name"] if tree["type"] == "workspace" else (workspace_in(parents) or {}).get("name")
    for child in tree["nodes"] + tree["floating_nodes"]:
        found = focused_workspace(child, (*parents, tree))
        if found:
            return found
    return None


def stale_workspaces(tree):
    """Workspaces whose rectangle is not on their output: a fullscreen window keeps i3 from laying them out
    (i3/src/render.c:347-353), and one made with a set default_orientation has none until then (workspace.c:59-70), or
    it moved to another output meanwhile (workspace_move_to_output, workspace.c:1059)."""
    found = set()
    for output in tree["nodes"]:
        if output["type"] != "output" or output["name"] == "__i3":
            continue
        for content in output["nodes"]:
            for ws in content["nodes"]:
                x, y, w, h = ws["rect"]
                if w <= 0 or h <= 0 or not contains(output["rect"], x + w // 2, y + h // 2):
                    found.add(ws["name"])
    return found


def i3_content_focus_hidden(i3_tree, ri3_tree):
    """Whether every differing output content.focus has i3 pointing at a hidden workspace while ri3 kept the visible one."""
    diffs = []
    def walk(a, b):
        if a["type"] == "con" and a["name"] == "content" and a["focus"] != b["focus"]:
            ok = bool(
                a["focus"] and b["focus"] and a["nodes"] and b["nodes"]
                and a["nodes"][a["focus"][0]]["fullscreen_mode"] == 0
                and b["nodes"][b["focus"][0]]["fullscreen_mode"] == 1
            )
            diffs.append(ok)
            return
        for x, y in zip(a["nodes"], b["nodes"]):
            walk(x, y)
    walk(i3_tree, ri3_tree)
    return bool(diffs) and all(diffs)


def config_lines(case, at):
    """The config in force after step `at`."""
    config = case["config"]
    for step in case["steps"][: at + 1]:
        if step[0] == "reload":
            config = step[1]
    return config


def config_value(case, at, key, default):
    values = [line.split(None, 1)[1].strip() for line in config_lines(case, at) if line.startswith(key + " ")]
    return values[-1] if values else default


def rules(case, at):
    """The `for_window` rules (criteria, command) of the config in force at step `at`."""
    config = case["config"]
    for step in case["steps"][:at]:
        if step[0] == "reload":
            config = step[1]
    return [m.groups() for m in (re.match(r"for_window \[(.*?)\] (.*)", line) for line in config) if m]


def rule_matches(criteria, window, parents):
    """The criteria of generate.py's rule_criteria against a window of a simplified tree."""
    key, _, value = criteria.partition("=")
    value = value.strip('"')
    if key in ("all", "floating", "tiling"):
        # Whether a window floats changes while i3 manages it again (dialogs float first, a rule may change it).
        return True
    if key == "class":
        return re.search(value, window["window class"] or "") is not None
    if key == "title":
        return re.search(value, window["window title"] or window["name"] or "") is not None
    if key == "window_type":
        return window["window_type"] == value
    return True


def excuse(step, case, found, i3_tree=None, ri3_tree=None, at=None, i3_before=None):
    """Why a step may end differently altogether, None if it must not. The case is over then: later steps start from
    different trees. `at` is the step's index in the case, `i3_before` i3's tree before it."""
    if not step:
        return None
    if i3_tree is not None and has_value(i3_tree, "percent", NOT_A_NUMBER):
        return "i3's share of a container is not a number, so get_tree has no value for it (yajl refuses it, i3/src/ipc.c:413-418)"
    if i3_tree is not None and workspace_on_internal_output(i3_tree):
        return "i3 made a workspace on its internal output: the focus was in the scratchpad, and workspace_get takes the focused container's output (i3/src/workspace.c:143-146)"
    if i3_tree is not None and broken_focus(i3_tree):
        return "i3's tree lost a container: a focus list names one that is not a child (move container to the mark of a workspace, con_move_to_target, i3/src/con.c:1520-1533)"
    at = len(case["steps"]) if at is None else at
    before = case["steps"][:at]
    command = step[1] if step[0] == "command" else ""
    fields = {d.field for d in found}
    if (fields == {"scratchpad_state"} and len(found) == 1 and "__i3_scratch/" in found[0].where
            and i3_tree and ri3_tree and (move := re.match(r"^\[.+?\] move (left|right|up|down)(?:,|$)", command))):
        # A move succeeds only when the new rectangle overlaps a real output.
        dx, dy = {"left": (-10, 0), "right": (10, 0), "up": (0, -10), "down": (0, 10)}[move[1]]

        def movement(tree):
            fc, parents = node_at(tree, found[0].where)
            if not fc or fc["type"] != "floating_con" or len(parents[-1]["floating_nodes"]) != 1:
                return None
            x, y, w, h = fc["rect"]
            if fc["scratchpad_state"] == "fresh":
                x, y = x + dx, y + dy
            reached = any(x < a + width and x + w > a and y < b + height and y + h > b
                          for a, b, width, height in output_rects(tree))
            if reached == (fc["scratchpad_state"] == "changed"):
                return (x - dx + w // 2, y - dy + h // 2), (w, h)

        a, b = movement(i3_tree), movement(ri3_tree)
        if a and b and {found[0].i3, found[0].ri3} == {"fresh", "changed"}:
            if not case.get("x11") and a[0] == b[0] and a[1] != b[1]:
                return ("the Wayland and X11 scratchpad windows have different initial sizes, so only one moved onto "
                        "an output and became changed (i3/src/floating.c:755-769)")
            old = next(n["rect"][2:] for n in i3_tree["nodes"] if n["name"] == "__i3")
            new = tuple(math.lcm(*(r[i] for r in output_rects(i3_tree))) for i in (2, 3))
            if old != new and a[0] == tuple(v // 2 for v in old) and b[0] == tuple(v // 2 for v in new):
                return ("i3 updates outputs on root ConfigureNotify without updating the scratchpad resolution "
                        "(i3/src/handlers.c:1196 vs 470-472), leaving its center on a different monitor")
    if step[0] == "open" and i3_before and fields == {"percent"} and len(found) == 2:
        # The second child starts at 1/2, then gets the requested pixels
        # divided by the width the workspace had when the rule ran.
        node, parents = node_at(i3_tree, found[-1].where)
        ws = workspace_in(parents)
        if node and ws and not ws["fullscreen_mode"] and len(ws["nodes"]) == 2 and node is ws["nodes"][1]:
            old, _ = node_at(i3_before, path_of(i3_tree, ws))
            if old and old["rect"][2] != ws["rect"][2] and old["rect"][2] and ws["rect"][2]:
                for criteria, rule in rules(case, at):
                    match = re.fullmatch(r"resize set (\d+) \d+", rule)
                    if match and rule_matches(criteria, node, parents):
                        width = int(match[1])
                        if all(math.isclose(v, .5 + width / r["rect"][2])
                               for v, r in [(found[-1].i3, old), (found[-1].ri3, ws)]):
                            return ("i3 uses the hidden workspace's old width for resize set before applying gaps "
                                    "(i3/src/commands.c:611, manage.c:588-608)")
    if step[0] == "open" and step[1].get("transient") and i3_tree and ri3_tree:
        name, parent = step[1]["name"], title_of(case, at, step[1]["transient"])
        before = i3_before or i3_tree
        homes = {(workspace_in(p) or {}).get("name") for w, p in windows(before) if w["name"] == parent}
        if homes - {None, "__i3_scratch", focused_workspace(before)}:
            return "a dialog opens on the workspace of its window, in i3 on the one the user is on"
        if fields <= set(LAYOUT) and centered_over_parent(i3_tree, ri3_tree, name, parent, found):
            return "a dialog without a position is centered over its window, in i3 over the workspace (i3/src/floating.c:372-381 centers only over WM_CLIENT_LEADER)"
    if step[0] == "open" and i3_tree and ri3_tree and fields <= set(LAYOUT) and fitted_onto_output(i3_tree, ri3_tree, found):
        return ("ri3 fits a new floating window that sticks out of its workspace onto it, i3 keeps it where it asked to "
                "be while its middle is on the output (i3/src/floating.c:368-405)")
    if (i3_before and i3_tree and ri3_tree and fields == {"rect"}
            and re.search(r"\b(floating (toggle|enable)|scratchpad show)(?:$|;)", command)):
        # When a tiled dialog floats again the parent still has its old size
        # at placement time, before the next layout.
        for action in case["steps"][:at]:
            if action[0] != "open" or not action[1].get("transient"):
                continue
            name = title_of(case, at, action[1]["name"])
            parent = title_of(case, at, action[1]["transient"])
            if centered_over_parent(i3_tree, ri3_tree, name, parent, found, i3_before):
                return "ri3 centers the floating dialog over its parent, i3 over the workspace (i3/src/floating.c:372-381)"
    if fields <= set(LAYOUT) and i3_tree is not None and centered_on_nothing(i3_tree, found):
        return "i3 centers a floating window on a workspace it has not laid out yet around (0, 0): it has no rectangle with a set default_orientation (i3/src/workspace.c:59-70, floating.c:381), and manage.c:601-608 lays it out only afterwards"
    if re.search(r"\].*resize set.*(ppt|\b0\b)|\].*resize set (width|height) ", command):
        return "resize set for several windows: i3 keeps what it computed for a floating one for the next ones (i3/src/commands.c:639-646)"
    if found[0].field == "reply" and "Invalid match: regular expression" in str(found[0].ri3):
        return "criteria with an invalid pattern: i3 leaves the pattern out and takes every window, ri3 refuses"
    if found[0].field == "reply" and "Invalid match:" in str(found[0].ri3) and re.search(
        r"\b(unmark|layout toggle|scratchpad show)\b|\]\s*focus(\s+workspace)?\s*($|[;,])", command
    ):
        return "i3's cmd_unmark, cmd_layout_toggle, cmd_scratchpad_show and cmd_focus (also `focus workspace`) do not check criteria (no HANDLE_EMPTY_MATCH, i3/src/commands.c:967, 1628, 1939, 1431)"
    if re.search(r"(^|[];,]) *output ", command):
        return "ri3 has the command `output`"
    if fields == {"gaps"} and assigned_by_number_with_output(case, at, found):
        return ("i3 gives a workspace with a number the gaps of the last line for that number, which a `workspace N "
                "output` line has none of (gaps_for_workspace, i3/src/gaps.c:128-137)")
    if re.search(r"\bkill client\b", command) and killed_with_its_client(case, at, i3_before, i3_tree, ri3_tree):
        return ("i3's `kill client` only asks the one window to close when it supports WM_DELETE_WINDOW (x_window_kill, "
                "i3/src/x.c:328-358), its other windows stay; ri3 ends the whole client, as KILL_CLIENT means (i3/include/data.h:71-75)")
    if len(case["outputs"]) > 1 and re.search(r"\b(workspace|output) (next|prev)\b", command):
        return "which output follows which in the tree is up to the hardware"
    if step[0] == "restart":
        reason = restart_excuse(case, found, i3_tree, ri3_tree, at)
        if reason:
            return reason
    if (
        len(case["outputs"]) > 1
        and any(s[0] == "restart" for s in case["steps"][: at + 1])
        and fields <= set(LAYOUT)
        and i3_tree is not None
        and clamped_by_screen(found, i3_tree)
    ):
        return "i3's tree_restore calls floating_check_size before the outputs are known, against the X screen (i3/src/main.c:926, 947; floating.c:23-25)"
    if (
        i3_tree is not None
        and ri3_tree is not None
        and all(d.field == "focus" and d.where.endswith("/content") for d in found)
        and i3_content_focus_hidden(i3_tree, ri3_tree)
    ):
        return "i3 leaves a hidden workspace first in its output's focus: con_activate on another output (i3/src/con.c:1281-1285), or a renamed one attached again (commands.c:2155-2157)"
    if (
        re.search(r"\bfloating (disable|toggle)\b", command)
        and i3_tree is not None
        and ri3_tree is not None
        and all(d.field == "focus" and sorted(d.i3) == sorted(d.ri3) for d in found)
        and all(node_at(i3_tree, d.where)[0] and holds_focus(node_at(i3_tree, d.where)[0], d.i3[0]) for d in found)
    ):
        return "X11 gave the window that stopped floating the input focus again and i3 put it first in the focus order (handle_focus_in, i3/src/handlers.c:1062); otherwise it stays last, where _con_attach puts it (i3/src/con.c)"
    if (
        re.search(r"\brename workspace\b", command)
        and all(d.field == "focus" and d.where.endswith("/content") and sorted(d.i3) == sorted(d.ri3) for d in found)
    ) or re.search(r"\brename workspace\b[^;,]*[;,]\s*\S", command):
        return "i3 attaches a renamed workspace again at the end of its output's focus order (i3/src/commands.c:2155-2157), which the next commands of the line take for the shown one"
    if (i3_tree and ri3_tree and re.search(r"(^|;) *move (left|right|up|down)( \d+( px| ppt)?)?$", command)
            and fields <= {"floating_nodes", "focus", "focused"} and "floating_nodes" in fields):
        # The same window ended at the same place but on different outputs.
        def focused_float(tree):
            return next(((w["name"], f["rect"]) for w, p in windows(tree) if w["focused"]
                         for f in p if f["type"] == "floating_con"), None)
        target = focused_float(i3_tree)
        if target and target == focused_float(ri3_tree) and i3_takes_last_output(target[1], output_rects(i3_tree)):
            return "i3 takes the last output a moved window touches when its center is offscreen (i3/src/randr.c:205)"
    if len(case["outputs"]) > 1 and i3_tree is not None and ri3_tree is not None and (
        (step[0] == "open" and "pos" in step[1]) or re.search(r"\bmove (absolute )?position\b|\bfloating (enable|toggle)\b", command)
    ) and fields <= {"rect", "deco_rect", "window_rect", "floating_nodes", "focus", "focused"}:
        outputs = output_rects(i3_tree)
        rects = [d.i3 for d in found if d.field == "rect"] + [d.ri3 for d in found if d.field == "rect"]
        if step[0] == "open":
            rects.append((*step[1]["pos"], *step[1]["size"]))
        for tree in (i3_tree, ri3_tree):
            rects += [f["rect"] for w, p in windows(tree) for f in p if f["type"] == "floating_con"]
            rects += [w["geometry"] for w, _ in windows(tree)]
        if any(i3_takes_last_output(r, outputs) for r in rects):
            return "i3's output_containing_rect takes the last output a window touches, not the one with most of it (i3/src/randr.c:205)"
    if (
        step[0] == "fullscreen"
        and step[2] is False
        and not case.get("x11")
        and any(d.field == "fullscreen_mode" and d.i3 == 0 and d.ri3 in (1, 2) for d in found)
        and fields <= {*LAYOUT, "fullscreen_mode"}
        and (
            any(s[0] == "command" and "fullscreen" in s[1] for s in before)
            or any("fullscreen" in command for _, command in rules(case, at))
        )
    ):
        return "on Wayland, a window that did not ask for fullscreen cannot end command-triggered fullscreen (AppFullscreen)"
    if (
        re.search(r"\bresize (grow|shrink|set)\b", command)
        and i3_tree is not None
        and fields <= {"reply", "percent", *LAYOUT}
        and all(d.field == "reply" or not laid_out(i3_tree, d.where) for d in found)
    ):
        return "a resize in pixels starts from the rectangles i3 had when it last laid out a container that is hidden now (i3/src/commands.c:611, resize.c:131-163)"
    if re.search(r"\bmove workspace to output\b", command) and fields <= {"focus", "focused"}:
        i3_focused = [d.where for d in found if d.field == "focused" and d.i3 and not d.ri3]
        ri3_focused = [d.where for d in found if d.field == "focused" and d.ri3 and not d.i3]
        if len(i3_focused) == 1 and len(ri3_focused) == 1 and any(s[0] == "command" and "sticky" in s[1] for s in before):
            return "i3's workspace_move_to_output attaches a workspace that is still CF_OUTPUT, so workspace_show takes the wrong one as the old one when pushing sticky windows (i3/src/workspace.c:447-452, 1113-1133)"
    if (
        re.search(r"\bfocus (up|down|left|right)\b", command)
        and i3_tree is not None
        and stale_workspaces(i3_tree)
        and fields <= {"focus", "focused"}
    ):
        return "i3's get_tree_next_workspace finds the output by the workspace's rectangle, which is stale under fullscreen (i3/src/tree.c:477-480)"
    if re.search(r"\bfocus output\b", command) and any(s[0] == "command" and re.search(r"\].*focus output\b", s[1]) for s in before):
        return "i3's cmd_focus_output keeps the output names of a command whose criteria matched nothing for the next one (static `names`, i3/src/commands.c:1749, 1762-1764)"
    if (
        step[0] == "open"
        and len(found) == 1
        and found[0].field == "events"
        and not events([e.replace("window move container=None", f"window move container={step[1]['name']}") for e in found[0].i3], found[0].ri3)
    ):
        return "i3 sends window::move for an assigned output before the container has its window (i3/src/manage.c:355, 392)"
    return None


FAKE_OUTPUTS_ONE_BY_ONE = ("i3's fake-outputs makes the outputs and their workspaces one after the other (i3/src/fake_outputs.c:"
                           "80-81); with RandR, as on real hardware, all outputs are there before any gets a workspace "
                           "(randr.c:1004-1061), which ri3 does: a workspace assigned to a later output starts there")


def assigned_to_a_later_output(case):
    return len(case["outputs"]) > 1 and any(re.match(r"workspace .* output .*\{out[1-9]\}", line) for line in case["config"])


def assigned_by_number_with_output(case, at, found):
    """Whether every workspace whose gaps differ has a name that is not its number, which has a `gaps` line and an
    `output` line after it in the config."""
    config = [line for line in case["config"]] + [line for s in case["steps"][:at + 1] if s[0] == "reload" for line in s[1]]
    for d in found:
        name = d.where.rsplit("/", 1)[-1]
        number = re.match(r"(\d+)", name)
        if not number or name == number.group(1):
            return False
        lines = [i for i, line in enumerate(config) if re.match(rf'workspace "?{number.group(1)}"? ', line)]
        gaps = [i for i in lines if " gaps " in config[i]]
        output = [i for i in lines if " output " in config[i]]
        if not gaps or not output or max(output) < min(gaps):
            return False
    return True


def clients(case, at):
    """The windows of the case by the app they belong to, as `Session.client_for` makes them: a dialog is in its window's
    connection (also when that window was closed before, which only makes the groups larger)."""
    group = {}
    for step in case["steps"][:at]:
        if step[0] == "open":
            name, parent = step[1]["name"], step[1].get("transient")
            group[name] = group.get(parent, name) if parent in group else name
    apps = collections.defaultdict(set)
    for name, app in group.items():
        apps[app].add(name)
    return {name: apps[app] for name, app in group.items()}


def killed_with_its_client(case, at, i3_before, i3_tree, ri3_tree):
    """Whether ri3 lacks only windows of the apps whose window i3 closed in this step (`kill client`)."""
    if i3_before is None or i3_tree is None or ri3_tree is None:
        return False
    titles = {name: title_of(case, at + 1, name) for name in clients(case, at)}
    names = {title: name for name, title in titles.items()}

    def present(tree):
        return {names.get(w["name"], w["name"]) for w, _ in windows(tree)}

    i3_now, ri3_now = present(i3_tree), present(ri3_tree)
    closed = present(i3_before) - i3_now
    missing = i3_now - ri3_now
    same_app = set().union(*(clients(case, at).get(name, {name}) for name in closed)) if closed else set()
    return bool(missing) and not ri3_now - i3_now and missing <= same_app


def has_value(tree, field, value):
    return tree.get(field) == value or any(has_value(c, field, value) for c in tree["nodes"] + tree["floating_nodes"])


def holds_focus(node, index):
    """Whether the child at `index` of `node` has the focused container in it."""
    children = node["nodes"] + node["floating_nodes"]
    def focused(n):
        return n["focused"] or any(focused(c) for c in n["nodes"] + n["floating_nodes"])
    return isinstance(index, int) and index < len(children) and focused(children[index])


def workspace_on_internal_output(tree):
    internal = next((o for o in tree["nodes"] if o["name"] == "__i3"), None)
    return bool(internal) and any(ws["name"] != "__i3_scratch" for content in internal["nodes"] for ws in content["nodes"])


def broken_focus(tree):
    """Whether a focus list of the simplified tree names a container that is not a child ("?")."""
    return "?" in tree["focus"] or any(broken_focus(c) for c in tree["nodes"] + tree["floating_nodes"])


def node_at(tree, where):
    """The node at `where` (as `trees` names it) and its parents, or (None, [])."""
    def find(node, parents, at):
        at = f"{at}/{node['name'] or node['layout'] or node['type']}"
        if at == where:
            return node, parents
        if not where.startswith(at + "/"):
            return None
        for child in node["nodes"] + node["floating_nodes"]:
            found = find(child, [*parents, node], at)
            if found:
                return found
        return None
    return find(tree, [], "") or (None, [])


def has_children(tree, where):
    node, _ = node_at(tree, where) if tree else (None, [])
    return bool(node and (node["nodes"] or node["floating_nodes"]))


def laid_out(tree, where):
    """Whether i3 lays out the container at `where` (see `same_tree`): on a shown workspace, not behind fullscreen."""
    node, parents = node_at(tree, where)
    if node is None:
        return True
    shown = all(p["fullscreen_mode"] for p in [*parents, node] if p["type"] == "workspace")
    return shown and not covered_by_fullscreen(node, parents)


def path_of(tree, target, where=""):
    """Where `target` is in `tree`, as `trees` names it."""
    where = f"{where}/{tree['name'] or tree['layout'] or tree['type']}"
    if tree is target:
        return where
    for child in tree["nodes"] + tree["floating_nodes"]:
        found = path_of(child, target, where)
        if found:
            return found
    return None


def fitted_onto_output(i3_tree, ri3_tree, found):
    """Whether the differences are those of new floating windows that stick out of their workspace in i3 and that ri3
    fit onto it (`floating_fit_output`): only where those floating containers are differs, and in ri3 they are inside
    their workspace."""
    homes = []
    for d in found:
        node, parents = node_at(i3_tree, d.where)
        if d.field != "rect" or not node or node["type"] != "floating_con":
            continue
        ws = workspace_in(parents)
        other = ws and counterpart(i3_tree, ri3_tree, ws)
        if other and not rect_inside(d.i3, ws["rect"]) and rect_inside(d.ri3, other["rect"]):
            homes.append(d.where)
    return bool(homes) and all(any(d.where == h or d.where.startswith(h + "/") for h in homes) for d in found)


def centered_over_parent(i3_tree, ri3_tree, name, parent, found, before=None):
    """Whether the differences are those of a new dialog that ri3 put in the middle of its window (floating_home), i3 in
    the middle of the workspace: only where the dialog is differs, and in ri3 its middle is on its window. (Where
    exactly depends on how large the window was then: the dialog may have taken an empty container from it.) Titles
    can repeat (`title` steps), so every window with them is tried."""
    owners = [w for w, _ in windows(before or ri3_tree) if w["name"] == parent]
    for _, i3_parents in [(w, p) for w, p in windows(i3_tree) if w["name"] == name]:
        i3_fc = next((p for p in reversed(i3_parents) if p["type"] == "floating_con"), None)
        fc = i3_fc and counterpart(i3_tree, ri3_tree, i3_fc)
        if not fc:
            continue
        home = path_of(i3_tree, i3_fc)
        if any(d.where != home and not d.where.startswith(home + "/") for d in found):
            continue
        if any(d.field == "rect" and d.i3[2:] != d.ri3[2:] for d in found):
            continue
        x, y, w, h = fc["rect"]
        # A for_window resize keeps the top left corner. The difference
        # between the two centers survives even if the new middle moved.
        if fc["rect"] != i3_fc["rect"] and fc["rect"][2:] == i3_fc["rect"][2:]:
            dx, dy = x - i3_fc["rect"][0], y - i3_fc["rect"][1]
            for owner in owners:
                ox, oy, ow, oh = owner["rect"]
                sx, sy, sw, sh = workspace_in(i3_parents)["rect"]
                if (dx, dy) == (ox + ow // 2 - sx - sw // 2, oy + oh // 2 - sy - sh // 2):
                    return True
        if not before and any(contains(owner["rect"], x + w // 2, y + h // 2) for owner in owners):
            return True
    return False


HIDDEN_REMAP = ("i3 lays out a hidden fullscreen window with workspace gaps (manage.c:601-608), then reparents "
                "it there on withdrawal (tree.c:231). Both remaps report exactly their previous rectangles.")


def hidden_fullscreen_rects(name, i3_tree, ri3_tree):
    """Only a hidden fullscreen window whose frame already differed before withdrawal."""
    rects = []
    for tree in (i3_tree, ri3_tree):
        matches = [w["rect"] for w, p in windows(tree) if w["name"] == name and w["fullscreen_mode"] == 1
                   and not workspace_in(p)["fullscreen_mode"]]
        if len(matches) != 1:
            return None
        rects.append(matches[0])
    return tuple(rects) if rects[0] != rects[1] and rects[1] in output_rects(ri3_tree) else None


def latent(i3_tree, ri3_tree, step=None, before=None):
    """Recognize hidden geometry differences before showing or moving the window obscures their cause."""
    def center(rect):
        x, y, w, h = rect
        return x + w // 2, y + h // 2

    for window, parents in windows(i3_tree):
        fc = next((p for p in reversed(parents) if p["type"] == "floating_con"), None)
        if not fc:
            continue
        other = counterpart(i3_tree, ri3_tree, fc)
        ws = workspace_in(parents)
        if (other and before and step and ws and fc["rect"] != other["rect"]
                and (not ws["fullscreen_mode"] or ws["name"] == "__i3_scratch")):
            old, _ = node_at(before, path_of(i3_tree, ws))
            if step[0] == "open" and old and fc["rect"][2:] == other["rect"][2:]:
                peer = counterpart(i3_tree, ri3_tree, ws)
                if (peer and has_output_fullscreen(ws) and center(fc["rect"]) == center(ws["rect"])
                        and center(other["rect"]) == center(peer["rect"]) and center(peer["rect"]) != center(ws["rect"])):
                    return ("i3 lays out hidden fullscreen workspaces with gaps (i3/src/manage.c:601-608), "
                            "unlike the fullscreen shortcut (i3/src/render.c:347-353)")
                if center(fc["rect"]) == center(old["rect"]) and center(other["rect"]) == center(ws["rect"]) and center(old["rect"]) != center(ws["rect"]):
                    return ("i3 centers on the hidden workspace before updating its gaps "
                            "(i3/src/floating.c:381, manage.c:601-608)")
            if step[0] == "command" and ws["name"] == "__i3_scratch" and len(output_rects(i3_tree)) == 1:
                match = re.fullmatch(r"\[all floating\] resize set (\d+) ppt (\d+)", step[1])
                if match and sum(floats(w, p) for w, p in windows(i3_tree)) > 1:
                    width = output_rects(i3_tree)[0][2]
                    expected = int(width * (int(match[1]) / 100))
                    if (other["rect"][2:] == (expected, int(match[2])) and fc["rect"][3] == int(match[2])
                            and fc["rect"][:2] == other["rect"][:2] and expected > 100
                            and fc["rect"][2] == width + 2 * window["current_border_width"]):
                        return "i3 reuses the first window's pixel width as a percentage (i3/src/commands.c:639-646)"
        if (window["_transient"] and other and ws and (not ws["fullscreen_mode"] or ws["name"] == "__i3_scratch")
                and fc["rect"] != other["rect"] and fc["rect"][2:] == other["rect"][2:]):
            # A for_window rule can move the dialog offscreen before we compare it.
            owner = next((w for w, _ in windows(i3_tree) if w["_id"] == window["_transient"]), None)
            # The scratchpad scales the wrapper to its virtual output.
            # Its child still has the frame from before the move.
            a, b = fc, other
            if ws["name"] == "__i3_scratch" and len(other["nodes"]) == 1:
                a, b = window, other["nodes"][0]
            if owner and center(b["rect"]) == center(owner["rect"]) and center(a["rect"]) in map(center, output_rects(i3_tree)):
                return "a hidden dialog was centered over its parent, i3 centers over the workspace without WM_CLIENT_LEADER (i3/src/floating.c:372-381)"
        if at_a_corner(fc["rect"], i3_tree) and other is not None and other["rect"] != fc["rect"]:
            return "i3 centers a floating window on a workspace it has not laid out yet around (0, 0): it has no rectangle with a set default_orientation (i3/src/workspace.c:59-70, floating.c:381), and manage.c:601-608 lays it out only afterwards"
    return None


def centered_on_nothing(i3_tree, found):
    """Whether everything that differs is in floating containers that i3 has with their middle at an output's corner
    (see `at_a_corner`; it shows only once their workspace is, so not necessarily when the window opened)."""
    for d in found:
        node, parents = node_at(i3_tree, d.where)
        fc = next((p for p in reversed([*parents, node]) if p and p["type"] == "floating_con"), None)
        if not fc:
            return False
        if not at_a_corner(fc["rect"], i3_tree):
            return False
    return bool(found)


def at_a_corner(rect, tree):
    """Whether the middle of `rect` is at the top left corner of an output: where i3 centers a window on a rectangle
    (0, 0, 0, 0), also after floating_fix_coordinates moved it to another output at the same relative place."""
    x, y, w, h = rect
    return any(abs(x + w // 2 - ox) <= 1 and abs(y + h // 2 - oy) <= 1 for ox, oy, _, _ in output_rects(tree))


def counterpart(tree, other, target):
    """The node of `other` where `target` is in `tree` (both have the same shape there)."""
    if tree is target:
        return other
    for field in ("nodes", "floating_nodes"):
        for a, b in zip(tree[field], other[field]):
            found = counterpart(a, b, target)
            if found:
                return found
    return None


def clamped_by_screen(found, tree):
    """Whether i3's windows are smaller only because the X screen was their limit (see the reason above)."""
    outputs = output_rects(tree)
    width, height = max(x + w for x, _, w, _ in outputs), max(y + h for _, y, _, h in outputs)
    smaller = [d for d in found if d.field == "rect" and (d.i3[2] < d.ri3[2] or d.i3[3] < d.ri3[3])]
    return bool(smaller) and all(d.i3[2] <= width + 20 or d.i3[3] <= height + 20 for d in smaller)


def restart_excuse(case, found, i3_tree, ri3_tree, at):
    """i3 restarts by starting anew and managing the windows again, ri3 keeps its tree. Differences that one of the
    reasons below explains are taken out one after the other; the step is excused if none are left."""
    reasons = []

    def take(reason, which):
        nonlocal found
        taken = [d for d in found if which(d)]
        if taken:
            found = [d for d in found if d not in taken]
            reasons.append(reason)

    if (len(case["outputs"]) > 1 and i3_tree and ri3_tree and any(d.field == "name" for d in found)
            and all(d.where.startswith("/root") for d in found)
            and any(d.where == "/root" and d.field == "focus" for d in found)):
        # Startup activation raises the new focus. Undo only that raise,
        # then compare all the windows and their geometry in matching order.
        reordered = copy.deepcopy(i3_tree)
        for w, parents in windows(reordered):
            if not w["focused"] or not floats(w, parents):
                continue
            ws = workspace_in(parents)
            other = counterpart(reordered, ri3_tree, ws)
            if not other or len(ws["floating_nodes"]) != len(other["floating_nodes"]):
                continue
            stack = ws["floating_nodes"]
            if not stack or parents[-1] is not stack[-1]:
                continue
            names = [descend_focused(fc)["name"] for fc in other["floating_nodes"]]
            if names.count(w["name"]) == 1 and names[-1] != w["name"]:
                stack.insert(names.index(w["name"]), stack.pop())
                found = trees(reordered, ri3_tree)
                reasons.append("i3 raises the newly focused window on restart (i3/src/main.c:1005, con.c:292-294)")
    # load_layout.c sets num_marks to 0 at every "marks" key, also at those of the children, before json_end_map of
    # the container applies its pending marks (i3/src/load_layout.c:167-176, 293-296).
    take("i3 loses the marks of a container with children when it restarts (i3/src/load_layout.c:293-296)",
         lambda d: d.field == "marks" and d.i3 == [] and d.ri3 and has_children(i3_tree, d.where))
    if i3_tree and ri3_tree and any(w["fullscreen_mode"] == 2 for w, _ in windows(i3_tree)):
        # The global one covers even a different workspace's local fullscreen.
        take("i3 toggles off a local fullscreen under a global one when managing it again "
             "(i3/src/manage.c:404-418, con.c:649-651)",
             lambda d: d.field == "fullscreen_mode" and d.i3 == 0 and d.ri3 == 1
             and (node_at(ri3_tree, d.where)[0] or {}).get("window"))
    if case.get("x11"):
        take("i3 reads the urgency hint of a window again when it manages it after a restart (i3/src/manage.c:216, 678)",
             lambda d: d.field == "urgent" and d.i3 and not d.ri3)
    take("i3 sets the urgency of a window it manages after a restart from its hint alone (i3/src/manage.c:678)",
         lambda d: d.field == "urgent" and not d.i3 and d.ri3)
    if len(case["outputs"]) > 1 and i3_tree is not None:
        clamped = [d for d in found if d.field in LAYOUT]
        if clamped and clamped_by_screen(clamped, i3_tree):
            take("i3's tree_restore calls floating_check_size before the outputs are known, against the X screen (i3/src/main.c:926, 947; floating.c:23-25)",
                 lambda d: d.field in LAYOUT)
    take("ri3 keeps the binding mode across a restart (tests/e2e/restart.sh checks it), i3 starts anew in the default one",
         lambda d: d.field == "mode" and d.i3 == "default")
    if found and i3_tree is not None and ri3_tree is not None and floats_again(case, at, i3_tree, ri3_tree):
        take("i3 floats a window that floats by itself (a fixed size, a dialog) again when it manages it after a restart, "
             "also when the user had tiled it (i3/src/manage.c:463-474, 528-533)", lambda d: True)
    windows_now = [w for tree in (i3_tree, ri3_tree) if tree for w in windows(tree)]
    if found and any(rule_matches(criteria, w, p) for criteria, _ in rules(case, at) for w, p in windows_now):
        take("i3 runs the for_window rules again for the windows it manages after a restart (i3/src/manage.c:588, 746)",
             lambda d: True)
    fields = {d.field for d in found}
    if len(found) == 1 and fields == {"focus"} and found[0].i3 == [0, *found[0].ri3[:-1]] and found[0].ri3[-1:] == [0]:
        ws, _ = node_at(i3_tree, found[0].where)
        if ws and ws["type"] == "workspace" and len(ws["nodes"]) == 1 and ws["floating_nodes"]:
            leaf = descend_focused(ws)
            if leaf["focused"] and ws["nodes"][0]["nodes"]:
                take("i3 activates the focused window on startup, rebuilding its ancestors' focus order "
                     "(i3/src/main.c:1005, con.c:255-260)", lambda d: True)
    if found and all(d.field == "focus" and d.i3[:1] == d.ri3[:1] for d in found):
        take("i3's manage_window puts a window it swallows behind a fullscreen one second in focus (i3/src/manage.c:446-458)",
             lambda d: True)
    elif found and fields <= {"focus", "focused"}:
        ri3_focused = [d.where for d in found if d.field == "focused" and d.ri3 and not d.i3]
        i3_focused = [d.where for d in found if d.field == "focused" and d.i3 and not d.ri3]
        if len(ri3_focused) == 1 and len(i3_focused) == 1 and i3_focused[0].startswith(ri3_focused[0] + "/"):
            take("after a restart i3 focuses a window, not the container that was focused (con_descend_focused, i3/src/main.c:1005)",
                 lambda d: True)
        elif len(case["outputs"]) > 1 and any(d.where == "/root" and d.field == "focus" for d in found):
            take("after a restart i3 focuses the output with the pointer (i3/src/main.c:990-1005)", lambda d: True)
    return "; ".join(reasons) if reasons and not found else None


def floats_again(case, at, i3_tree, ri3_tree):
    """Whether a window that floats by itself floats in i3 and is tiled in ri3."""
    automatic = {step[1]["name"] for step in case["steps"][:at] if step[0] == "open" and (
        step[1].get("fixed") or step[1].get("transient") or step[1].get("type") in ("dialog", "utility", "toolbar", "splash"))}
    automatic = {title_of(case, at, name) for name in automatic}

    def floating(tree):
        return {w["name"] for w, parents in windows(tree) if floats(w, parents)}

    def tiled(tree):
        return {w["name"] for w, parents in windows(tree) if not floats(w, parents)}
    return bool(automatic & floating(i3_tree) & tiled(ri3_tree))


def trees(i3, ri3):
    """The differences between two simplified trees that nothing explains."""
    found = []

    def walk(a, b, parents, other_parents, where):
        label = a["name"] or a["layout"] or a["type"]
        where = f"{where}/{label}"
        for field in a:
            if field in ("nodes", "floating_nodes") or field.startswith("_") or a[field] == b[field]:
                continue
            if field == "percent" and all(isinstance(v, float) for v in (a[field], b[field])) and abs(a[field] - b[field]) < 1e-6:
                continue
            reason = same_tree(a, b, field, parents, other_parents)
            if reason:
                USED[reason] += 1
            else:
                found.append(Difference(where, field, a[field], b[field]))
        for field in ("nodes", "floating_nodes"):
            if len(a[field]) != len(b[field]):
                found.append(Difference(where, field, shape(a), shape(b)))
                continue
            for x, y in zip(a[field], b[field]):
                walk(x, y, [*parents, a], [*other_parents, b], where)
    walk(i3, ri3, [], [], "")
    return found


def shape(node):
    """H[a b T[c d]] like in i3's own tests, floating windows in F[]."""
    inner = " ".join([shape(c) for c in node["nodes"]] + [f"F[{' '.join(shape(g) for g in c['nodes'])}]" for c in node["floating_nodes"]])
    letter = {"splith": "H", "splitv": "V", "tabbed": "T", "stacked": "S"}.get(node["layout"], "")
    if node["window"]:
        return f"{node['name']}{'*' if node['focused'] else ''}"
    if node["type"] == "workspace":
        return f"{node['name']}{'*' if node['focused'] else ''}:{letter}[{inner}]"
    return f"{letter}[{inner}]{'*' if node['focused'] else ''}" if letter else inner


def picture(tree):
    """All workspaces with windows, for people."""
    found = []

    def walk(node):
        if node["type"] == "workspace":
            found.append(shape(node))
        else:
            for child in node["nodes"] + node["floating_nodes"]:
                walk(child)
    walk(tree)
    return "  ".join(found)


def replies(i3, ri3):
    """Command replies: whether each operation worked and what the error says."""
    def text(error):
        # i3 repeats what it could not parse, ri3 does not; and containers have other numbers.
        error = re.sub(r"Failed to parse .* into a", "Failed to parse the argument into a", error)
        error = re.sub(r"\(child \w+ would", "(child would", error)
        # i3 divides by zero on an unrendered 0px container behind global fullscreen, printing "-inf".
        error = re.sub(r"Not resizing, already at minimum size \(child would end up with a size of -inf", "Not resizing, container would end with less than 1px", error)
        # Each has its own outputs, and ri3 extends the grammar.
        error = re.sub(r"fake-(\d)|HEADLESS-(\d)", "an output", error)
        return error.replace(", 'output'", "").replace(", 'input', 'primary_selection'", "").replace(", 'shortcuts_inhibitor'", "").replace(", 'global'", "")

    def short(reply):
        kept = ("success", "parse_error", "error", "errorposition", "input")
        return [{k: text(v) if k in ("error", "input") else v for k, v in r.items() if k in kept and not (
            k == "errorposition" and text(r["input"]) != r["input"])} for r in reply]
    a, b = short(i3), short(ri3)
    return [] if a == b else [Difference("reply", "reply", a, b)]


def event_line(kind, event, names):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    line = [kind, event.get("change", "")]
    for key in ("container", "current", "old"):
        node = event.get(key)
        if node is not None:
            line.append(f"{key}={rename(node['name'], names) if isinstance(node.get('name'), str) else node.get('name')}")
    return " ".join(line)


def focus_is_covered(tree):
    """The focused window is behind a fullscreen one: i3 does not give it the keyboard then, and sends no event."""
    def walk(node, fullscreen):
        fullscreen = fullscreen or (node["fullscreen_mode"] and node["type"] != "workspace")
        if node["focused"]:
            return not fullscreen
        return any(walk(c, fullscreen) for c in node["nodes"] + node["floating_nodes"])

    def covering(node):
        return node["type"] in ("con", "floating_con") and node["fullscreen_mode"] or any(covering(c) for c in node["nodes"] + node["floating_nodes"])
    return covering(tree) and walk(tree, False)


def any_window_focused(tree):
    if tree["focused"] and tree["window"]:
        return True
    return any(any_window_focused(c) for c in tree["nodes"] + tree["floating_nodes"])


def events(i3, ri3, covered=False, window_focused=True):
    """The same events; a `window focus` may come earlier or later than others, as i3 sends it when it draws, which it does
    several times for some commands and after others."""
    def ordered(events):
        events = [e for e in events if not e.startswith("window focus") and " urgent " not in e]
        # i3 sends some twice.
        return [e for i, e in enumerate(events) if events[i - 1 : i] != [e]]
    def focused(events):
        return [e for e in events if e.startswith("window focus")][-1:]
    def urgent(events):
        # i3 announces urgency again when a window moves, and for containers around it.
        return {e for e in events if re.match(r"window urgent container=w\d", e)}
    # When a container/workspace (not a window) ends up focused, i3 can emit a transient `window focus` during
    # intermediate `tree_render()` calls (e.g. closing an empty workspace) before focusing the container.
    focus_ok = covered or focused(i3) == focused(ri3) or (not window_focused and not focused(ri3))
    same = urgent(i3) == urgent(ri3) and ordered(i3) == ordered(ri3) and focus_ok
    return [] if same else [Difference("events", "events", i3, ri3)]


def workspaces(reply, names, fixed_urgent=None, not_laid_out=()):
    """The workspace list: whether shown and focused, urgent, and where shown ones are, except for those of
    `not_laid_out` (see `not_laid_out_workspace`)."""
    names = {name: f"output{i}" for i, name in enumerate(names)}
    fixed_urgent = fixed_urgent or {}
    return [(w["num"], rename(w["name"], names), w["visible"], w["focused"],
             fixed_urgent.get(rename(w["name"], names), w["urgent"]),
             w["visible"] and rename(w["name"], names) not in not_laid_out and rect(w["rect"]), names.get(w["output"]))
            for w in reply]


def mismatched_urgent_workspaces(tree):
    """Workspaces whose urgent flag in i3 disagrees with their windows (see same_tree), with what it should be."""
    found = {}
    def walk(n):
        if n["type"] == "workspace":
            if n["urgent"] != any_urgent(n):
                found[n["name"]] = any_urgent(n)
            return
        for c in n["nodes"] + n["floating_nodes"]:
            walk(c)
    walk(tree)
    return found


def outputs(reply, names):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    return [(names[o["name"]], o["active"], o["primary"], rect(o["rect"]), o["current_workspace"]) for o in reply if o["name"] in names]
