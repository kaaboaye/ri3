#!/usr/bin/env python3
"""Benchmark `ri3-agent mcp` tool calls over stdio against a real nested agent session.

    ./dev cargo build --release --workspace --bins
    ./dev tests/perf/agent.py [--rounds 20] [--bin-dir target/release] [--json FILE]

Starts a headless parent `ri3` in a private runtime directory, spawns `ri3-agent mcp` on stdio,
starts an agent session (a nested CPU-rendered `ri3` at 1280x800), opens a GTK 3 text window
with dense colored content, and measures each tool call N times (p50 and p95).

When `ri3` and `ri3-agent` support `RI3_AGENT_TIMINGS_FILE`, also records and prints the per-phase
breakdown: request receive, session connect, action, settle, capture, encode, base64, IPC
transfer, and response send.
"""
import argparse
import base64
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

# A small GTK 3 window with dense, colorful text and a search/entry area, so screenshots
# have realistic entropy and actions trigger real redraws. Cursor blink is disabled so idle
# measurements are deterministic.
BENCH_APP = r"""
import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gtk, Gdk

settings = Gtk.Settings.get_default()
settings.set_property("gtk-cursor-blink", False)

css = Gtk.CssProvider()
css.load_from_data(b'''
window { background: #1e222a; color: #dcdfe4; }
headerbar, .toolbar { background: #282c34; padding: 6px; }
entry { background: #2c313c; color: #e5c07b; font: 13px monospace; padding: 6px; }
textview, textview text { background: #1e222a; color: #abb2bf; font: 12px monospace; }
button { background: #3e4451; color: #61afef; padding: 4px 10px; }
''')
Gtk.StyleContext.add_provider_for_screen(
    Gdk.Screen.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
)

win = Gtk.Window(title="Agent Benchmark Editor")
win.set_default_size(1280, 800)
vbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)

bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
bar.get_style_context().add_class("toolbar")
for label in ("File", "Edit", "Search", "View", "Tools", "Help"):
    bar.pack_start(Gtk.Button(label=label), False, False, 0)
entry = Gtk.Entry()
entry.set_text("ready")
bar.pack_start(entry, True, True, 0)
vbox.pack_start(bar, False, False, 0)

view = Gtk.TextView()
buf = view.get_buffer()
tags = []
for name, color in (("kw", "#c678dd"), ("fn", "#61afef"), ("str", "#98c379"), ("num", "#d19a66"), ("cm", "#5c6370")):
    tags.append(buf.create_tag(name, foreground=color))

lines = []
for i in range(60):
    lines.append(
        f"{i:03d}  fn process_frame_{i}(ctx: &mut Context, rect: Rect) -> Result<Frame, Error> "
        f"{{ let score = {(i * 37) % 997}; /* benchmark line {i} */ Ok(Frame::new(rect, score)) }}\n"
    )
buf.set_text("".join(lines))
it = buf.get_start_iter()
for i in range(60):
    end = it.copy()
    end.forward_to_line_end()
    buf.apply_tag(tags[i % len(tags)], it, end)
    if not it.forward_line():
        break

scroll = Gtk.ScrolledWindow()
scroll.add(view)
vbox.pack_start(scroll, True, True, 0)
win.add(vbox)
win.connect("destroy", Gtk.main_quit)
win.show_all()
entry.grab_focus()
Gtk.main()
"""

PHASES = ("recv", "conn", "action", "settle", "capture", "encode", "base64", "ipc", "send")

# Ten actions in the entry box, as an agent would send them in one batch. The click is at the GTK window's entry; in
# Chromium (640, 20) is its tab strip, where the keys go nowhere: there `in_field` puts it on the page's field.
TEN = [
    {"action": "left_click", "coordinate": [640, 20]},
    {"action": "key", "text": "ctrl+a"},
    {"action": "key", "text": "BackSpace"},
    {"action": "type", "text": "search term"},
    {"action": "key", "text": "Home"},
    {"action": "key", "text": "Right"},
    {"action": "key", "text": "Right"},
    {"action": "mouse_move", "coordinate": [300, 300]},
    {"action": "key", "text": "End"},
    {"action": "type", "text": "!"},
]


def in_field(actions, field):
    """`actions` with their clicks at `field`, the middle of the text field."""
    return [dict(a, coordinate=list(field)) if a["action"] == "left_click" else a for a in actions]


def middle(element):
    """The middle of an element as AT-SPI tools give it (its rect in screenshot pixels)."""
    x, y, w, h = element["rect"]
    return [x + w // 2, y + h // 2]


# The same in Chromium (--browser): a page with a text field at the top and dense colored text below.
BENCH_PAGE = """<!doctype html><meta charset=utf-8><title>Agent Benchmark Page</title>
<body style="margin:0;background:#1e222a;color:#abb2bf;font:12px monospace">
<div style="background:#282c34;padding:6px"><input aria-label="search" value="ready" style="width:1000px"></div>
""" + "".join(
    f'<div style="color:{("#c678dd", "#61afef", "#98c379", "#d19a66", "#5c6370")[i % 5]}">{i:03d}  fn process_frame_{i}'
    f"(ctx: &amp;mut Context, rect: Rect) -&gt; Result&lt;Frame, Error&gt; {{ let score = {(i * 37) % 997}; }}</div>"
    for i in range(60)
) + "</body>"


def percentile(values, p):
    if not values:
        return 0.0
    s = sorted(values)
    k = (len(s) - 1) * (p / 100.0)
    lo = int(k)
    hi = min(lo + 1, len(s) - 1)
    return s[lo] + (s[hi] - s[lo]) * (k - lo)


class McpClient:
    def __init__(self, binary, env, timings_path=None):
        self.timings_path = timings_path
        self.timings_pos = 0
        self.next_id = 1
        self.proc = subprocess.Popen(
            [binary, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )

    def _read_timings(self):
        if not self.timings_path or not os.path.exists(self.timings_path):
            return []
        with open(self.timings_path, "r", encoding="utf-8") as f:
            f.seek(self.timings_pos)
            data = f.read()
            self.timings_pos = f.tell()
        records = []
        for line in data.splitlines():
            line = line.strip()
            if line:
                records.append(json.loads(line))
        return records

    def request(self, method, **params):
        req_id = self.next_id
        self.next_id += 1
        payload = (json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n").encode()
        self._read_timings()  # drain any prior entries
        t0_ns = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
        self.proc.stdin.write(payload)
        self.proc.stdin.flush()
        raw_line = self.proc.stdout.readline()
        t1_ns = time.clock_gettime_ns(time.CLOCK_MONOTONIC)
        if not raw_line:
            err = self.proc.stderr.read().decode(errors="replace")
            raise RuntimeError(f"ri3-agent mcp exited unexpectedly: {err}")
        resp = json.loads(raw_line)
        wall_ms = (t1_ns - t0_ns) / 1e6

        timings = self._read_timings()
        breakdown = None
        if timings:
            rec = timings[-1]
            server_ms = rec.get("server_us", 0) / 1e3
            pipe_ms = max(0.0, wall_ms - server_ms)
            recv_ms = rec.get("parse_us", 0) / 1e3 + pipe_ms / 2.0
            send_ms = rec.get("send_us", 0) / 1e3 + pipe_ms / 2.0
            conn_ms = rec.get("connect_us", 0) / 1e3
            action_ms = rec.get("action_us", 0) / 1e3
            settle_ms = rec.get("settle_us", 0) / 1e3
            capture_ms = rec.get("capture_us", 0) / 1e3
            encode_ms = rec.get("encode_us", 0) / 1e3
            base64_ms = rec.get("base64_us", 0) / 1e3
            shot_ipc_ms = rec.get("shot_ipc_us", 0) / 1e3
            ipc_ms = max(0.0, shot_ipc_ms - capture_ms - encode_ms - base64_ms)
            breakdown = {
                "recv": recv_ms,
                "conn": conn_ms,
                "action": action_ms,
                "settle": settle_ms,
                "capture": capture_ms,
                "encode": encode_ms,
                "base64": base64_ms,
                "ipc": ipc_ms,
                "send": send_ms,
            }
        return resp["result"], wall_ms, breakdown

    def call(self, tool, **arguments):
        res, wall_ms, breakdown = self.request("tools/call", name=tool, arguments=arguments)
        if res.get("isError"):
            raise RuntimeError(f"tool {tool} failed: {res.get('structuredContent')}")
        return res, wall_ms, breakdown

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def wait_for_socket(path, timeout=15.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise RuntimeError(f"timed out waiting for socket {path}")


def image_info(res):
    for item in res.get("content", []):
        if item.get("type") == "image":
            raw_len = len(base64.b64decode(item["data"]))
            return item.get("mimeType", "?"), raw_len, len(item["data"])
    return None, 0, 0


def run_benchmark(args):
    ri3_bin = os.path.abspath(os.path.join(args.bin_dir, "ri3"))
    agent_bin = os.path.abspath(os.path.join(args.bin_dir, "ri3-agent"))
    for p in (ri3_bin, agent_bin):
        if not os.path.isfile(p):
            sys.exit(f"missing binary: {p} (build with `./dev cargo build --release --workspace --bins`)")

    work = tempfile.mkdtemp(prefix="ri3-perf-agent.")
    runtime = os.path.join(work, "run")
    os.makedirs(runtime, mode=0o700)
    ipc_sock = os.path.join(runtime, "ri3", "ipc-socket.bench")
    os.makedirs(os.path.dirname(ipc_sock), mode=0o700)
    cfg_path = os.path.join(work, "ri3.config")
    with open(cfg_path, "w") as f:
        f.write("font pango:DejaVu Sans Mono 10\ndefault_border normal 2\n")
    app_path = os.path.join(work, "bench_app.py")
    with open(app_path, "w") as f:
        f.write(BENCH_APP)
    timings_path = os.path.join(work, "timings.jsonl") if args.timings else None
    ri3_log = open(os.path.join(work, "ri3.log"), "w")

    env = os.environ.copy()
    env["XDG_RUNTIME_DIR"] = runtime
    env["I3SOCK"] = ipc_sock
    env["RI3SOCK"] = ipc_sock
    for var in ("WAYLAND_DISPLAY", "DISPLAY", "RI3_AGENT_SESSION"):
        env.pop(var, None)
    if timings_path:
        env["RI3_AGENT_TIMINGS_FILE"] = timings_path

    ri3_proc = subprocess.Popen(
        [
            ri3_bin,
            "--backend", "headless",
            "--headless-outputs", "1920x1080",
            "--no-xwayland",
            "--ipc-socket", ipc_sock,
            "-c", cfg_path,
        ],
        env=env,
        stdout=ri3_log,
        stderr=ri3_log,
    )
    mcp = None
    try:
        wait_for_socket(ipc_sock)
        mcp = McpClient(agent_bin, env, timings_path=timings_path)
        mcp.request("initialize", protocolVersion="2025-06-18")
        mcp.call("session_start", name="bench")
        if args.browser:
            page_path = os.path.join(work, "bench.html")
            with open(page_path, "w") as f:
                f.write(BENCH_PAGE)
            mcp.call("launch", command=f"chromium --no-sandbox --test-type --no-first-run "
                                       f"--force-renderer-accessibility file://{page_path}")
            title = "Agent Benchmark Page - Chromium"
        else:
            mcp.call("launch", command=f"python3 {app_path}")
            title = "Agent Benchmark Editor"
        # Wait until the window is focused and drawn.
        for _ in range(600 if args.browser else 100):
            res, _, _ = mcp.call("windows")
            wins = res["structuredContent"].get("windows", [])
            if any(w.get("title") == title for w in wins):
                break
            time.sleep(0.05)
        time.sleep(1.0 if args.browser else 0.2)
        # The entry box at the top of the GTK window; the page's field is below Chromium's tab strip and toolbar.
        field = [640, 20]
        if args.browser:
            res, _, _ = mcp.call("wait_for_element", name="search", document=True, timeout=15)
            field = middle(res["structuredContent"]["element"])
        ten = in_field(TEN, field)

        shot_extra = {}
        if args.format:
            shot_extra["format"] = args.format
        if args.scale is not None:
            shot_extra["scale"] = args.scale

        def bench_case(name, fn, setup=None, rounds=None, warmup=None):
            n_rounds = args.rounds if rounds is None else rounds
            n_warmup = args.warmup if warmup is None else warmup
            # Warmup
            for _ in range(n_warmup):
                if setup:
                    setup()
                fn()
            walls = []
            breakdowns = []
            last_img = (None, 0, 0)
            for _ in range(n_rounds):
                if setup:
                    setup()
                res, wall_ms, bd = fn()
                walls.append(wall_ms)
                if bd is not None:
                    breakdowns.append(bd)
                info = image_info(res)
                if info[0]:
                    last_img = info
            entry = {
                "name": name,
                "rounds": n_rounds,
                "p50_ms": round(percentile(walls, 50), 2),
                "p95_ms": round(percentile(walls, 95), 2),
                "mean_ms": round(statistics.mean(walls), 2),
                "samples_ms": [round(x, 2) for x in walls],
            }
            if last_img[0]:
                entry["mime"] = last_img[0]
                entry["image_bytes"] = last_img[1]
                entry["base64_bytes"] = last_img[2]
            if breakdowns:
                entry["breakdown_p50_ms"] = {
                    k: round(percentile([b[k] for b in breakdowns], 50), 2) for k in PHASES
                }
            return entry

        # Focus the entry box so typing/keys visibly update it.
        mcp.call("left_click", coordinate=field)
        time.sleep(0.05)

        cases = [
            ("windows", lambda: mcp.call("windows"), None),
            ("left_click", lambda: mcp.call("left_click", coordinate=field), None),
            ("key", lambda: mcp.call("key", text="Right"), None),
            (
                "type",
                lambda: mcp.call("type", text="hello world"),
                lambda: mcp.call("batch", actions=[{"action": "key", "text": "ctrl+a"}, {"action": "key", "text": "BackSpace"}]),
            ),
            ("zoom", lambda: mcp.call("zoom", region=[100, 100, 500, 400], **shot_extra), None),
            ("screenshot", lambda: mcp.call("screenshot", **shot_extra), None),
            (
                "batch(10+shot)",
                lambda: mcp.call("batch", actions=ten, screenshot=True, **shot_extra),
                None,
            ),
        ]

        # The same batch with a picture that only waits for what the app drew for the input (older ri3-agents ignore
        # settle and wait for reactions as above).
        cases.append(("batch(10+input)", lambda: mcp.call("batch", actions=ten, screenshot=True, settle="input", **shot_extra), None))
        if args.only:
            cases = [case for case in cases if case[0] in args.only.split(",")]

        if args.big_batch:
            big_actions = [{"action": "key", "text": "Right" if i % 2 == 0 else "Left"} for i in range(500)]
            results = []
            for name, fn, setup in cases:
                results.append(bench_case(name, fn, setup=setup))
            results.append(bench_case("batch(500)", lambda: mcp.call("batch", actions=big_actions), rounds=min(args.rounds, 3), warmup=1))
        else:
            results = []
            for name, fn, setup in cases:
                results.append(bench_case(name, fn, setup=setup))

        mcp.call("session_stop", name="bench")
    finally:
        if mcp is not None:
            mcp.close()
        ri3_proc.terminate()
        try:
            ri3_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            ri3_proc.kill()
        ri3_log.close()
        shutil.rmtree(work, ignore_errors=True)

    return results


def print_table(results):
    has_bd = any("breakdown_p50_ms" in r for r in results)
    if has_bd:
        hdr = f"{'call':<16} {'p50':>7} {'p95':>7} | {'recv':>5} {'conn':>5} {'act':>6} {'settl':>6} {'capt':>6} {'enc':>6} {'b64':>5} {'ipc':>5} {'send':>5} | {'img':>9}"
    else:
        hdr = f"{'call':<16} {'p50':>7} {'p95':>7} {'mean':>7} | {'img':>9}"
    print(hdr)
    print("-" * len(hdr))
    for r in results:
        img = f"{r['image_bytes']/1024:.0f} KB" if "image_bytes" in r else ""
        if has_bd:
            b = r.get("breakdown_p50_ms", {})
            print(
                f"{r['name']:<16} {r['p50_ms']:>7.2f} {r['p95_ms']:>7.2f} | "
                f"{b.get('recv', 0):>5.2f} {b.get('conn', 0):>5.2f} {b.get('action', 0):>6.2f} "
                f"{b.get('settle', 0):>6.2f} {b.get('capture', 0):>6.2f} {b.get('encode', 0):>6.2f} "
                f"{b.get('base64', 0):>5.2f} {b.get('ipc', 0):>5.2f} {b.get('send', 0):>5.2f} | {img:>9}"
            )
        else:
            print(f"{r['name']:<16} {r['p50_ms']:>7.2f} {r['p95_ms']:>7.2f} {r['mean_ms']:>7.2f} | {img:>9}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--rounds", type=int, default=20, help="measured iterations per call (default: 20)")
    p.add_argument("--warmup", type=int, default=3, help="warmup iterations per call (default: 3)")
    p.add_argument("--bin-dir", default="target/release", help="directory with ri3 and ri3-agent (default: target/release)")
    p.add_argument("--no-timings", dest="timings", action="store_false", help="do not request internal timing breakdown")
    p.add_argument("--big-batch", action="store_true", help="also measure a 500-action batch")
    p.add_argument("--format", help="optional screenshot format parameter (e.g. png, jpeg, webp)")
    p.add_argument("--scale", type=float, help="optional screenshot scale parameter")
    p.add_argument("--json", help="write full results as JSON to this file")
    p.add_argument("--browser", action="store_true", help="drive a page in Chromium instead of a GTK 3 window")
    p.add_argument("--only", help="only these calls, e.g. zoom,screenshot")
    args = p.parse_args()

    results = run_benchmark(args)
    print_table(results)
    if args.json:
        with open(args.json, "w") as f:
            json.dump(results, f, indent=2)


if __name__ == "__main__":
    main()
