"""What has to be the same in i3 and ri3, and the list of what may differ, with the reasons."""

import re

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
            elif field == "percent" and value is not None:
                value = round(value, 5)
            elif field == "gaps" and value:
                value = tuple(sorted(value.items()))
            out[field] = names.get(value, value) if isinstance(value, str) else value
        out["window"], out["x11"] = node.get("window_type") is not None, x11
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

def covered_by_fullscreen(node, parents):
    """Whether `node` is hidden behind a fullscreen container (so neither i3 nor ri3 draws it)."""
    if not parents:
        return False
    root = parents[0]
    def has_global(n):
        return (n["type"] in ("con", "floating_con") and n["fullscreen_mode"] == 2) or any(
            has_global(c) for c in n["nodes"] + n["floating_nodes"]
        )
    def has_output_fs(n):
        return (n["type"] in ("con", "floating_con") and n["fullscreen_mode"] == 1) or any(
            has_output_fs(c) for c in n["nodes"] + n["floating_nodes"]
        )
    in_fs = any(p["type"] in ("con", "floating_con") and p["fullscreen_mode"] for p in [*parents, node])
    if in_fs or floats(node, parents):
        return False
    if has_global(root):
        return node["type"] not in ("root", "output", "dockarea", "workspace")
    ws = next((p for p in parents if p["type"] == "workspace"), None)
    return bool(ws and has_output_fs(ws))


def same_tree(node, other, field, parents):
    """Why i3 and ri3 may differ here, None if they must not."""
    kind, mine, theirs = node["type"], node[field], other[field]
    shown = all(p["fullscreen_mode"] for p in [*parents, node] if p["type"] == "workspace")
    if (not shown or covered_by_fullscreen(node, parents)) and field in ("rect", "deco_rect", "window_rect"):
        return "i3 only lays out visible containers not behind fullscreen, so hidden ones keep stale rects"
    if field == "percent" and {mine, theirs} == {None, 1.0} and parents and len(parents[-1]["nodes"]) == 1:
        return "an only child has all the space, whether it says so or not"
    if not node["x11"] and floats(node, parents) and field in ("rect", "deco_rect", "window_rect"):
        return "a Wayland window does not say how large it would like to be; with X11 windows this is compared"
    if field == "geometry" and not node["x11"]:
        return "where a window wanted to be before it was managed: on Wayland it cannot say"
    if field == "percent" and kind == "workspace":
        return "workspaces do not share their output"
    if field == "deco_rect" and node["fullscreen_mode"] and kind != "workspace":
        return "a fullscreen container has no titlebar"
    internal = any(p["name"] == "__i3" for p in [*parents, node])
    if kind in ("root", "output", "dockarea") or (kind == "con" and parents and parents[-1]["type"] == "output"):
        if field in ("orientation", "last_split_layout", "border", "layout", "percent", "rect", "window_rect", "deco_rect"):
            return "outputs, their content and dock areas are not laid out by the user"
    if internal and field in ("rect", "deco_rect", "window_rect", "output", "orientation"):
        return "nothing is drawn on the internal output"
    if kind == "workspace" and field == "urgent":
        # i3's move-scratchpad leaves a ghost urgent flag on a workspace with no urgent children (i3/src/con.c:1340),
        # and floating_disable drops ws->urgent while an urgent child is temporarily detached (i3/src/floating.c:436).
        def any_urgent(n):
            return any(c["urgent"] or any_urgent(c) for c in n["nodes"] + n["floating_nodes"])
        if mine != any_urgent(node) and theirs == any_urgent(other):
            return "i3's workspace urgent flag disagrees with its children's urgency"
    if kind == "workspace" and field == "rect":
        # Under output or global fullscreen, i3 skips updating ws->rect (i3/src/render.c:275, 353), so a workspace
        # that had gaps changed while hidden, was created with explicit default_orientation, or moved outputs keeps
        # its stale rect in i3.
        if has_output_fullscreen(node) or (parents and has_global_fullscreen(parents[0])):
            return "i3 does not update ws->rect while fullscreen"
    if parents and parents[-1]["type"] == "floating_con" and field in ("rect", "deco_rect", "window_rect"):
        # i3's cmd_resize returns early on a failing tiling target without setting needs_tree_render, leaving an
        # already-resized floating_con's child with its old rect (inconsistent with its floating_con parent).
        if parents[-1]["rect"] != node["rect"]:
            return "i3 skipped rendering a resized floating window after a later tiling target failed to resize"
        # Floating window hidden behind a fullscreen container: i3 may transiently render it mid-command
        # (e.g. tree_close_internal during floating_enable of a fullscreen tiled window) while ri3 renders once.
        ws = next((p for p in parents if p["type"] == "workspace"), None)
        if not node["fullscreen_mode"] and ws and has_output_fullscreen(ws) and parents[-1]["rect"] != other["rect"]:
            return "floating window hidden behind fullscreen: i3 rendered it mid-command during tree_close_internal"
    if field in ("rect", "deco_rect", "window_rect"):
        # i3's render_con calls render_con(focus[0]) a second time for L_TABBED/L_STACKED containers (i3/src/render.c:207),
        # mutating child->rect in place and applying gaps.inner twice on tabbed/stacked workspaces.
        ws = next((p for p in parents if p["type"] == "workspace"), None)
        if ws and ws["layout"] in ("tabbed", "stacked") and ws["focus"]:
            focused_child = ws["nodes"][ws["focus"][0]] if ws["focus"][0] < len(ws["nodes"]) else None
            if focused_child and (node is focused_child or focused_child in parents):
                ri3_gap = other["rect"][0] - ws["rect"][0]
                if ri3_gap != 0 and node["rect"][0] - ws["rect"][0] == 2 * ri3_gap:
                    return "i3 double-insets inner gaps on the focused child of a tabbed/stacked workspace (i3/src/render.c:207)"
    return None


def floats(node, parents):
    return any(p["type"] == "floating_con" for p in [*parents, node])


def has_output_fullscreen(node):
    return (node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 1) or any(
        has_output_fullscreen(c) for c in node["nodes"] + node["floating_nodes"]
    )


def has_global_fullscreen(node):
    return (node["type"] in ("con", "floating_con") and node["fullscreen_mode"] == 2) or any(
        has_global_fullscreen(c) for c in node["nodes"] + node["floating_nodes"]
    )


def rect_inside(inner, outer):
    ix, iy, iw, ih = inner
    ox, oy, ow, oh = outer
    return iw > 0 and ih > 0 and ix >= ox and iy >= oy and ix + iw <= ox + ow and iy + ih <= oy + oh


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


def excuse(step, case, found, i3_tree=None, ri3_tree=None):
    """Why a step may end differently altogether, None if it must not. The case is over then: later steps start from
    different trees."""
    if not step:
        return None
    command = step[1] if step[0] == "command" else ""
    if step[0] == "open" and "transient" in step[1]:
        return "a dialog opens on the workspace of its window, in i3 on the one the user is on"
    if re.search(r"\].*resize set", command):
        return "resize set for several windows: i3 uses what it computed for one window for the next one too"
    if found[0].field == "reply" and "Invalid match: regular expression" in str(found[0].ri3):
        return "criteria with an invalid pattern: i3 leaves the pattern out and takes every window, ri3 refuses"
    if found[0].field == "reply" and "Invalid match:" in str(found[0].ri3) and re.search(r"\b(unmark|layout toggle)\b", command):
        return "i3's cmd_unmark / cmd_layout_toggle omit HANDLE_INVALID_MATCH so invalid criteria succeed instead of returning an error (i3/src/commands.c:967, 1628)"
    if re.search(r"(^|[];,]) *output ", command):
        return "ri3 has the command `output`"
    if len(case["outputs"]) > 1 and re.search(r"\b(workspace|output) (next|prev)\b", command):
        return "which output follows which in the tree is up to the hardware"
    if step[0] == "restart" and all(d.field == "focus" and d.i3[:1] == d.ri3[:1] for d in found):
        return "i3's manage_window scrambles focus_head behind a fullscreen window during restart (i3/src/manage.c:452)"
    if (
        step[0] == "restart"
        and case.get("x11")
        and any(d.field == "urgent" and d.i3 and not d.ri3 for d in found)
        and all(
            (d.field == "urgent" and d.i3 and not d.ri3)
            or (d.field == "focus" and d.i3[:1] == d.ri3[:1])
            for d in found
        )
    ):
        return "i3 re-reads un-cleared X11 WM_HINTS urgency on restart, resurrecting an already-acknowledged urgent flag"
    if (
        len(case["outputs"]) > 1
        and any(s[0] == "restart" for s in case["steps"])
        and all(d.field in ("rect", "deco_rect", "window_rect") for d in found)
        and any(d.field == "rect" and (d.i3[2] < d.ri3[2] or d.i3[3] < d.ri3[3]) for d in found)
    ):
        return "i3's tree_restore calls floating_check_size before fake_outputs are added, clamping wide floating windows (i3/src/load_layout.c:164)"
    if (
        step[0] == "restart"
        and (
            any("for_window" in line for line in case["config"])
            or any(s[0] == "reload" and any("for_window" in line for line in s[1]) for s in case["steps"])
        )
    ):
        return "ri3 preserves already-managed windows across restart instead of re-running for_window rules"
    if (
        step[0] == "restart"
        and all(
            d.field in ("focus", "focused")
            or (d.field == "urgent" and not d.i3 and d.ri3)
            for d in found
        )
        and (
            all(d.field == "urgent" and not d.i3 and d.ri3 for d in found)
            or (
                len(case["outputs"]) > 1
                and i3_tree is not None
                and (not any_window_focused(i3_tree) or any(line.strip() == "mouse_warping none" for line in case["config"]))
                and any(d.where == "/root" and d.field == "focus" for d in found)
            )
        )
    ):
        return "on restart, i3 loses focused output (under mouse_warping none) or non-WM_HINTS urgency whereas ri3 preserves them"
    if step[0] == "restart" and all(d.field in ("focus", "focused") for d in found):
        ri3_focused = [d.where for d in found if d.field == "focused" and d.ri3 and not d.i3]
        i3_focused = [d.where for d in found if d.field == "focused" and d.i3 and not d.ri3]
        if len(ri3_focused) == 1 and len(i3_focused) == 1 and i3_focused[0].startswith(ri3_focused[0] + "/"):
            return "i3 descends out of a focused parent container or workspace on restart (i3/src/main.c:1005)"
    if (
        i3_tree is not None
        and ri3_tree is not None
        and all(d.field == "focus" and d.where.endswith("/content") for d in found)
        and i3_content_focus_hidden(i3_tree, ri3_tree)
    ):
        return "i3 left content.focus[0] on a hidden workspace on an unfocused output (i3/src/con.c:1282, commands.c:2169)"
    if (
        (step[0] == "open" and "pos" in step[1] and all(d.field == "rect" for d in found))
        or (re.search(r"\bmove (absolute )?position\b", command) and any(d.field == "floating_nodes" for d in found))
    ) and len(case["outputs"]) > 1:
        return "i3's output_containing_rect has `const long max_area = 0` inside the loop (i3/src/randr.c:205)"
    if re.search(r"\].*resize ", command) and all(d.field in ("rect", "deco_rect", "window_rect") for d in found):
        return "i3's cmd_resize returns early on a failing later target without setting needs_tree_render (i3/src/commands.c:572)"
    if (
        step[0] == "unmap"
        and i3_tree is not None
        and ri3_tree is not None
        and step[1] in picture(i3_tree)
        and step[1] not in picture(ri3_tree)
    ):
        return "i3's ignore_unmap counter swallows XWithdrawWindow for a hidden/covered window (i3/src/handlers.c:507)"
    if (
        re.search(r"\bworkspace\b", command)
        and all(d.field in ("rect", "deco_rect", "window_rect") for d in found)
        and any(s[0] == "command" and "global" in s[1] for s in case["steps"])
    ):
        return "i3's cmd_workspace_name disables global fullscreen then returns early on maybe_back_and_forth without setting needs_tree_render (i3/src/commands.c:920)"
    if (
        step[0] == "fullscreen"
        and step[2] is False
        and not case.get("x11")
        and any(d.field == "fullscreen_mode" and d.i3 == 0 and d.ri3 in (1, 2) for d in found)
        and all(d.field in ("rect", "deco_rect", "window_rect", "fullscreen_mode") for d in found)
        and any(s[0] == "command" and "fullscreen" in s[1] for s in case["steps"])
    ):
        return "on Wayland, a window that did not ask for fullscreen cannot end command-triggered fullscreen (AppFullscreen)"
    if re.search(r"\bmove workspace to output\b", command) and all(d.field in ("focus", "focused") for d in found):
        i3_focused = [d.where for d in found if d.field == "focused" and d.i3 and not d.ri3]
        ri3_focused = [d.where for d in found if d.field == "focused" and d.ri3 and not d.i3]
        if len(i3_focused) == 1 and len(ri3_focused) == 1 and any(s[0] == "command" and "sticky" in s[1] for s in case["steps"]):
            return "i3's workspace_move_to_output leaves fullscreen_mode=CF_OUTPUT on the moved workspace so workspace_show picks old by sort order (i3/src/workspace.c:448)"
    if (
        re.search(r"\bfocus (up|down|left|right)\b", command)
        and i3_tree is not None
        and stale_fs_rect_workspaces(i3_tree)
        and all(d.field in ("focus", "focused") for d in found)
    ):
        return "i3's get_tree_next_workspace uses a stale (0,0,0,0) workspace rect under fullscreen + explicit default_orientation (i3/src/tree.c:477)"
    if (
        re.search(r"\bfocus output\b", command)
        and any(s[0] == "command" and re.search(r"\].*focus output\b", s[1]) for s in case["steps"])
    ):
        return "i3's cmd_focus_output leaks static output names when an earlier criteria matched nothing (i3/src/commands.c:1763)"
    if (
        step[0] == "open"
        and len(found) == 1
        and found[0].field == "events"
        and [e.replace("window move container=None", f"window move container={step[1]['name']}") for e in found[0].i3] == found[0].ri3
    ):
        return "i3 emits window::move with container=None before setting nc->name during assign-to-output manage"
    return None


def trees(i3, ri3):
    """The differences between two simplified trees that nothing explains."""
    found = []

    def walk(a, b, parents, where):
        label = a["name"] or a["layout"] or a["type"]
        where = f"{where}/{label}"
        for field in a:
            if field in ("nodes", "floating_nodes") or a[field] == b[field]:
                continue
            if not same_tree(a, b, field, parents):
                found.append(Difference(where, field, a[field], b[field]))
        for field in ("nodes", "floating_nodes"):
            if len(a[field]) != len(b[field]):
                found.append(Difference(where, field, shape(a), shape(b)))
                continue
            for x, y in zip(a[field], b[field]):
                walk(x, y, [*parents, a], where)
    walk(i3, ri3, [], "")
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
            line.append(f"{key}={names.get(node.get('name'), node.get('name'))}")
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


def workspaces(reply, names, fixed_urgent=None, stale_fs_rect=()):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    fixed_urgent = fixed_urgent or {}
    return [(w["num"], w["name"], w["visible"], w["focused"], fixed_urgent.get(w["name"], w["urgent"]),
             False if w["name"] in stale_fs_rect else (w["visible"] and rect(w["rect"])), names.get(w["output"])) for w in reply]


def stale_fs_rect_workspaces(tree):
    """Workspaces on i3 under fullscreen whose rect is (0,0,0,0) or still belongs to a previous output (i3/src/render.c:275, 353)."""
    global_fs = has_global_fullscreen(tree)
    found = set()
    def walk(n, output_rect):
        if n["type"] == "output":
            output_rect = n["rect"]
        if n["type"] == "workspace":
            if global_fs or has_output_fullscreen(n):
                found.add(n["name"])
            return
        for c in n["nodes"] + n["floating_nodes"]:
            walk(c, output_rect)
    walk(tree, None)
    return found


def mismatched_urgent_workspaces(tree):
    """Workspaces where i3's urgent flag disagrees with its children's urgency (move-scratchpad / floating_disable bugs)."""
    def any_urgent(n):
        return any(c["urgent"] or any_urgent(c) for c in n["nodes"] + n["floating_nodes"])

    found = {}
    def walk(n):
        if n["type"] == "workspace":
            actual = any_urgent(n)
            if n["urgent"] != actual:
                found[n["name"]] = actual
            return
        for c in n["nodes"] + n["floating_nodes"]:
            walk(c)
    walk(tree)
    return found


def outputs(reply, names):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    return [(names[o["name"]], o["active"], o["primary"], rect(o["rect"]), o["current_workspace"]) for o in reply if o["name"] in names]
