#!/bin/sh
# End-to-end test for AT-SPI accessibility actions (elements, click_element, focus_element, set_text), session privacy
# (the user's windows stay invisible to agent sessions), and a login with `type --command`: the agent never gets what was
# typed, and sees and operates the page after it as before. GTK 3, Qt 6 (when installed) and Chromium.
M=/src/target/debug/ri3-msg
R=/src/target/debug/ri3-agent
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
field() { python3 -c "import json, sys; r = json.load(sys.stdin); print(*[$1])"; }
wait_for() { for _ in $(seq 100); do eval "$1" && return; sleep 0.1; done; echo "FAIL in vain for 10 s: $1"; fails=$((fails + 1)); }

work=$(mktemp -d /tmp/ri3-a11y.XXXXXX)
# Everything the agent gets goes through `ag`, and is searched for the secrets at the end. They all have SECRET in them.
log="$work/agent-output"
ag() { $R --session a11y "$@" | tee -a "$log"; }
# What the test server saw.
events() { python3 -c "import urllib.request, json; ev = json.loads(urllib.request.urlopen('http://127.0.0.1:$HTTP_PORT/events').read()); $1"; }

# Enable AT-SPI on the user's own desktop bus so the privacy test is real: the user's GTK app actually publishes
# an accessibility tree on the user's bus, and the agent session must see none of it.
gdbus call --session -d org.a11y.Bus -o /org/a11y/bus \
    -m org.freedesktop.DBus.Properties.Set org.a11y.Status IsEnabled "<true>" >/dev/null 2>&1 || true

cat >"$work/user_gtk.py" <<'PY'
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk

win = Gtk.Window(title="User Private Window")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
box.add(Gtk.Label(label="TOP_SECRET_USER_DATA"))
box.add(Gtk.Button(label="User Secret Button"))
win.add(box)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
PY

cat >"$work/agent_gtk.py" <<'PY'
import sys
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk

win = Gtk.Window(title="Agent GTK Form")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
lbl = Gtk.Label(label="Status: ready")
entry = Gtk.Entry()
entry.set_text("before")
# What the field holds, for the test to read without the agent seeing it.
entry.connect("changed", lambda e: open(sys.argv[1], "w").write(e.get_text()))
chk = Gtk.CheckButton(label="Agree terms")
btn = Gtk.Button(label="Apply")
btn.connect("clicked", lambda _: lbl.set_text(f"Status: {entry.get_text()} agreed={chk.get_active()}"))
box.pack_start(lbl, False, False, 0)
box.pack_start(entry, False, False, 0)
box.pack_start(chk, False, False, 0)
box.pack_start(btn, False, False, 0)
win.add(box)
win.connect("destroy", Gtk.main_quit)
win.show_all()
Gtk.main()
PY

# Launch the user's private GTK window on the user's desktop.
ACCESSIBILITY_ENABLED=1 python3 "$work/user_gtk.py" >/dev/null 2>&1 &
USER_GTK_PID=$!
wait_for '$M -t get_tree | grep -q "User Private Window"'

echo "== starting agent session"
check "session starts" "$($R session start a11y | field "r['success']")" True
# What the session's bus passes on is limited, so that no app makes another take in a gigabyte.
check "the session's bus refuses a message of 40 MiB" "$(python3 - "$($R --session a11y session_status | field "r['dbus_address']")" <<'PY'
import sys
from gi.repository import Gio, GLib
flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
conn = Gio.DBusConnection.new_for_address_sync(sys.argv[1], flags, None, None)
try:
    conn.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner",
                   GLib.Variant("(s)", ("x" * (40 << 20),)), None, 0, 20000, None)
    print("taken")
except GLib.Error as e:
    print("taken" if "InvalidArgs" in e.message or "valid" in e.message else "refused")
PY
)" refused

echo "== GTK 3 elements, set_text, click_element and privacy"
ag launch "python3 $work/agent_gtk.py $work/gtk-entry" >/dev/null
wait_for 'ag elements | grep -q "Agent GTK Form"'

ag elements >"$work/gtk_elements.json"
check "GTK elements listed" "$(field "r['success'], r['a11y'], any(e['role']=='button' and e['name']=='Apply' for e in r['elements'])" <"$work/gtk_elements.json")" "True True True"
check "GTK tree mode works" "$(ag elements --tree | field "r['success'], 'children' in r['elements'][0]")" "True True"
check "privacy: user window not in agent elements" "$(grep -cE 'User Private Window|TOP_SECRET_USER_DATA|User Secret Button' "$work/gtk_elements.json")" 0

# Verify unknown window id and foreign element ids are rejected, and even if the outer desktop happens to share a
# numeric ConId, the user's window contents are never reachable from inside the agent session.
check "privacy: nonexistent window id rejected" "$(ag elements --window 999999 | field "r['success'], r['code']")" "False not_found"
check "privacy: forged foreign element id rejected" "$(ag click_element --id 99.99/1 | field "r['success'], r['code']")" "False not_found"
# Confirm the user's GTK app really IS published on the user's own AT-SPI bus (so the isolation check above is non-trivial).
check "user desktop really has its own AT-SPI tree" "$(python3 - <<'PY'
from gi.repository import Gio, GLib
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
addr = conn.call_sync("org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress", None, None, 0, 3000, None).unpack()[0]
aconn = Gio.DBusConnection.new_for_address_sync(addr, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
apps = aconn.call_sync("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root", "org.a11y.atspi.Accessible", "GetChildren", None, None, 0, 3000, None).unpack()[0]
names = [aconn.call_sync(d, p, "org.freedesktop.DBus.Properties", "Get", GLib.Variant("(ss)", ("org.a11y.atspi.Accessible", "Name")), None, 0, 3000, None).unpack()[0] for d, p in apps]
print("user_gtk.py" in names and "agent_gtk.py" not in names)
PY
)" True

# Interact with GTK3 controls: set_text via EditableText, toggle checkbox by short id, click Apply by role+name.
gtk_win_id=$(ag windows | field "next(w['id'] for w in r['windows'] if w['title']=='Agent GTK Form')")
chk_id=$(ag elements --role "check box" --name "Agree terms" | field "r['elements'][0]['id']")
gtk_apply_id=$(ag elements --role button --name "Apply" | field "r['elements'][0]['id']")
check "GTK set_text via EditableText" "$(ag set_text --role text --text "hello-gtk" | field "r['success'], r['method']")" "True editable_text"
check "GTK click checkbox by id" "$(ag click_element "$chk_id" | field "r['success'], r['method']")" "True action"
check "GTK click Apply by role and name" "$(ag click_element --role button --name "Apply" | field "r['success'], r['method']")" "True action"
sleep 0.2
check "GTK state updated after click" "$(ag elements --role label | field "r['elements'][0]['name']")" "Status: hello-gtk agreed=True"

if command -v pinentry-qt >/dev/null; then
    echo "== Qt 6 elements"
    ag launch "printf 'SETDESC Qt6 A11y Probe\nGETPIN\n' | pinentry-qt" >/dev/null 2>&1 &
    wait_for 'ag windows | grep -q pinentry-qt'
    sleep 0.5
    check "Qt 6 elements expose label and buttons" "$(ag elements | field "r['success'], any(e['name']=='Qt6 A11y Probe' for e in r['elements']), any(e['name']=='OK' for e in r['elements'])")" "True True True"
    ag click_element --role "push button" --name Cancel >/dev/null
    sleep 0.3
fi

echo "== Chromium"
cat >"$work/server.py" <<'PY'
import http.server, json, sys

events = []

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def do_GET(self):
        kind = "text/html"
        if self.path == "/events":
            body, kind = json.dumps(events), "application/json"
        elif self.path.startswith("/submit"):
            events.append(self.path)
            body = "ok"
        elif self.path.startswith("/big-tree"):
            buttons = "".join(f"<button type='button'>Item {i}</button>" for i in range(400))
            body = f"<!doctype html><html><head><title>Big Tree</title></head><body><div>{buttons}</div></body></html>"
        else:
            # A single-page app, like most banks: signing in replaces the form in the same document.
            body = """<!doctype html><html><head><title>Login</title></head><body><div id="app">
<h1>Sign in</h1>
<label for="u">Username</label> <input id="u" type="text" value="initial" />
<label for="p">Password</label> <input id="p" type="password" />
<button type="button" onclick="
  const value = id => encodeURIComponent(document.getElementById(id).value);
  fetch('/submit?u=' + value('u') + '&p=' + value('p')).then(() => {
    history.pushState({}, '', '/home');
    document.title = 'Account';
    document.getElementById('app').innerHTML = '<h1>Welcome back</h1><button>Forms</button>'
      + '<div style=&quot;width: 900px; height: 300px; background: #ff00ff&quot;></div>';
  });
">Sign In</button>
</div></body></html>"""
        body = body.encode()
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(sys.argv[1], "w") as f:
    f.write(f"{server.server_port}\n")
server.serve_forever()
PY

python3 "$work/server.py" "$work/port" &
SRV_PID=$!
wait_for '[ -s "$work/port" ]'
read -r HTTP_PORT <"$work/port"

# Note: no manual --force-renderer-accessibility passed here; agent session wrapper enables it automatically.
ag launch "chromium --no-sandbox --test-type --no-first-run --disable-gpu http://127.0.0.1:$HTTP_PORT/login" >/dev/null
wait_for 'ag elements --interactive | grep -q "Sign In"'

ag elements --interactive >"$work/web_elements.json"
check "Chromium elements include URL and form fields" "$(field "r['success'], r.get('url')=='http://127.0.0.1:$HTTP_PORT/login', any(e['role']=='entry' and e['name']=='Username' for e in r['elements']), any(e['role']=='password text' and e['name']=='Password' for e in r['elements']), any(e['role']=='button' and e['name']=='Sign In' for e in r['elements'])" <"$work/web_elements.json")" "True True True True True"
check "privacy: user window not in Chromium elements" "$(grep -cE 'User Private Window|TOP_SECRET_USER_DATA' "$work/web_elements.json")" 0
check "set_text refuses password field" "$(ag set_text --role "password text" --text SECRETsettext | field "r['success'], r['code']")" "False invalid_params"

# Strict id->window binding: GTK button id must be rejected when --window points to Chromium.
chr_win_id=$(ag windows | field "next(w['id'] for w in r['windows'] if w['app_id']=='chromium')")
check "id from GTK window rejected with Chromium --window" "$(ag click_element --id "$gtk_apply_id" --window "$chr_win_id" | field "r['success'], r['code']")" "False not_found"
check "id from GTK window accepted with its own --window" "$(ag focus_element --id "$gtk_apply_id" --window "$gtk_win_id" | field "r['success']")" True
ag i3_command "[con_id=$chr_win_id] focus" >/dev/null
sleep 0.2

echo "== a login with type --command, and on with the page"
# Everything after the password works as before it, on the login page and on the one it leads to: the picture, the
# title, the page's text, clicks (2027-01-02: ri3 hid all of it, for good where the login stayed in the same document).
secret="SECREThunter2-ąż 🐴"
ag focus_element --role entry --name Username >/dev/null
ag key ctrl+a >/dev/null
check "the user name" "$(ag type --command printf '%s\n' SECRETalice | field "r['success']")" True
ag key Tab >/dev/null
check "the password" "$(ag type --command printf '%s\n' "$secret" | field "r['success']")" True
white() { python3 /src/tests/e2e/png.py "$1" 1000 700; }
check "a picture of the login page" "$(ag screenshot -o "$work/login.png" | field "r['success']") $(white "$work/login.png")" "True ffffff"
check "its title" "$(ag windows | field "[w['title'] for w in r['windows'] if w['id']==$chr_win_id]")" "['Login - Chromium']"
check "its elements" "$(ag elements --role button --name "Sign In" | field "r['success'], r['count']")" "True 1"
echo '{"actions":[
  {"action":"click_element","role":"button","name":"Sign In"},
  {"action":"wait_for_window","title":"Account - Chromium","timeout":5},
  {"action":"wait_for_element","role":"heading","name":"Welcome back"},
  {"action":"click_element","role":"button","name":"Forms"}
],"screenshot":true}' | ag batch -o "$work/account.png" >"$work/account.json"
check "signing in, and on in the same document" "$(field "r['success'], r.get('code'), r['done']" <"$work/account.json")" "True None 4"
check "the picture shows the new page" "$([ "$(python3 /src/tests/e2e/png.py "$work/account.png" box ff00ff)" = none ] || echo shown)" shown
check "the page got both" "$(events "from urllib.parse import unquote; print(unquote(ev[-1]))")" "/submit?u=SECRETalice&p=$secret"

echo "== bounds"
ag key ctrl+l >/dev/null
ag type "http://127.0.0.1:$HTTP_PORT/big-tree
" >/dev/null
wait_for 'ag windows | grep -q "Big Tree"'
wait_for '[ "$(ag elements --role button | field "r[\"success\"]")" = True ]'
check "large tree bounded and truncated" "$(ag elements --role button | field "r['success'], r['truncated'], r['count'] <= 100")" "True True True"

echo "== MCP accessibility tools"
python3 - "$R" "$log" <<'PY'
import json, subprocess, sys
server = subprocess.Popen([sys.argv[1], "mcp", "--session", "a11y"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
log = open(sys.argv[2], "a")
def ask(method, **params):
    server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n")
    server.stdin.flush()
    line = server.stdout.readline()
    log.write(line)
    return json.loads(line)["result"]
def call(tool, **arguments):
    return ask("tools/call", name=tool, arguments=arguments)["structuredContent"]

ask("initialize")
names = {t["name"] for t in ask("tools/list")["tools"]}
for req in ("elements", "click_element", "focus_element", "set_text"):
    assert req in names, f"missing MCP tool {req}"
els = call("elements", interactive=True)
assert els["success"] and els["a11y"] and any(e["role"] == "button" for e in els["elements"]), els
typed = call("type", from_command=["printf", "SECRETmcp"])
assert typed["success"], typed
assert call("screenshot")["success"]
print("ok   MCP tools elements/type from_command/screenshot: True")
server.terminate()
PY

check "no secret in anything the agent got" "$(grep -c SECRET "$log")" 0

echo "== cleanup"
check "session stops cleanly" "$($R session stop a11y | field "r['success']")" True
kill "$SRV_PID" "$USER_GTK_PID" 2>/dev/null || true
rm -rf "$work"
echo "== $fails failures"
$M exit >/dev/null
