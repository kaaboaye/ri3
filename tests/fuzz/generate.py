"""Random but reproducible cases: a config, outputs and a list of steps. A step is a list:

    ["open", {"name": "w3", "class": "red", "size": [300, 200], …}]     a new window
    ["close" | "unmap" | "remap", "w3"], ["title", "w3", "text"], ["urgent" | "fullscreen", "w3", true]
    ["command", "split v; layout tabbed"]
    ["reload", [config lines]], ["restart"]

Windows are known by name, and a step about one that is gone does nothing, so any part of a case is a case.
"""
import functools
import os
import re

SPEC = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../crates/ri3-config/specs/commands.spec")
CLASSES = ["red", "green", "blue", "Grey Box"]
WORKSPACES = ["1", "2", "3", "4: mail", "mail", "10", "2: two", "Web"]
MARKS = ["m1", "m2", "x y"]
SIZES = [(300, 200), (640, 480), (90, 60), (1500, 900), (2000, 300), (1, 1)]
COLORS = [0xE04040, 0x40C040, 0x4060E0, 0xD0D030, 0xC040C0, 0x30C0C0, 0xF08020, 0x8050F0, 0xA0E080, 0xF0A0C0, 0x607080, 0xB09060]
# Not random: they end things, need files, or mean something else here.
LEFT_OUT = {"exec", "exit", "restart", "reload", "append_layout", "shmlog", "debuglog", "output", "bar", "shortcuts_inhibitor", "global"}


@functools.cache
def grammar():
    """{state: [(tokens, call, next state)]} from i3's own parser specification."""
    states, lines, state = {}, [], None
    for line in open(SPEC):
        line = re.sub(r"(^|\s)#.*", "", line.rstrip())
        if not line.strip():
            continue
        if line.startswith("state "):
            state = line[6:].rstrip(":")
            states[state] = []
        elif re.match(r"\s+->", line) and states[state]:
            states[state][-1] += " " + line.strip()
        else:
            states[state].append(line.strip())
    parsed = {}
    for state, lines in states.items():
        parsed[state] = []
        for line in lines:
            tokens, _, action = line.partition("->")
            name, _, rest = tokens.partition("=") if re.match(r"\w+ = ", tokens) else ("", "", tokens)
            action = action.strip()
            call = re.match(r"call (\w+)\(.*?\);?\s*(\w*)$", action)
            target = call.group(2) if call else action
            literals = re.findall(r"'([^']*)'", rest) or [rest.strip()]
            parsed[state].append(([(name.strip(), t, bool(re.search(r"'", rest))) for t in literals], bool(call), target or (None if call else state)))
    return parsed


class Generator:
    def __init__(self, random, x11=False, restarts=False, hostile=0.05):
        self.random, self.x11, self.restarts, self.hostile = random, x11, restarts, hostile
        self.count = 0
        self.names = []

    def chance(self, p):
        return self.random.random() < p

    def pick(self, *values):
        return self.random.choice(values)

    # ----- commands -----

    def criteria(self):
        r = self.random
        parts = []
        for _ in range(1 if self.chance(0.75) else 2):
            parts.append(r.choice([
                lambda: f'class="{r.choice(CLASSES)}"', lambda: f'class="^{r.choice(CLASSES)}$"', lambda: f'title="{self.name()}"',
                lambda: f'title="^{self.name()}$"', lambda: f'con_mark="{r.choice(MARKS)}"', lambda: f'workspace="{r.choice(WORKSPACES)}"',
                lambda: 'workspace="__focused__"', lambda: 'class="__focused__"', lambda: 'title="__focused__"',
                lambda: 'con_id="__focused__"', lambda: f'urgent="{r.choice(["latest", "oldest", "first", "last", "newest", "recent"])}"',
                lambda: "floating", lambda: "tiling", lambda: "all", lambda: f'floating_from="{r.choice(["auto", "user"])}"',
                lambda: f'tiling_from="{r.choice(["auto", "user"])}"', lambda: f'window_type="{r.choice(["normal", "dialog", "utility", "splash"])}"',
                lambda: f'instance="{r.choice(CLASSES)}"', lambda: 'class="(?i)RED"', lambda: 'title="[0-4]$"',
            ])())
        return f"[{' '.join(parts)}]"

    def name(self):
        return self.random.choice(self.names[-8:]) if self.names else "w1"

    def number(self):
        return self.pick("0", "1", "2", "5", "10", "20", "33", "50", "100", "300", "1000", "-10", "-200")

    def word(self, state, name):
        """Something for a free token of the grammar."""
        r = self.random
        if name == "cvalue":
            return f'"{r.choice([*CLASSES, *MARKS, "__focused__", "normal", "dialog", "latest", "w", ".*", "1", "2", "["])}"'
        if name in ("workspace", "old_name", "new_name"):
            return r.choice(WORKSPACES)
        if "output" in name:
            return r.choice(["{out0}", "{out1}", "left", "right", "up", "down", "current", "primary", "next", "nonexistent"])
        if "mark" in name or name == "arg":
            return r.choice(MARKS[:2])
        if name == "toggle_mode":
            return " ".join(r.sample(["split", "tabbed", "stacking", "splitv", "splith", "default", "all"], r.randint(1, 3)))
        if name == "format":
            return r.choice(["%title", "<b>%class</b>", "x %instance %%"])
        if name in ("mode", "value", "con_id", "id", "command", "path", "padding"):
            return r.choice(["default", "resize", "5", "0", "20"])
        return r.choice(["5", "w1", "m1"])

    def walk(self):
        """A command straight from the grammar: every token it has gets its turn, also where it makes little sense."""
        states, state, words = grammar(), "INITIAL", []
        for _ in range(30):
            tokens, called, target = self.random.choice(states[state])
            name, token, literal = self.random.choice(tokens)
            if state == "INITIAL" and (token in LEFT_OUT or token == "end"):
                if token == "end" and words and "]" not in words[-1]:
                    break
                continue
            if literal:
                words.append(token)
            elif token == "number":
                words.append(self.number())
            elif token in ("word", "string"):
                words.append(self.word(state, name))
            if called and target is None or token in ("end", "string") and target is None:
                break
            state = target or state
        text = re.sub(r' ?= ?', "=", " ".join(words)).replace("[ ", "[").replace('" auto "', '"auto"').replace('" user "', '"user"')
        return re.sub(r'="\s*(auto|user)\s*"', r'="\1"', text)

    def simple(self):
        r, p = self.random, self.pick
        direction = p("left", "right", "up", "down")
        workspace = r.choice(WORKSPACES)
        output = p("{out0}", "{out1}", "left", "right", "next", "primary", "current")
        px, ppt = p(5, 10, 40, 300), p(5, 10, 30)
        return r.choice([
            lambda: f"split {p('h', 'v', 'toggle', 'horizontal', 'vertical')}", lambda: f"layout {p('tabbed', 'stacking', 'splith', 'splitv', 'default', 'toggle split', 'toggle', 'toggle all', 'toggle tabbed splitv')}",
            lambda: f"focus {direction}", lambda: f"focus {direction}", lambda: f"focus {p('parent', 'child', 'mode_toggle', 'tiling', 'floating', 'next', 'prev', 'next sibling', 'prev sibling')}",
            lambda: f"focus {p('parent', 'child')}", lambda: f"move {direction}", lambda: f"move {direction}", lambda: f"move {direction} {px} px", lambda: f"move {direction} {ppt} ppt",
            lambda: f"workspace {workspace}", lambda: f"workspace {workspace}", lambda: f"workspace number {p('1', '2', '4', '10', '4: mail', '2: two', '7')}",
            lambda: f"workspace {p('next', 'prev', 'next_on_output', 'prev_on_output', 'back_and_forth')}", lambda: f"workspace --no-auto-back-and-forth {workspace}",
            lambda: f"move container to workspace {workspace}", lambda: f"move container to workspace number {p('1', '2', '4', '7')}",
            lambda: f"move to workspace {p('next', 'prev', 'current', 'back_and_forth', 'next_on_output', 'prev_on_output')}", lambda: f"move container to output {output}",
            lambda: f"move workspace to output {output}", lambda: f"move workspace to output {p('{out0}', '{out1}')} {p('{out1}', '{out0}', 'left')}", lambda: f"focus output {output}",
            lambda: f"floating {p('enable', 'disable', 'toggle')}", lambda: f"floating {p('toggle', 'enable')}", lambda: f"fullscreen {p('toggle', 'enable', 'disable', 'toggle global', 'enable global')}", lambda: "fullscreen",
            lambda: f"border {p('none', 'normal', 'pixel', 'toggle', 'normal 5', 'pixel 3', 'pixel 0', '1pixel')}",
            lambda: f"resize {p('grow', 'shrink')} {p('left', 'right', 'up', 'down', 'width', 'height')} {px} px{p('', f' or {ppt} ppt', f' or {ppt} ppt')}", lambda: f"resize {p('grow', 'shrink')} {p('width', 'height')}",
            lambda: f"resize set {p('300', '0', '1200', '30 ppt', '50 ppt')} {p('200', '0', '600', '40 ppt')}", lambda: f"resize set {p('width', 'height')} {p('400', '25 ppt', '70 ppt', '100 px')}",
            lambda: "move scratchpad", lambda: "scratchpad show", lambda: "scratchpad show", lambda: f"sticky {p('enable', 'disable', 'toggle')}",
            lambda: f"mark {p('', '--add ', '--toggle ', '--add --toggle ', '--replace ')}{r.choice(MARKS)}", lambda: f"unmark{p('', ' ' + r.choice(MARKS))}",
            lambda: f"move container to mark {r.choice(MARKS)}", lambda: f"swap container with {p('mark', 'mark', 'con_id', 'id')} {p('m1', 'm2')}",
            lambda: f"move position {p('center', '20 30', '10 ppt 20 ppt', '-50 px 0', '1500 100')}", lambda: f"move absolute position {p('center', '100 100', '0 0', '2000 50', '10 ppt 20 ppt')}",
            lambda: f"gaps {p('inner', 'outer', 'horizontal', 'vertical', 'top', 'left')} {p('current', 'all')} {p('set', 'plus', 'minus', 'toggle')} {p(0, 5, 20, 60)}",
            lambda: f"rename workspace {p('', '1 ', '2 ', 'mail ')}to {r.choice(WORKSPACES)}", lambda: "kill", lambda: "open", lambda: f"mode {p('resize', 'default', 'none')}",
            lambda: f"title_format {p('<b>%title</b>', '%class', 'x')}", lambda: f"title_window_icon {p('on', 'off', 'toggle', 'padding 5', 'on padding 2')}", lambda: "nop hello",
        ])()

    def command(self):
        if self.chance(0.12):
            return self.walk()
        command = self.simple()
        if self.chance(0.18):
            command = f"{self.criteria()} {command}"
        while self.chance(0.12):
            command += self.pick("; ", ", ") + self.simple()
        if self.chance(self.hostile / 3):
            at = self.random.randrange(len(command) + 1)
            command = command[:at] + self.pick("", " ", "x", '"', "]", "[", ";", ",", "ß") + command[at + 1 :]
        return command

    # ----- windows -----

    def window(self):
        r = self.random
        self.count += 1
        name = f"w{self.count}"
        spec = {"name": name, "class": r.choice(CLASSES), "size": list(r.choice(SIZES[:5]))}
        spec["color"] = COLORS[self.count % len(COLORS)]
        if self.chance(0.15):
            spec["fixed"] = True
        elif self.chance(0.1):
            spec["min"] = list(self.pick((100, 50), (500, 400)))
        if self.names and self.chance(0.12):
            spec["transient"] = self.name()
            spec["type"] = "dialog"
        if self.chance(0.04):
            spec["fullscreen"] = True
        if not self.x11:
            # ri3 keeps a dialog that is too wide for the screen at its left edge; i3 centers it, so part of it is off it.
            spec["size"] = list(r.choice(SIZES[:3]))
            spec.pop("type", None)
        else:
            if self.chance(0.15):
                spec["type"] = self.pick("normal", "dialog", "utility", "toolbar", "splash")
            if self.chance(0.1):
                spec["instance"] = r.choice(CLASSES)
            if self.chance(0.1):
                spec["role"] = self.pick("browser", "pop-up")
            if self.chance(0.08):
                spec["urgent"] = True
            if self.chance(0.1):
                spec["pos"] = [self.pick(0, 50, 700, 3000), self.pick(0, 40, 500)]
        self.names.append(name)
        return spec

    # ----- config -----

    def config(self):
        r, p = self.random, self.pick
        lines = ["font pango:DejaVu Sans Mono 10", "force_display_urgency_hint 0 ms", "focus_follows_mouse no", 'mode "resize" {', "bindsym Escape mode default", "}"]
        options = [
            lambda: f"workspace_layout {p('default', 'stacking', 'tabbed')}", lambda: f"default_border {p('normal', 'normal 5', 'pixel', 'pixel 3', 'none', '1pixel')}",
            lambda: f"default_floating_border {p('normal', 'normal 4', 'pixel 1', 'none')}", lambda: f"hide_edge_borders {p('none', 'vertical', 'horizontal', 'both', 'smart', 'smart_no_gaps')}",
            lambda: f"smart_borders {p('on', 'no_gaps')}", lambda: f"gaps inner {p(5, 10, 40)}", lambda: f"gaps {p('outer', 'horizontal', 'top', 'left')} {p(5, 20, -5)}",
            lambda: f"smart_gaps {p('on', 'inverse_outer')}", lambda: f"workspace {p('1', '2', 'mail')} gaps inner {p(0, 15)}", lambda: f"popup_during_fullscreen {p('smart', 'ignore', 'leave_fullscreen', 'all')}",
            lambda: f"focus_wrapping {p('yes', 'no', 'force', 'workspace')}", lambda: f"workspace_auto_back_and_forth {p('yes', 'no')}", lambda: f"default_orientation {p('horizontal', 'vertical', 'auto')}",
            lambda: f"focus_on_window_activation {p('smart', 'urgent', 'focus', 'none')}", lambda: f"mouse_warping {p('none', 'output')}",
            lambda: f"floating_minimum_size {p('75 x 50', '200 x 150', '-1 x -1')}", lambda: f"floating_maximum_size {p('800 x 500', '0 x 0', '-1 x -1')}",
            lambda: f"for_window {self.rule_criteria()} {self.rule_command()}", lambda: f"for_window {self.rule_criteria()} {self.rule_command()}",
            lambda: f"assign {self.rule_criteria(assign=True)} {p('2', '3', '4: mail', 'Web', 'workspace 3', 'number 2', 'number 3', '→ 2')}", lambda: f"assign {self.rule_criteria(assign=True)} output {p('{out1}', '{out0}', 'left', 'right')}",
            lambda: f"no_focus {self.rule_criteria()}", lambda: f"workspace {p('1', '2', '3', 'mail', '"4: mail"')} output {p('{out0}', '{out1}', '{out1} {out0}')}",
        ]
        for option in r.sample(options, r.randint(0, 7)):
            lines.append(option())
        return lines

    def rule_criteria(self, assign=False):
        kinds = [f'class="{self.random.choice(CLASSES)}"', f'title="w{self.pick(1, 2, 3, 4, 5)}$"', "all", 'window_type="dialog"']
        # i3 refuses these for `assign`.
        kinds += [] if assign else ["floating", "tiling"]
        return f"[{self.random.choice(kinds)}]"

    def rule_command(self):
        # A floating Wayland window is put in the middle once it has chosen its size; a change of the border before that does
        # not move it, as it does in i3.
        border = ("border pixel 4", "border none", "floating enable; border none, resize set 50 ppt 50 ppt") if self.x11 else ()
        return self.pick(*border, "floating enable", "floating disable", "move container to workspace 3", "mark m1", "fullscreen enable",
                         "layout tabbed", "split v", "move scratchpad", "sticky enable", "resize set 400 300", "floating enable, move position center",
                         "move container to workspace mail; workspace mail", "focus", "kill", "title_format x")

    # ----- cases -----

    def step(self):
        roll = self.random.random()
        if not self.names or roll < 0.22:
            return ["open", self.window()]
        if roll < 0.30:
            return ["close", self.name()]
        if roll < 0.32:
            return ["title", self.name(), self.pick("new title", "w9", "ü <b>&")]
        if roll < 0.35 and self.x11:
            return ["urgent", self.name(), self.chance(0.7)]
        if roll < 0.37:
            return ["fullscreen", self.name(), self.chance(0.6)]
        if roll < 0.38:
            return [self.pick("unmap", "remap"), self.name()]
        if roll < 0.39:
            return ["reload", self.config()]
        if roll < 0.40 and self.restarts:
            return ["restart"]
        return ["command", self.command()]

    def case(self, steps):
        # Width, height and position. (i3 puts a third output between the others in its tree, so two have to do.)
        outputs = self.pick([[1280, 720, 0, 0]], [[1280, 720, 0, 0]], [[1280, 720, 0, 0], [1920, 1080, 1280, 0]], [[1280, 720, 0, 0], [1080, 1920, 1280, 0]],
                            [[1280, 720, 0, 0], [1280, 600, 0, 720]])
        return {"outputs": outputs, "config": self.config(), "steps": [self.step() for _ in range(steps)]}
