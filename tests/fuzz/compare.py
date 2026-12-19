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

def same_tree(node, other, field, parents):
    """Why i3 and ri3 may differ here, None if they must not."""
    kind, mine, theirs = node["type"], node[field], other[field]
    shown = all(p["fullscreen_mode"] for p in [*parents, node] if p["type"] == "workspace")
    if not shown and field in ("rect", "deco_rect", "window_rect"):
        return "i3 lays out a workspace when it is shown, ri3 at once: its windows are ready then, and it can be shared"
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
    return None


def floats(node, parents):
    return any(p["type"] == "floating_con" for p in [*parents, node])


def excuse(step, case, found):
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
    if re.search(r"(^|[];,]) *output ", command):
        return "ri3 has the command `output`"
    if len(case["outputs"]) > 1 and re.search(r"\b(workspace|output) (next|prev)\b", command):
        return "which output follows which in the tree is up to the hardware"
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


def events(i3, ri3, covered=False):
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
    same = urgent(i3) == urgent(ri3) and ordered(i3) == ordered(ri3) and (covered or focused(i3) == focused(ri3))
    return [] if same else [Difference("events", "events", i3, ri3)]


def workspaces(reply, names):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    return [(w["num"], w["name"], w["visible"], w["focused"], w["urgent"], w["visible"] and rect(w["rect"]), names.get(w["output"])) for w in reply]


def outputs(reply, names):
    names = {name: f"output{i}" for i, name in enumerate(names)}
    return [(names[o["name"]], o["active"], o["primary"], rect(o["rect"]), o["current_workspace"]) for o in reply if o["name"] in names]
