#!/bin/sh
# An agent session is a window like any other: it opens where the user is without taking the focus, can be moved, tabbed,
# resized and closed, and the desktop inside stays the same all the while. The user takes control by doing something in
# it, not by passing over it. Runs as an agent session itself (see run-all.sh): ri3-agent's actions on it are the user's
# hands.
M=/src/target/debug/ri3-msg
R=/src/target/debug/ri3-agent
U="$R --session agent"
A="$R --session demo"
E=/src/target/e2e
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
field() { python3 -c "import json, sys; r = json.load(sys.stdin); print(*[$1])"; }
wait_for() { for _ in $(seq 50); do eval "$1" && return; sleep 0.1; done; echo "FAIL in vain for 5 s: $1"; fails=$((fails + 1)); }
# Something about the user's windows: `n` is every container.
tree() { $M -t get_tree | python3 -c "
import json, sys
def below(n): return [n] + [m for c in n['nodes'] + n['floating_nodes'] for m in below(c)]
nodes = below(json.load(sys.stdin))
print(*($1))"; }
focused() { tree "n['name'] for n in nodes if n['focused']"; }
# The place of the session's window.
place() { tree "v for n in nodes if (n['name'] or '').startswith('demo (') for v in (n['rect']['x'] + n['window_rect']['x'], n['rect']['y'] + n['window_rect']['y'], n['window_rect']['width'], n['window_rect']['height'])"; }
workspace_of() { $R session list | field "*[s['workspace'] for s in r['sessions'] if s['name'] == '$1']"; }
# on_desktop X Y: where the user sees that place of the session's desktop, in pixels of the screenshots of 1280x720 that
# the 1920x1080 screen gets.
on_desktop() { # shellcheck disable=SC2046
    python3 -c "
import sys
dx, dy, x, y, w, h = map(int, sys.argv[1:])
s = min(w / 1280, h / 800)
print(*(round(v * 2 / 3) for v in (x + (w - 1280 * s) / 2 + dx * s, y + (h - 800 * s) / 2 + dy * s)))" "$1" "$2" $(place); }
agent() { $A "$@" | field "r['success'], r.get('error', '').split(':')[0]"; }
near() { # X Y: whether the session's pointer is there, up to rounding
    $A cursor_position | field "'near' if all(abs(a - b) <= 3 for a, b in zip(r['coordinate'], ($1, $2))) else r['coordinate']"; }
size() { $A screenshot -o "$E/agent-$1.png" | field "r['width'], r['height']"; }
# shellcheck disable=SC2046
click() { $U "${3:-left_click}" $(on_desktop "$1" "$2") >/dev/null; }

echo "== opening"
check "starts on the user's workspace" "$($R session start demo | field "r['success'], r['workspace']")" "True 1"
check "an empty workspace keeps the focus" "$(focused)" 1
$A launch "foot -T inside sh -c 'stty -echo; cat >$E/agent-typed.txt'" >/dev/null
foot -T user-terminal sh -c 'exec sleep 300' & wait_for '[ "$(focused)" = user-terminal ]'
check "beside the next window" "$(tree "n['name'] for n in nodes if n['name'] in ('demo (agent)', 'user-terminal')")" "demo (agent) user-terminal"
check "a second one" "$($R session start other | field "r['workspace']")" 1
check "the focus stays" "$(focused)" user-terminal
check "one with a rule of its own" "$($R session start elsewhere-1 | field "r['workspace']")" 9
$R session stop elsewhere-1 >/dev/null & $R session stop other >/dev/null; wait $!

echo "== passing by"
check "the agent works" "$(agent mouse_move 100 100; agent type 'one '; near 100 100)" "$(printf 'True \nTrue \nnear')"
# shellcheck disable=SC2046
$U mouse_move $(on_desktop 640 400) >/dev/null
check "focus follows the user's pointer" "$(focused)" "demo (agent)"
check "the agent goes on" "$(agent type 'two ')" "True "
check "with its own pointer" "$(near 100 100)" near
$U key shift >/dev/null
check "a lone modifier means nothing" "$(agent type 'three ')" "True "

echo "== taking control"
click 320 200
check "a click does" "$(agent type no)" "False user_in_control"
check "it lands where the user sees it" "$(near 320 200)" near
check "the title says so" "$(focused)" "demo (you are in control)"
check "looking goes on" "$($A windows | field "r['success'], len(r['windows'])")" "True 1"
$U type 'user ' >/dev/null
$U left_click 1200 333 >/dev/null # the terminal beside it
check "leaving gives it back" "$(agent type 'four '; focused)" "$(printf 'True \nuser-terminal')"
check "the title, too" "$(tree "n['name'] for n in nodes if (n['name'] or '').startswith('demo')")" "demo (agent)"
$M '[class="ri3-agent"] focus' >/dev/null
check "the focus alone does not" "$(agent type 'five ')" "True "
$U key Return >/dev/null
check "a key does" "$(agent type no)" "False user_in_control"
check "what was typed" "$(tr '\n' '|' <"$E/agent-typed.txt")" "one two three user four five |"
sleep 1.3
check "and it ends when they forget about it" "$(agent type 'six '; focused)" "$(printf 'True \ndemo (agent)')"
$M '[title="user-terminal"] focus' >/dev/null
# shellcheck disable=SC2046
set -- $(on_desktop 640 400)
$U mouse_move 1200 333 >/dev/null;
$U scroll "$1" "$2" down 1 >/dev/null
check "scrolling does" "$(agent type no)" "False user_in_control"
$U mouse_move 1200 333 >/dev/null
check "until the pointer leaves" "$(agent key Return)" "True "
# The user's ri3 answers an action only once what it does went out to the session: the agent's next action sees it,
# also where the user's ri3 has more to do right after its answer (here a picture asked for in the same breath), and
# the agent acts at once. (Full runs failed both checks above now and then.)
busy_then() { # ACTION X Y: the user's ACTION at X Y, then at once the agent's mouse_move; prints the agent's reply
    python3 - "$@" <<'PY'
import json, os, socket, struct, sys
def ipc(name):
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.path.realpath(os.path.join(os.environ["XDG_RUNTIME_DIR"], "ri3", f"agent-{name}.sock")))
    return s
def message(request):
    payload = json.dumps(request).encode()
    return b"i3-ipc" + struct.pack("=II", len(payload), 0x72690001) + payload
def reply(s):
    length = struct.unpack("=I", s.recv(14, socket.MSG_WAITALL)[6:10])[0]
    return json.loads(s.recv(length, socket.MSG_WAITALL))
user, session = ipc("agent"), ipc("demo")
action, x, y = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
request = {"action": action, "coordinate": [x, y]}
if action == "scroll":
    request.update(scroll_direction="down", scroll_amount=1)
user.sendall(message(request) + message({"action": "screenshot"}))
first = reply(user)
session.sendall(message({"action": "mouse_move", "coordinate": [100, 100]}))
answer = reply(session)
reply(user)
print(first.get("success"), answer.get("success"), answer.get("code"))
PY
}
check "scrolling does, at once" "$(busy_then scroll "$1" "$2")" "True False user_in_control"
check "and leaving gives it back at once" "$(busy_then mouse_move 1200 333)" "True True None"

echo "== who is in control"
check "nobody" "$($A session_status | field "r['user_in_control'], r['screen'], r['focused']['title']")" "False [1280, 800] inside"
click 320 300
check "the user" "$($A session_status | field "r['user_in_control'], r['control_back_in_s'] <= 1")$($A windows | field "r['user_in_control']")" "True TrueTrue"
check "waiting in vain" "$($A wait_for_control 0.3 | field "r['success'], r['code']")" "False timeout"
check "waiting until they forget about it" "$($A wait_for_control 5 | field "r['success'], r['waited_s'] < 3")" "True True"
check "an action outside the screen" "$($A left_click 1280 10 | field "r['success'], r['code']")" "False out_of_screen"
$U left_click 1200 333 >/dev/null

echo "== batch"
batch() { $A batch -o "$E/agent-batch.png" | field "r['success'], r['done'], r.get('failed_at'), r.get('code'), r.get('settled'), 'file' in r"; }
check "in one go" "$(echo '{"actions": [{"action": "type", "text": "b1 "}, {"action": "key", "text": "Return"},
    {"action": "type", "text": "b2 "}], "screenshot": true}' | batch)" "True 3 None None True True"
check "up to a mistake" "$(echo '[{"action": "type", "text": "b3 "}, {"action": "mouse_move", "coordinate": [2000, 10]},
    {"action": "type", "text": "never"}]' | batch)" "False 1 1 out_of_screen None False"
click 320 300
check "or until the user takes control, with a picture all the same" "$(echo '{"actions": [{"action": "key", "text": "x"}],
    "zoom": [0, 0, 100, 100]}' | batch)" "False 0 0 user_in_control True True"
$U left_click 1200 333 >/dev/null
check "no screenshot in the middle" "$(echo '[{"action": "screenshot"}, {"action": "key", "text": "x"}]' | batch)" "False 0 0 invalid_params None False"
$A key Return >/dev/null; sleep 0.3
check "what was typed" "$(tail -3 "$E/agent-typed.txt" | tr '\n' '|')" "six |b1 |b2 b3 |"

echo "== settle"
settle_work=$(mktemp -d /tmp/ri3-settle.XXXXXX)
cat >"$settle_work/delayed.py" <<'PY'
import gi
gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gtk, Gdk, GLib

css = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_screen(
    Gdk.Screen.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
)

def set_color(hex_color):
    css.load_from_data(f"window {{ background: {hex_color}; }}".encode())
    return False

def on_key(_, ev):
    name = Gdk.keyval_name(ev.keyval)
    if name == "Return":
        # Delayed redraw after a key press (200 ms, e.g. slow search or SPA update).
        GLib.timeout_add(200, set_color, "#1edc1e")  # green
    elif name == "space":
        # Two-stage redraw: fast minor feedback (15 ms, e.g. :active/hover/menu close),
        # followed by the real reaction 185 ms later (200 ms total).
        GLib.timeout_add(15, set_color, "#1e1edc")   # blue (minor)
        GLib.timeout_add(200, set_color, "#dcdc1e")  # yellow (real)
    elif name == "a":
        # Standalone key followed by standalone screenshot (180 ms delay).
        GLib.timeout_add(180, set_color, "#1e1edc")  # blue
    return False

set_color("#dc1e1e")  # red
win = Gtk.Window(title="delayed-redraw")
win.connect("key-press-event", on_key)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
PY
$A launch "python3 $settle_work/delayed.py" >/dev/null
pixel_name() { python3 -c "
from PIL import Image
r, g, b = Image.open('$1').convert('RGB').getpixel((640, 400))
if g > 180 and r < 80: print('green')
elif r > 180 and g > 180 and b < 80: print('yellow')
elif r > 180 and g < 80: print('red')
elif b > 180 and r < 80: print('blue')
else: print(f'other({r},{g},{b})')
"; }
# Wait until idle >300ms so the old settle bug (counting idle time from before the action) triggers.
sleep 0.4
check "delayed redraw (200 ms) after key is captured" "$(echo '{"actions": [{"action": "key", "text": "Return"}], "screenshot": true}' \
    | $A batch -o "$E/agent-settle-1.png" | field "r['success'], r.get('settled')") $(pixel_name "$E/agent-settle-1.png")" "True True green"
sleep 0.4
check "two-stage redraw (15 ms minor + 200 ms real) settles on final frame" "$(echo '{"actions": [{"action": "key", "text": "space"}], "screenshot": true}' \
    | $A batch -o "$E/agent-settle-2.png" | field "r['success'], r.get('settled')") $(pixel_name "$E/agent-settle-2.png")" "True True yellow"
sleep 0.4
$A key a >/dev/null
check "standalone screenshot waits for 180 ms delayed redraw" "$($A screenshot -o "$E/agent-settle-3.png" | field "r['success'], r.get('settled')") $(pixel_name "$E/agent-settle-3.png")" "True True blue"
check "scaled screenshot on request" "$($A screenshot --scale 0.5 -o "$E/agent-half.png" | field "r['width'], r['height']")" "640 400"

echo "== conditions"
check "expect_focus matches" "$($A expect_focus --title delayed-redraw | field "r['success'], r['focused']['title']")" "True delayed-redraw"
check "expect_focus regex matches" "$($A expect_focus --title '^delayed-' --regex | field "r['success']")" "True"
check "expect_focus fails with focus_changed" "$($A expect_focus --title other | field "r['success'], r.get('code')")" "False focus_changed"
check "batch stops on expect_focus failure" "$(echo '{"actions": [
    {"action": "expect_focus", "title": "delayed-redraw"},
    {"action": "expect_focus", "title": "wrong-window"},
    {"action": "key", "text": "Return"}
], "screenshot": true}' | $A batch -o "$E/agent-cond-1.png" | field "r['success'], r['done'], r.get('failed_at'), r.get('code'), 'file' in r")" "False 1 1 focus_changed True"
check "wait_for_window already open" "$($A wait_for_window --title delayed-redraw --focused --timeout 1 | field "r['success'], r['window']['title']")" "True delayed-redraw"
check "wait_for_window times out" "$($A wait_for_window --title never-appears --timeout 0.15 | field "r['success'], r.get('code')")" "False timeout"
# Launch a window asynchronously in a batch and wait for it by regex + focus, then verify focus.
check "batch launches and waits for window" "$(echo '{"actions": [
    {"action": "i3_command", "command": "exec foot -T Save\\ As sh -c \"exec sleep 60\""},
    {"action": "wait_for_window", "title": "^Save ", "app_id": "foot", "regex": true, "focused": true, "timeout": 5},
    {"action": "expect_focus", "title": "Save As", "app_id": "foot"}
], "screenshot": true, "compact": false}' | $A batch -o "$E/agent-cond-2.png" | field "r['success'], r['done'], r['results'][1]['window']['title']")" "True 3 Save As"
$A i3_command '[title="Save As"] kill' >/dev/null
$A i3_command '[title="delayed-redraw"] focus' >/dev/null
# wait_for_change catches a delayed redraw in a region and times out when nothing changes.
check "batch wait_for_change catches delayed color change" "$(echo '{"actions": [
    {"action": "key", "text": "Return"},
    {"action": "wait_for_change", "region": [400, 200, 800, 600], "timeout": 2}
], "screenshot": true, "compact": false}' | $A batch -o "$E/agent-cond-3.png" | field "r['success'], r['done'], r['results'][1]['changed']") $(pixel_name "$E/agent-cond-3.png")" "True 2 True green"
check "wait_for_change times out when screen is still" "$($A wait_for_change 400 200 800 600 --timeout 0.15 | field "r['success'], r.get('code')")" "False timeout"

# Pipelined IPC requests keep strict FIFO order even with a deferred wait, and survive shutdown(SHUT_WR).
check "pipelined deferred IPC keeps order after shutdown(WR)" "$(python3 - "$XDG_RUNTIME_DIR/ri3/agent-demo.sock" <<'PY'
import json, os, socket, struct, sys
def enc(obj):
    p = json.dumps(obj).encode()
    return b"i3-ipc" + struct.pack("=II", len(p), 0x7269_0001) + p
def recv(s):
    h = b""
    while len(h) < 14: h += s.recv(14 - len(h))
    n, _ = struct.unpack("=II", h[6:])
    d = b""
    while len(d) < n: d += s.recv(n - len(d))
    return json.loads(d)
s = socket.socket(socket.AF_UNIX)
s.connect(os.path.realpath(sys.argv[1]))
# Send a deferred wait (120 ms timeout) followed immediately by a fast windows query, then half-close write end.
s.sendall(enc({"action": "wait_for_window", "title": "no-such-window", "timeout": 0.12}) + enc({"action": "windows"}))
s.shutdown(socket.SHUT_WR)
r1, r2 = recv(s), recv(s)
s.close()
print(r1.get("code"), r2.get("success"), "windows" in r2)
PY
)" "timeout True True"

$A i3_command '[title="delayed-redraw"] kill' >/dev/null
$A i3_command '[title="inside"] focus' >/dev/null
rm -rf "$settle_work"

echo "== secrets"
# Not in /dev/shm, from where nothing may run in some containers.
work=$(mktemp -d /tmp/ri3-agent.XXXXXX)
secret="correct horse 🐴 battery"
# A stand-in for the 1Password app in the user's runtime directory, which hands the secret over once the user approved,
# and for `op`, which asks it.
cat >"$work/app.py" <<PY
import os, socket, time
server = socket.socket(socket.AF_UNIX); server.bind("$XDG_RUNTIME_DIR/stand-in-1password.sock"); server.listen()
while True:
    client, _ = server.accept()
    while not os.path.exists("$work/approved"): time.sleep(0.05)
    os.remove("$work/approved"); client.sendall("$secret".encode()); client.close()
PY
cat >"$work/op" <<PY
#!/usr/bin/env python3
import os, socket, sys
client = socket.socket(socket.AF_UNIX); client.connect(os.environ["XDG_RUNTIME_DIR"] + "/stand-in-1password.sock")
sys.stdout.write(client.recv(999).decode() + "\n")
PY
chmod +x "$work/op"
python3 "$work/app.py" & app=$!
$A launch "foot -T secret sh -c 'stty -echo -icanon; cat >$work/typed'" >/dev/null
# Only into the terminal called "secret".
secret_type() { $A type --command --expect-title secret "$@" | tee -a "$work/replies" | field "r['success'], r.get('code')"; tail -1 "$work/replies" >&2; }
(sleep 1; touch "$work/approved") &
check "typed once the user approved" "$(secret_type "$work/op" read op://Private/stand-in/password)" "True None"
wait_for '[ "$(cat "$work/typed")" = "$secret" ]'
(sleep 1; $A i3_command '[title="inside"] focus' >/dev/null; touch "$work/approved") &
check "not if another window got the focus meanwhile" "$(secret_type "$work/op" read op://Private/stand-in/password)" "False focus_changed"
$A i3_command '[title="secret"] focus' >/dev/null
check "a program that fails" "$(secret_type sh -c "echo '$secret'; echo '$secret' >&2; exit 1")" "False command_failed"
check "or takes too long" "$(secret_type --timeout 0.5 "$work/op" read op://Private/stand-in/password)" "False timeout"
rm -f "$work/approved"
sleep 0.3
check "only the right window got it" "$(cat "$work/typed")|$(grep -c horse "$E/agent-typed.txt")" "$secret|0"
check "the agent never saw it" "$(grep -c horse "$work/replies")" 0
check "nor did a log" "$(grep -c horse "$E/agent.log")" 0
# The terminal may show it: pictures cover it while it is open, until the agent says it does not.
check "pictures cover it afterwards" "$($A screenshot | field "r['success'], len(r.get('redacted', [])) > 0")" "True True"
check "until unlocked" "$($A unlock_screenshots | field "r['success'], r['unlocked']")" "True 1"
kill $app
rm -rf "$work"

echo "== the desktop stays the same"
desktop="1280 800"
check "in a tile" "$(size tile)" "$desktop"
$M 'resize set 25 ppt' >/dev/null; $M '[class="ri3-agent"] focus, split v' >/dev/null
foot -T below sh -c 'exec sleep 300' & wait_for '[ "$(focused)" = below ]'
check "in a small one" "$(size small)" "$desktop"
click 1000 100
check "clicks are mapped" "$(near 1000 100)" near
$M '[title="below"] focus, layout tabbed' >/dev/null; sleep 0.3
check "in a tab behind another" "$(size tab; agent key a)" "$(printf '%s\nTrue ' "$desktop")"
$M 'workspace 5' >/dev/null; sleep 0.3
check "on another workspace" "$(size hidden; agent key a; workspace_of demo)" "$(printf '%s\nTrue \n1' "$desktop")"
$M '[class="ri3-agent"] move container to workspace 5' >/dev/null
check "moved" "$(workspace_of demo)" 5
$M '[class="ri3-agent"] fullscreen enable' >/dev/null; sleep 0.5
check "fullscreen" "$(size fullscreen)" "$desktop"
# 1920x1080 is room for a scale of 1.35, sharper than the screenshot.
check "drawn larger there" "$($A zoom 0 0 100 100 -o $E/agent-zoom.png | field "r['width'], r['height']")" "135 135"
click 40 760
check "clicks there" "$(near 40 760)" near
$R user-screenshot -o "$E/agent-user-view.png" >/dev/null
$M '[class="ri3-agent"] fullscreen disable, floating enable' >/dev/null; sleep 0.3
check "floating" "$(size floating)" "$desktop"

echo "== MCP"
python3 - "$R" <<'PY'
import json, subprocess, sys
server = subprocess.Popen([sys.argv[1], "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def ask(method, **params):
    server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n"); server.stdin.flush()
    return json.loads(server.stdout.readline())["result"]
def call(tool, /, **arguments):
    reply = ask("tools/call", name=tool, arguments=arguments)
    return reply["isError"], reply["content"][0].get("text") or reply["content"][0]["type"]
def structured(tool, /, **arguments):
    reply = ask("tools/call", name=tool, arguments=arguments)
    return reply["structuredContent"]
ask("initialize")
tools = {t["name"]: t["inputSchema"] for t in ask("tools/list")["tools"]}
print("required:", *(f"{n}({', '.join(t['required'])})" for n, t in tools.items() if t.get("required")))
print("before a session:", *call("windows"), structured("windows")["code"])
print("start:", call("session_start", name="mcp")[0], call("screenshot"))
print("launch:", *(json.loads(t)["windows"][0]["title"] if not e else t for e, t in [call("launch", command="foot -T mcp sleep 60")]))
assert "wait_for_window" in tools and "expect_focus" in tools and "wait_for_change" in tools
assert structured("expect_focus", title="mcp")["success"] is True
assert structured("expect_focus", title="nope")["code"] == "focus_changed"
assert structured("wait_for_window", title="^mc", regex=True, focused=True, timeout=2)["window"]["title"] == "mcp"
assert structured("screenshot", scale=0.5)["width"] == 640
print("command:", *call("i3_command", command="floating enable"))
print("codes:", structured("left_click", coordinate=[5000, 1])["code"], structured("key", text="no-such-key")["code"],
      structured("type", from_command=["false"])["code"], structured("type", from_command=["false"], expect_window={"title": "mcp"})["code"],
      structured("nonsense")["code"])
print("status:", {k: v for k, v in structured("session_status").items() if k in ("user_in_control", "screen", "session")})
# Time per call through MCP, without a model in between: five calls, then the same as one batch.
import time
steps = [("key", {"text": "ctrl+a"}), ("type", {"text": "hello"}), ("key", {"text": "Return"}), ("key", {"text": "b"})]
started = time.monotonic()
for tool, arguments in steps:
    call(tool, **arguments)
call("zoom", region=[0, 0, 400, 300])
one_by_one = time.monotonic() - started
started = time.monotonic()
reply = structured("batch", actions=[{"action": tool, **arguments} for tool, arguments in steps], zoom=[0, 0, 400, 300])
in_a_batch = time.monotonic() - started
print("batch:", reply["success"], reply["done"], reply["width"], "png" not in reply)
print(f"     five calls one by one: {one_by_one * 1000:.0f} ms, in a batch: {in_a_batch * 1000:.0f} ms", file=sys.stderr)
print("stop:", call("session_stop", name="mcp")[0])
print("after it:", *call("windows"))
print("by its name:", *call("windows", session="mcp"))
PY

echo "== closing"
$M '[class="ri3-agent" title="^demo "] kill' >/dev/null
wait_for '[ "$($R session list | field "len(r[\"sessions\"])")" = 0 ]'
check "ends the session" "$($A windows | field "r['code']")" no_session
echo "== $fails failures"
$M exit >/dev/null
