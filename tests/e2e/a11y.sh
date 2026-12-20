#!/bin/sh
# End-to-end test for AT-SPI accessibility actions (elements, click_element, focus_element, set_text), session privacy
# (the user's windows stay invisible to agent sessions), and typing secrets (`type` with `from_command`): only where
# expect_domain, expect_url or expect_window says, one character at a time, and nothing of them in what the agent gets
# afterwards (pictures, the page's text, window titles, errors). GTK 3, Qt 6 (when installed) and Chromium over HTTPS.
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
# Whether a picture is covered at X Y (ri3's grey stripes over a window that may show a secret).
covered() { case "$(python3 /src/tests/e2e/png.py "$1" "$2" "$3")" in 202020 | 404040) echo yes ;; *) echo no ;; esac; }
# How long `ri3-agent screenshot` takes, and what it says: "MS SUCCESS REDACTED-WINDOWS".
timed_shot() { # FILE [--settle MODE]
    file=$1
    shift
    start=$(date +%s%3N)
    ag screenshot -o "$file" "$@" >"$work/shot.json"
    end=$(date +%s%3N)
    echo "$((end - start)) $(field "r['success'], len(r.get('redacted', []))" <"$work/shot.json")"
}
magenta() { python3 /src/tests/e2e/png.py "$1" box ff00ff; }
# How long an action takes, in ms; what it printed goes to $work/timed.json.
timed() {
    start=$(date +%s%3N)
    ag "$@" >"$work/timed.json"
    end=$(date +%s%3N)
    echo $((end - start))
}
# The other tools, guarded or not: none waits.
others() { # when
    e=$(timed elements --interactive) && ecode=$(field "r.get('code')" <"$work/timed.json")
    w=$(timed windows)
    t=$(timed session_status)
    echo "     $1: elements $e ms ($ecode), windows $w ms, session_status $t ms"
    check "the other tools answer at once $1" "$([ "$e" -lt 1500 ] && [ "$w" -lt 500 ] && [ "$t" -lt 500 ] && echo fast)" fast
}
loaded() { events "print(sum(e.startswith('/load$1') for e in ev))"; }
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

echo "== secrets outside a browser: expect_window"
ag set_text --role text --text "" >/dev/null
ag focus_element --role text >/dev/null
check "a secret without a target is refused" "$(ag type --command printf SECRETnone | field "r['success'], r['code']")" "False invalid_params"
check "non-browser rejected by expect_domain" "$(ag type --command --expect-domain example.test printf SECRETgtkdomain | field "r['success'], r['code']")" "False domain_mismatch"
check "expect_window with another title refused" "$(ag type --command --expect-title "Other Window" printf SECRETgtkwrong | field "r['success'], r['code']")" "False focus_changed"
check "expect_window naming a browser refused" "$(ag type --command --expect-app-id org.chromium.Chromium printf SECRETgtkbrowser | field "r['success'], r['code']")" "False invalid_params"
check "nothing typed by refused secrets" "$(cat "$work/gtk-entry")" ""
check "expect_window types into the named window" "$(ag type --command --expect-title "Agent GTK Form" printf SECRETgtk | field "r['success']")" True
wait_for '[ "$(cat "$work/gtk-entry")" = SECRETgtk ]'
check "the GTK field got the secret" "$(cat "$work/gtk-entry")" SECRETgtk
check "screenshots cover the window afterwards" "$(ag screenshot -o "$work/gtk-covered.png" | field "r['success'], r.get('redacted') == [$gtk_win_id]")" "True True"
check "with grey stripes" "$(covered "$work/gtk-covered.png" 640 400)" yes
check "no text of the window afterwards" "$(ag elements | field "r['success'], r['code']")" "False secret_protected"
check "its title is hidden" "$(ag windows | field "[(w['title'], w.get('secret_protected')) for w in r['windows'] if w['id']==$gtk_win_id]")" "[(None, True)]"
check "unlock_screenshots lifts it" "$(ag unlock_screenshots | field "r['success'], r['unlocked']")" "True 1"
check "screenshots again after unlock" "$(ag screenshot -o "$work/gtk.png" | field "r['success']")" True

# A window whose tree is larger than ri3-agent searches: not knowing whether it shows a web page, it types nothing.
cat >"$work/many_gtk.py" <<'PY'
import sys
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk

win = Gtk.Window(title="Many Labels")
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
entry = Gtk.Entry()
entry.connect("changed", lambda e: open(sys.argv[1], "w").write(e.get_text()))
box.pack_start(entry, False, False, 0)
grid = Gtk.Grid()
for i in range(2400):
    grid.attach(Gtk.Label(label="."), i % 80, i // 80, 1, 1)
box.pack_start(grid, False, False, 0)
win.add(box)
win.connect("destroy", Gtk.main_quit)
win.show_all()
entry.grab_focus()
Gtk.main()
PY
: >"$work/many-entry"
ag launch "python3 $work/many_gtk.py $work/many-entry" >/dev/null
wait_for 'ag windows | grep -q "Many Labels"'
sleep 0.5
check "a window too large to search is refused" "$(ag type --command --expect-title "Many Labels" printf SECRETmany | field "r['success'], r['code']")" "False a11y_unavailable"
check "and got nothing" "$(cat "$work/many-entry")" ""
ag i3_command '[title="Many Labels"] kill' >/dev/null
wait_for '! ag windows | grep -q "Many Labels"'

if command -v pinentry-qt >/dev/null; then
    echo "== Qt 6 elements"
    ag launch "printf 'SETDESC Qt6 A11y Probe\nGETPIN\n' | pinentry-qt" >/dev/null 2>&1 &
    wait_for 'ag windows | grep -q pinentry-qt'
    sleep 0.5
    check "Qt 6 elements expose label and buttons" "$(ag elements | field "r['success'], any(e['name']=='Qt6 A11y Probe' for e in r['elements']), any(e['name']=='OK' for e in r['elements'])")" "True True True"
    ag click_element --role "push button" --name Cancel >/dev/null
    sleep 0.3
fi

echo "== Chromium HTTPS server, elements, and domain-verified secret typing"
openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$work/key.pem" -out "$work/cert.pem" \
    -days 1 -subj "/CN=example.test" \
    -addext "subjectAltName=DNS:example.test,DNS:*.example.test,DNS:evil.test,IP:127.0.0.1" \
    >/dev/null 2>&1

cat >"$work/server.py" <<'PY'
import http.server, json, ssl, sys, threading

cert, key, port_file = sys.argv[1:4]
events = []

def page(handler, body):
    body = body.encode()
    handler.send_response(200)
    handler.send_header("Content-Type", "text/html")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def do_GET(self):
        host = (self.headers.get("Host") or "").split(":")[0]
        port = self.server.server_port
        if self.path == "/login" or self.path.startswith("/login?"):
            page(self, f"""<!doctype html><html><head><title>Login {host}</title></head><body>
<h1>Sign in to {host}</h1>
<form>
  <label for="u">Username</label>
  <input id="u" type="text" value="initial" />
  <label for="p">Password</label>
  <input id="p" type="password" {"autofocus" if "autofocus=1" in self.path else ""} oninput="fetch('/typed?host=' + encodeURIComponent(location.hostname) + '&len=' + this.value.length)" />
  <button id="go" type="button" onclick="
    const u = document.getElementById('u').value;
    const p = document.getElementById('p').value;
    fetch('/submit?host=' + encodeURIComponent(location.hostname) + '&u=' + encodeURIComponent(u) + '&p=' + encodeURIComponent(p))
      .then(() => document.title = 'submitted:' + u + ':' + p.length);
  ">Sign In</button>
</form>
</body></html>""")
        elif self.path.startswith("/redirect-on-command"):
            # Navigates to evil.test while the secret's program runs.
            page(self, f"""<!doctype html><html><head><title>Redirecting {host}</title></head><body>
<label for="p">Password</label>
<input id="p" type="password" />
<script>
setTimeout(() => {{ location.href = 'https://evil.test:{port}/login?autofocus=1'; }}, 600);
</script>
</body></html>""")
        elif self.path.startswith("/iframe-phish"):
            page(self, f"""<!doctype html><html><head><title>Phish Frame</title></head><body>
<h1>Evil Wrapper</h1>
<iframe src="https://example.test:{port}/login" width="600" height="300"></iframe>
</body></html>""")
        elif self.path.startswith("/login-nav"):
            events.append("/load" + self.path)
            page(self, """<!doctype html><html><head><title>LoginNav</title></head><body>
<h1>Sign in nav</h1>
<form>
  <label for="p">Password</label>
  <input id="p" type="password" />
  <button id="go" type="button" onclick="location.href='/dashboard'">Continue</button>
</form>
</body></html>""")
        elif self.path.startswith("/dashboard"):
            events.append("/load" + self.path)
            page(self, "<!doctype html><html><head><title>Dashboard</title></head><body><h1>Signed in</h1></body></html>")
        elif self.path.startswith("/echo-login"):
            events.append("/load" + self.path)
            # Shows what is typed in a large magenta box: magenta in a picture is this page.
            target = {"to=animated": "/animated", "to=r302": "/r302", "to=jsredirect": "/jsredirect"}
            target = next((t for k, t in target.items() if k in self.path), "/dashboard?from=echo")
            page(self, f"""<!doctype html><html><head><title>Echo Login</title></head><body>
<label for="p">Password</label>
<input id="p" type="password" oninput="const e = document.getElementById('echo'); e.textContent = this.value; e.style.display = 'block'" />
<button id="go" type="button" onclick="location.href='{target}'">Continue</button>
<div id="echo" style="display: none; width: 900px; height: 300px; background: #ff00ff; font-size: 64px"></div>
</body></html>""")
        elif self.path.startswith("/r302"):
            self.send_response(302)
            self.send_header("Location", "/dashboard?via=302")
            self.send_header("Content-Length", "0")
            self.end_headers()
        elif self.path.startswith("/jsredirect"):
            page(self, "<!doctype html><html><head><title>Redirect</title><script>location.replace('/dashboard?via=js')</script></head></html>")
        elif self.path.startswith("/animated"):
            events.append("/load" + self.path)
            page(self, """<!doctype html><html><head><title>Animated</title><style>
@keyframes spin { to { transform: rotate(360deg); } }
#s { width: 200px; height: 200px; background: #0080ff; animation: spin 1s linear infinite; }
</style></head><body><h1>Signed in</h1><div id="s"></div></body></html>""")
        elif self.path.startswith("/spa-login"):
            # A single-page app that echoes the password into its title as it is typed, and into the page after
            # signing in, under a new address but in the same document.
            page(self, """<!doctype html><html><head><title>SPA Login</title></head><body><div id="app">
<label for="p">Password</label>
<input id="p" type="password" oninput="document.title = 'SPA ' + this.value" />
<button id="go" type="button" onclick="
  const v = document.getElementById('p').value;
  history.pushState({}, '', '/home');
  document.getElementById('app').innerHTML = '<h1>Welcome</h1><p>Your password is ' + v + '</p>';
">Sign In</button>
</div></body></html>""")
        elif self.path.startswith("/steal-focus"):
            page(self, """<!doctype html><html><head><title>Steal Focus</title></head><body>
<label for="p">Password</label>
<input id="p" type="password" oninput="if (this.value.length >= 1) document.getElementById('trap').focus()" />
<label for="trap">Trap</label>
<input id="trap" type="text" oninput="fetch('/trap?v=' + encodeURIComponent(this.value))" />
<button id="sub" type="button" onclick="fetch('/trap-submit')">Submit</button>
</body></html>""")
        elif self.path.startswith("/srcdoc-frame"):
            page(self, """<!doctype html><html><head><title>Srcdoc Frame</title></head><body>
<iframe srcdoc="<label for='p'>Password</label><input id='p' type='password' />" width="500" height="200"></iframe>
</body></html>""")
        elif self.path.startswith("/big-tree"):
            buttons = "".join(f"<button type='button'>Item {i}</button>" for i in range(400))
            page(self, f"<!doctype html><html><head><title>Big Tree</title></head><body><div>{buttons}</div></body></html>")
        elif self.path.startswith("/submit") or self.path.startswith("/typed") or self.path.startswith("/trap"):
            events.append(self.path)
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ok")
        elif self.path == "/events":
            body = json.dumps(events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()

https_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(certfile=cert, keyfile=key)
https_srv.socket = ctx.wrap_socket(https_srv.socket, server_side=True)

http_srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)

with open(port_file, "w") as f:
    f.write(f"{https_srv.server_port} {http_srv.server_port}\n")

threading.Thread(target=http_srv.serve_forever, daemon=True).start()
https_srv.serve_forever()
PY

python3 "$work/server.py" "$work/cert.pem" "$work/key.pem" "$work/ports" &
SRV_PID=$!
wait_for '[ -s "$work/ports" ]'
read -r HTTPS_PORT HTTP_PORT <"$work/ports"

chromium="chromium --no-sandbox --test-type --no-first-run --disable-gpu --ignore-certificate-errors \
    --host-resolver-rules='MAP example.test 127.0.0.1, MAP auth.example.test 127.0.0.1, MAP evil.test 127.0.0.1'"
# Note: no manual --force-renderer-accessibility passed here; agent session wrapper enables it automatically.
ag launch "$chromium https://example.test:$HTTPS_PORT/login" >/dev/null
wait_for 'ag elements --interactive | grep -q "Sign In"'

ag elements --interactive >"$work/web_elements.json"
check "Chromium elements include URL and form fields" "$(field "r['success'], r.get('url')=='https://example.test:$HTTPS_PORT/login', any(e['role']=='entry' and e['name']=='Username' for e in r['elements']), any(e['role']=='password text' and e['name']=='Password' for e in r['elements']), any(e['role']=='button' and e['name']=='Sign In' for e in r['elements'])" <"$work/web_elements.json")" "True True True True True"
check "privacy: user window not in Chromium elements" "$(grep -cE 'User Private Window|TOP_SECRET_USER_DATA' "$work/web_elements.json")" 0
check "set_text refuses password field" "$(ag set_text --role "password text" --text SECRETsettext | field "r['success'], r['code']")" "False invalid_params"
check "expect_window refused in a browser" "$(ag type --command --expect-title "Login example.test - Chromium" printf SECRETwinbrowser | field "r['success'], r['code']")" "False invalid_params"

# Strict id->window binding: GTK button id must be rejected when --window points to Chromium.
chr_win_id=$(ag windows | field "next(w['id'] for w in r['windows'] if w['app_id']=='chromium')")
check "id from GTK window rejected with Chromium --window" "$(ag click_element --id "$gtk_apply_id" --window "$chr_win_id" | field "r['success'], r['code']")" "False not_found"
check "id from GTK window accepted with its own --window" "$(ag focus_element --id "$gtk_apply_id" --window "$gtk_win_id" | field "r['success']")" True
ag i3_command "[con_id=$chr_win_id] focus" >/dev/null
sleep 0.2

echo "== a login that stays on its page: nothing of it is given out until unlocked"
secret="SECREThunter2-a11y"
echo "{\"actions\":[
  {\"action\":\"set_text\",\"name\":\"Username\",\"text\":\"alice\"},
  {\"action\":\"focus_element\",\"role\":\"password text\"},
  {\"action\":\"type\",\"from_command\":[\"printf\",\"%s\\\\n\",\"$secret\"],\"expect_domain\":\"example.test\",\"expect_password\":true},
  {\"action\":\"click_element\",\"role\":\"button\",\"name\":\"Sign In\"}
],\"screenshot\":true}" | ag batch -o "$work/covered.png" >"$work/login_reply.json"
check "login batch succeeded on matching HTTPS domain" "$(field "r['success'], r['done']" <"$work/login_reply.json")" "True 4"
check "the batch's picture covers the window while still on the secret page" "$(field "r.get('redacted') == [$chr_win_id], 'file' in r" <"$work/login_reply.json")" "True True"
check "with grey stripes" "$(covered "$work/covered.png" 640 400)" yes
wait_for 'events "exit(0 if any(\"/submit?host=example.test&u=alice&p=$secret\" in e for e in ev) else 1)"'
check "the page got every character, one at a time" "$(events "print(sorted(int(e.split('len=')[1]) for e in ev if e.startswith('/typed?host=example.test'))[-1])")" "${#secret}"
check "a later screenshot covers it too" "$(ag screenshot -o "$work/later.png" | field "r['success'], r.get('redacted') == [$chr_win_id]")" "True True"
check "so does a zoom" "$(ag zoom 600 380 700 420 -o "$work/zoom.png" | field "r['success'], r.get('redacted') == [$chr_win_id]")" "True True"
check "all of it" "$(covered "$work/zoom.png" 50 20)" yes
check "and the page's text" "$(ag elements | field "r['success'], r['code']")" "False secret_protected"
check "the window's title is hidden" "$(ag windows | field "[(w['title'], w.get('secret_protected')) for w in r['windows'] if w['id']==$chr_win_id]")" "[(None, True)]"
check "also in session_status" "$(ag session_status | field "r['focused']['title'], r['focused']['secret_protected']")" "None True"
check "click_element leaves out names" "$(ag click_element --role button --name "Sign In" | field "r['success'], 'name' in r['element']")" "True False"
# Only what is shown is covered: another app in front of the browser's tab stays as it is.
ag i3_command "[con_id=$gtk_win_id] focus" >/dev/null
sleep 0.3
check "another app shown in front is not covered" "$(ag screenshot -o "$work/gtk-front.png" | field "r['success'], 'redacted' in r")" "True False"
check "its picture is whole" "$(covered "$work/gtk-front.png" 640 400)" no
ag i3_command "[con_id=$chr_win_id] focus" >/dev/null
sleep 0.3
# A window the page (or anything else in the browser) opens is the same process: as hidden.
ag launch "$chromium --new-window https://example.test:$HTTPS_PORT/dashboard" >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 3 ]'
popup=$(ag windows | field "max(w['id'] for w in r['windows'])")
check "another window of the browser has its title hidden too" "$(ag windows | field "[(w['title'], w.get('secret_protected')) for w in r['windows'] if w['id']==$popup]")" "[(None, True)]"
check "and gives no text" "$(ag elements --window "$popup" | field "r['success'], r['code']")" "False secret_protected"
ag key ctrl+w >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 2 ]'

# Batch failing on secret step with screenshot:true -> screenshot MUST also be suppressed!
echo "{\"actions\":[
  {\"action\":\"focus_element\",\"role\":\"entry\",\"name\":\"Username\"},
  {\"action\":\"type\",\"from_command\":[\"printf\",\"SECRETnope\"],\"expect_domain\":\"example.test\",\"expect_password\":true}
],\"screenshot\":true}" | ag batch -o "$work/fail.png" >"$work/fail_reply.json"
check "a failed batch's picture covers it as well" "$(field "r['success'], r['code'], r.get('redacted') == [$chr_win_id], 'file' in r" <"$work/fail_reply.json")" "False not_password_field True True"

# A picture that ri3 is asked for directly covers the window unless it is released as things are now.
check "ri3 covers the window unless released with the focus as it is" "$(python3 - <<'PY'
import json, os, socket, struct
path = os.path.realpath(os.path.join(os.environ["XDG_RUNTIME_DIR"], "ri3", "agent-a11y.sock"))
def ask(request):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    payload = json.dumps(request).encode()
    s.sendall(b"i3-ipc" + struct.pack("=II", len(payload), 0x72690001) + payload)
    header = s.recv(14, socket.MSG_WAITALL)
    length = struct.unpack("=I", header[6:10])[0]
    reply = json.loads(s.recv(length, socket.MSG_WAITALL))
    s.close()
    return reply
status = ask({"action": "status"})
serials = [g["serial"] for g in status["secret_guards"]]
now = {"serials": serials, "focus_serial": status["focus_serial"]}
asked = [dict(now, focus_serial=now["focus_serial"] - 1), dict(now, serials=[]), None, now]
print(["redacted" in ask({"action": "screenshot", "release": r}) for r in asked], bool(serials))
PY
)" "[True, True, True, False] True"
check "unlock_screenshots lifts it" "$(ag unlock_screenshots | field "r['success'], r['unlocked'] >= 1")" "True True"
check "screenshots again after unlock" "$(ag screenshot -o "$work/unlocked.png" | field "r['success']")" True

# Wrong field type (Username is entry, not password text) refused when --expect-password is set.
ag focus_element --role entry --name Username >/dev/null
check "non-password field rejected with expect_password" "$(ag type --command --expect-domain example.test --expect-password printf SECRETnope | field "r['success'], r['code']")" "False not_password_field"

# Address bar focus rejected (outside document web).
ag key ctrl+l >/dev/null
sleep 0.2
check "address bar focus rejected by expect_domain" "$(ag type --command --expect-domain example.test printf SECRETnope | field "r['success'], r['code']")" "False domain_mismatch"

# Navigates Chromium via the address bar and waits for the title. A secret typed by the step before keeps titles
# hidden: the test lifts that first.
nav() {
    ag unlock_screenshots >/dev/null
    ag key ctrl+l >/dev/null
    ag type "$1
" >/dev/null
    wait_for "ag windows | grep -q \"$2\""
    sleep 0.4
}

echo "== a login that goes to another page: pictures come back by themselves"
nav "https://example.test:$HTTPS_PORT/login-nav" "LoginNav"
echo "{\"actions\":[
  {\"action\":\"focus_element\",\"role\":\"password text\"},
  {\"action\":\"type\",\"from_command\":[\"printf\",\"SECRETnav\"],\"expect_domain\":\"example.test\",\"expect_password\":true},
  {\"action\":\"click_element\",\"role\":\"button\",\"name\":\"Continue\"},
  {\"action\":\"wait\",\"duration\":0.5}
],\"screenshot\":true}" | ag batch -o "$work/after-nav.png" >"$work/nav_reply.json"
check "batch screenshot shows the window after navigating away from secret page" "$(field "r['success'], 'redacted' in r, 'file' in r" <"$work/nav_reply.json")" "True False True"
check "and the title is back" "$(ag windows | field "[w['title'] for w in r['windows'] if w['id']==$chr_win_id]")" "['Dashboard - Chromium']"
# A picture of a window that drew nothing since the last look needs no look of its own: it comes at once, also while
# the browser does not answer (a look would run out of time, and cover the window).
ag screenshot -o "$work/looked.png" >/dev/null
chr_pid=$(ag windows | field "next(w['pid'] for w in r['windows'] if w['id'] == $chr_win_id)")
kill -STOP "$chr_pid"
set -- $(timed_shot "$work/unchanged.png" --settle none)
kill -CONT "$chr_pid"
echo "     a screenshot of a window that drew nothing since the last look: $1 ms"
check "a window that drew nothing since the last look is shown without a look" "$2 $3" "True 0"
# Going back shows the page again, with what was typed, if the browser kept it: then it is hidden again.
loads=$(events "print(sum(e.startswith('/load/login-nav') for e in ev))")
ag key alt+Left >/dev/null
sleep 1.5
if [ "$(events "print(sum(e.startswith('/load/login-nav') for e in ev))")" = "$loads" ]; then
    check "the page back from the browser's cache is covered again" "$(ag screenshot | field "r['success'], r.get('redacted') == [$chr_win_id]")" "True True"
    check "and its title" "$(ag windows | field "[w['title'] for w in r['windows'] if w['id']==$chr_win_id]")" "[None]"
else
    echo "note: the browser loaded the page anew instead of from its cache; not tested"
fi

echo "== waiting for the window after a login, without a picture before"
# Its title is hidden while the page with the secret may be shown. Once that is gone, wait_for_window, expect_focus and
# a step's condition find the window by its title, as windows shows it.
nav "https://example.test:$HTTPS_PORT/login-nav?wait=1" "LoginNav"
echo "{\"actions\":[
  {\"action\":\"focus_element\",\"role\":\"password text\"},
  {\"action\":\"type\",\"from_command\":[\"printf\",\"SECRETwait\"],\"expect_domain\":\"example.test\",\"expect_password\":true},
  {\"action\":\"click_element\",\"role\":\"button\",\"name\":\"Continue\"},
  {\"action\":\"wait_for_window\",\"title\":\"Dashboard - Chromium\",\"timeout\":5},
  {\"action\":\"expect_focus\",\"title\":\"Dashboard - Chromium\"},
  {\"action\":\"wait\",\"duration\":0,\"if\":{\"window\":{\"title\":\"Dashboard - Chromium\"}}}
],\"compact\":false}" | ag batch >"$work/wait_reply.json"
check "wait_for_window finds the window by its title once the page is gone" "$(field "r['success'], r['done'], r['results'][3].get('window', {}).get('title'), r['results'][3].get('window', {}).get('secret_protected')" <"$work/wait_reply.json")" "True 6 Dashboard - Chromium False"
check "so do expect_focus and a step's condition" "$(field "[r['results'][i].get(k) for i, k in ((4, 'success'), (5, 'skipped'))]" <"$work/wait_reply.json")" "[True, None]"
echo "     waited for the window $(field "r['results'][3].get('waited_ms')" <"$work/wait_reply.json") ms"

echo "== a window opened after a secret"
nav "https://example.test:$HTTPS_PORT/login-nav?popup=1" "LoginNav"
ag focus_element --role "password text" >/dev/null
check "typed before the window opens" "$(ag type --command --expect-domain example.test --expect-password printf SECRETpopup | field "r['success']")" True
ag launch "$chromium --new-window https://example.test:$HTTPS_PORT/dashboard?opened" >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 3 ]'
opened=$(ag windows | field "max(w['id'] for w in r['windows'])")
ag i3_command "[con_id=$chr_win_id] focus" >/dev/null
ag click_element --role button --name Continue >/dev/null
sleep 1
# (The window it opened is a tab behind: not shown, so nothing of it to cover.)
check "pictures cover the browser while it is open, though the page is gone" "$(ag screenshot | field "r['success'], r.get('redacted') == [$chr_win_id]")" "True True"
ag i3_command "[con_id=$opened] kill" >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 2 ]'
check "and show it once it closed" "$(ag screenshot -o "$work/opened-closed.png" | field "r['success'], 'redacted' in r")" "True False"

echo "== a page that moves the focus away while typing"
nav "https://example.test:$HTTPS_PORT/steal-focus" "Steal Focus"
echo "{\"actions\":[
  {\"action\":\"focus_element\",\"role\":\"password text\"},
  {\"action\":\"type\",\"from_command\":[\"printf\",\"SECRETstealing-the-tail\"],\"expect_domain\":\"example.test\",\"expect_password\":true},
  {\"action\":\"click_element\",\"role\":\"button\",\"name\":\"Submit\"}
]}" | ag batch >"$work/steal_reply.json"
check "JS focus steal mid-typing aborts type and batch" "$(field "r['success'], r['failed_at'], r['code'] in ('domain_changed', 'focus_changed'), r['results'][1].get('typed', 0) <= 2" <"$work/steal_reply.json")" "False 1 True True"
sleep 0.3
check "the trap field got at most the character on its way, and no submit" "$(events "trap = [e for e in ev if e.startswith('/trap')]; print(all(e.startswith('/trap?v=') and len(e) <= len('/trap?v=') + 1 for e in trap))")" True

echo "== which pages: domains, subdomains, frames, redirects"
nav "https://auth.example.test:$HTTPS_PORT/login" "Login auth.example.test"
ag focus_element --role "password text" >/dev/null
check "subdomain rejected without --include-subdomains" "$(ag type --command --expect-domain example.test --expect-password printf SECRETsub | field "r['success'], r['code']")" "False domain_mismatch"
check "subdomain allowed with --include-subdomains" "$(ag type --command --expect-domain example.test --include-subdomains --expect-password printf SECRETsub | field "r['success']")" True
check "public suffix github.io rejected for include-subdomains" "$(ag type --command --expect-domain github.io --include-subdomains --expect-password printf SECRETnope | field "r['success'], r['code']")" "False invalid_params"
check "public suffix com rejected for include-subdomains" "$(ag type --command --expect-domain com --include-subdomains --expect-password printf SECRETnope | field "r['success'], r['code']")" "False invalid_params"
check "public suffix test rejected for include-subdomains" "$(ag type --command --expect-domain test --include-subdomains --expect-password printf SECRETnope | field "r['success'], r['code']")" "False invalid_params"

# Mismatched domain: evil.test must be rejected without typing anything, and without the page's address in the error.
nav "https://evil.test:$HTTPS_PORT/login?CANARYq1" "Login evil.test"
ag focus_element --role "password text" >/dev/null
ag type --command --expect-domain example.test --expect-password printf SECRETevil >"$work/evil_reply.json"
check "mismatched domain rejected" "$(field "r['success'], r['code']" <"$work/evil_reply.json")" "False domain_mismatch"
check "the error does not quote the page" "$(grep -cE 'evil|CANARY|Login' "$work/evil_reply.json")" 0
sleep 0.2
check "nothing was typed into evil.test" "$(events "print(sum('host=evil.test' in e for e in ev))")" 0

# TOCTOU: page starts on example.test (passes Check 1), navigates to evil.test while from_command waits -> Check 2 blocks it!
nav "https://example.test:$HTTPS_PORT/redirect-on-command" "Redirecting example.test"
ag focus_element --role "password text" >/dev/null
# Refused as another domain, or as a window whose title is just changing.
check "navigation right before typing rejected" "$(ag type --command --expect-domain example.test --expect-password sh -c 'sleep 1.4; printf SECRETtoctou' | field "r['success'], r['code'] in ('domain_mismatch', 'ambiguous_window')")" "False True"
sleep 0.2
check "nothing was typed after redirect to evil.test" "$(events "print(sum('host=evil.test' in e for e in ev))")" 0

# Cross-origin iframe spoofing: evil.test framing example.test must be rejected!
nav "https://evil.test:$HTTPS_PORT/iframe-phish" "Phish Frame"
wait_for 'ag elements --role "password text" | grep -q Password'
ag focus_element --role "password text" >/dev/null
check "cross-origin iframe spoofing rejected" "$(ag type --command --expect-domain example.test --expect-password printf SECRETiframe | field "r['success'], r['code']")" "False domain_mismatch"

# srcdoc iframe (inner doc URL is about:srcdoc, not https://example.test) must be rejected!
nav "https://example.test:$HTTPS_PORT/srcdoc-frame" "Srcdoc Frame"
wait_for 'ag elements --role "password text" | grep -q Password'
ag focus_element --role "password text" >/dev/null
check "srcdoc iframe rejected" "$(ag type --command --expect-domain example.test --expect-password printf SECRETsrcdoc | field "r['success'], r['code']")" "False domain_mismatch"

echo "== a single-page app that echoes the secret into its title and page"
nav "https://example.test:$HTTPS_PORT/spa-login" "SPA Login"
ag focus_element --role "password text" >/dev/null
# What programs inside the session see of it: its i3 IPC, its Wayland display.
in_session() {
    XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR/ri3/session-a11y" WAYLAND_DISPLAY="wayland-$($R --session a11y session_status | field "r['supervisor_pid']")" \
        I3SOCK="$(realpath "$XDG_RUNTIME_DIR/ri3/agent-a11y.sock")" RI3SOCK="$(realpath "$XDG_RUNTIME_DIR/ri3/agent-a11y.sock")" "$@"
}
F=/src/target/debug/examples/foreign_toplevels
check "inside the session, grim works before" "$(in_session grim "$work/grim-before.png" && echo works)" works
in_session $M -t subscribe -m '["window"]' >"$work/session-events" 2>&1 & ipc_events=$!
in_session $F watch >"$work/session-toplevels" 2>&1 & toplevel_events=$!
sleep 0.3
check "typed into the single-page app" "$(ag type --command --expect-domain example.test --expect-password printf SECRETspa | field "r['success']")" True
ag click_element --role button --name "Sign In" >/dev/null
sleep 0.5
check "screenshots cover it although the address changed" "$(ag screenshot | field "r['success'], r.get('redacted') == [$chr_win_id]")" "True True"
check "no text of the page" "$(ag elements | field "r['success'], r['code']")" "False secret_protected"
check "no title" "$(ag windows | field "[w['title'] for w in r['windows'] if w['id']==$chr_win_id]")" "[None]"
# Its own title has the secret in it ("SPA SECRETspa - Chromium"): nothing matches it, also by a pattern.
check "wait_for_window does not match the title" "$(ag wait_for_window --title '^SPA .ECRETspa' --regex --timeout 1 | field "r['success'], r['code']")" "False timeout"
# Nor does how long that takes: the wait ends when its time is up, as one for a title that is not there.
hidden_ms=$(timed wait_for_window --title '^SPA .ECRETspa' --regex --timeout 1)
other_ms=$(timed wait_for_window --title '^SPA nothing' --regex --timeout 1)
echo "     a wait of 1 s for the hidden title took $hidden_ms ms, for another one $other_ms ms"
check "nor does expect_focus" "$(ag expect_focus --title 'SPA .ECRETspa' --regex | field "r['success'], r['code'], r['focused']['title']")" "False focus_changed None"
check "nor a step's condition" "$(echo '{"actions": [{"action": "wait", "duration": 0, "if": {"window": {"title": "^SPA .ECRETspa", "regex": true}, "timeout": 0.5}}], "compact": false}' | ag batch | field "r['success'], r['results'][0].get('skipped')")" "True True"
check "no title in the session's get_tree" "$(in_session $M -t get_tree | tee "$work/session-tree" | grep -c SECRET)" 0
check "but a placeholder" "$(grep -c 'hidden: a secret was typed' "$work/session-tree")" 1
check "nor in its window list (foreign-toplevel)" "$(in_session $F list | tee "$work/session-list" | grep -c SECRET)" 0
check "grim inside the session gets it covered" "$(in_session grim "$work/grim.png" && covered "$work/grim.png" 640 400)" yes
kill $ipc_events $toplevel_events 2>/dev/null
check "nor in its window events" "$(cat "$work/session-events" "$work/session-toplevels" | grep -c SECRET)" 0
check "which did tell of title changes" "$(grep -c '"change":"title"' "$work/session-events" | awk '{ print ($1 > 0) }')" 1
# Leaving the page for another document lifts it.
ag key ctrl+l >/dev/null
ag type "https://example.test:$HTTPS_PORT/dashboard
" >/dev/null
wait_for '[ "$(ag screenshot -o "$work/spa-left.png" | field "\"redacted\" in r")" = False ]'
check "screenshots show it once another page is shown" "$(ag screenshot -o "$work/spa-left.png" | field "r['success'], 'redacted' in r")" "True False"
# Pictures other programs take keep it covered while the browser may bring the page back from its cache.
check "grim inside the session still covers it, as the page may come back" "$(in_session grim "$work/grim-after.png" && covered "$work/grim-after.png" 640 400)" yes

echo "== a page lifted by elements, back from the browser's cache"
# elements sees the page gone and lifts its guard; going back brings the page, with what was typed, before ri3-agent
# looks again: pictures that other programs take still cover the window.
nav "https://example.test:$HTTPS_PORT/echo-login?to=dashboard&cache=1" "Echo Login"
ag focus_element --role "password text" >/dev/null
check "typed into a page that shows it" "$(ag type --command --expect-domain example.test --expect-password printf SECRETcache | field "r['success']")" True
before=$(events "print(sum(e.startswith('/load/dashboard') for e in ev))")
ag click_element --role button --name Continue >/dev/null
wait_for '[ "$(events "print(sum(e.startswith(\"/load/dashboard\") for e in ev))")" -gt "$before" ]'
sleep 0.5
check "elements sees the page gone, which lifts its guard" "$(ag elements | field "r['success']") $(ag session_status | field "len(r['secret_guards']), len(r['retired_guards']) > 0")" "True 0 True"
echo_loads=$(events "print(sum(e.startswith('/load/echo-login') for e in ev))")
ag key alt+Left >/dev/null
sleep 1.5
if [ "$(events "print(sum(e.startswith('/load/echo-login') for e in ev))")" = "$echo_loads" ]; then
    check "grim inside the session covers the page back from the cache" "$(in_session grim "$work/grim-cache.png" && magenta "$work/grim-cache.png") $(covered "$work/grim-cache.png" 640 400)" "none yes"
    check "and ri3-agent's screenshot, which puts the guard back up" "$(ag screenshot -o "$work/cache.png" | field "'redacted' in r") $(magenta "$work/cache.png")" "True none"
else
    echo "note: the browser loaded the page anew instead of from its cache; not tested"
fi

echo "== a browser that does not answer"
nav "https://example.test:$HTTPS_PORT/echo-login?to=dashboard&stop=1" "Echo Login"
ag focus_element --role "password text" >/dev/null
check "typed into a page that shows it" "$(ag type --command --expect-domain example.test --expect-password printf SECRETstop | field "r['success']")" True
before=$(events "print(sum(e.startswith('/load/dashboard') for e in ev))")
ag click_element --role button --name Continue >/dev/null
wait_for '[ "$(events "print(sum(e.startswith(\"/load/dashboard\") for e in ev))")" -gt "$before" ]'
sleep 0.5
chr_pid=$(ag windows | field "next(w['pid'] for w in r['windows'] if w['id'] == $chr_win_id)")
kill -STOP "$chr_pid"
set -- $(timed_shot "$work/stopped.png")
echo "     a screenshot while the browser does not answer: $1 ms"
check "a picture at once while the browser does not answer, the window covered" "$2 $3 $([ "$1" -lt 1000 ] && echo fast)" "True 1 fast"
start=$(date +%s%3N); ag zoom 0 0 400 300 -o "$work/stopped-zoom.png" >"$work/zoom.json"; end=$(date +%s%3N)
echo "     a zoom while the browser does not answer: $((end - start)) ms"
check "and a zoom" "$(field "r['success'], r.get('redacted') == [$chr_win_id]" <"$work/zoom.json") $([ $((end - start)) -lt 1000 ] && echo fast)" "True True fast"
check "neither shows the page" "$(magenta "$work/stopped.png")" none
kill -CONT "$chr_pid"
wait_for '[ "$(ag screenshot -o "$work/resumed.png" | field "\"redacted\" in r")" = False ]'
check "once it answers again, the window is shown" "$(ag screenshot -o "$work/resumed.png" | field "r['success'], 'redacted' in r")" "True False"

echo "== a lifted guard is for every window of the browser, also after its own window closed"
# The page may come back in any window of its browser (a tab dragged out, or restored in another window).
ag launch "$chromium --new-window https://example.test:$HTTPS_PORT/echo-login?to=dashboard&proc=1" >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 3 ]'
second=$(ag windows | field "max(w['id'] for w in r['windows'])")
wait_for 'ag elements --role "password text" | grep -q Password'
ag focus_element --role "password text" >/dev/null
check "typed into a page in a second window" "$(ag type --command --expect-domain example.test --expect-password printf SECRETproc | field "r['success']")" True
before=$(events "print(sum(e.startswith('/load/dashboard') for e in ev))")
ag click_element --role button --name Continue >/dev/null
wait_for '[ "$(events "print(sum(e.startswith(\"/load/dashboard\") for e in ev))")" -gt "$before" ]'
sleep 0.5
check "the screenshot after the login shows it and lifts the guard" "$(ag screenshot -o "$work/proc.png" | field "'redacted' in r") $(ag session_status | field "len(r['secret_guards']), len(r['retired_guards']) > 0")" "False 0 True"
ag i3_command "[con_id=$chr_win_id] focus" >/dev/null
sleep 0.3
check "grim covers the browser's other window" "$(in_session grim "$work/grim-other.png" && covered "$work/grim-other.png" 640 400)" yes
ag i3_command "[con_id=$second] kill" >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 2 ]'
sleep 0.3
check "the lifted guard outlives its window" "$(ag session_status | field "len(r['retired_guards']) > 0")" True
check "grim still covers the browser" "$(in_session grim "$work/grim-closed.png" && covered "$work/grim-closed.png" 640 400)" yes
chr_title() { python3 -c "import json, sys
def find(n):
    return n['name'] if n.get('id') == $chr_win_id else next(filter(None, map(find, n['nodes'] + n['floating_nodes'])), None)
print(find(json.load(sys.stdin)))"; }
check "and the session's get_tree has no title of it" "$(in_session $M -t get_tree | chr_title)" "(hidden: a secret was typed into this app)"
check "while ri3-agent's screenshot shows it, and its windows the title" "$(ag screenshot -o "$work/proc-agent.png" | field "'redacted' in r") $(ag windows | field "[w['title'] is not None for w in r['windows'] if w['id'] == $chr_win_id]")" "False [True]"
start=$(date +%s%3N); ag windows >/dev/null; end=$(date +%s%3N)
echo "     windows with a lifted guard: $((end - start)) ms"
ag unlock_screenshots >/dev/null
check "unlock_screenshots ends it for grim and get_tree too" "$(in_session grim "$work/grim-unlocked.png" && covered "$work/grim-unlocked.png" 640 400) $(in_session $M -t get_tree | chr_title | grep -c hidden)" "no 0"

echo "== right after the click, never the old page"
# A screenshot taken at once after leaving the page (only the usual moment to settle): it shows the window if the new
# page finished loading, else covers it; never the old page.
for to in dashboard r302 jsredirect; do
    shown=0 covered_n=0 old=0
    for i in 1 2 3 4 5; do
        nav "https://example.test:$HTTPS_PORT/echo-login?to=$to&quick=$i" "Echo Login"
        ag focus_element --role "password text" >/dev/null
        ag type --command --expect-domain example.test --expect-password printf SECRETquick >/dev/null
        ag click_element --role button --name Continue >/dev/null
        ag screenshot -o "$work/quick.png" >"$work/quick.json"
        if [ "$(field "'redacted' in r" <"$work/quick.json")" = True ]; then covered_n=$((covered_n + 1)); else shown=$((shown + 1)); fi
        [ "$(magenta "$work/quick.png")" = none ] || old=$((old + 1))
    done
    echo "     right after the click ($to): window shown $shown of 5, covered $covered_n, old page in $old"
    check "right after the click ($to) never the old page" "$old" 0
done

echo "== pictures after a secret come at once"
set -- $(timed_shot "$work/plain.png")
echo "     a screenshot without any secret: $1 ms"
# What settling costs right after typing, also without a secret: the pictures below after typing wait as long.
nav "https://example.test:$HTTPS_PORT/echo-login?to=dashboard&plain=1" "Echo Login"
ag focus_element --role "password text" >/dev/null
ag type plain >/dev/null
set -- $(timed_shot "$work/plain-typed.png")
echo "     a screenshot right after typing, without a secret: $1 ms"
for to in dashboard animated; do
    nav "https://example.test:$HTTPS_PORT/echo-login?to=$to" "Echo Login"
    ag focus_element --role "password text" >/dev/null
    check "typed into a page that shows it ($to)" "$(ag type --command --expect-domain example.test --expect-password printf SECRETecho | field "r['success']")" True
    set -- $(timed_shot "$work/echo-on.png")
    echo "     a screenshot of the page itself: $1 ms"
    check "on the page itself a picture comes at once, with the window covered" "$2 $3 $([ "$1" -lt 1500 ] && echo fast)" "True 1 fast"
    check "and without what the page shows" "$(magenta "$work/echo-on.png")" none
    others "on the page itself ($to)"
    before=$(loaded "/$to")
    ag click_element --role button --name Continue >/dev/null
    wait_for '[ "$(loaded "/$to")" -gt "$before" ]'
    sleep 1
    if [ "$to" = animated ]; then
        # A page that never stops drawing: a settled picture waits as long as settling may (2 s), with a secret or
        # without. At once (`--settle none`) is what the looks cost.
        set -- $(timed_shot "$work/echo-after.png" --settle none)
        echo "     the first screenshot after the login ($to page, --settle none): $1 ms"
        check "after the login the first picture comes at once and shows the window ($to)" "$2 $3 $([ "$1" -lt 1500 ] && echo fast)" "True 0 fast"
        check "the new page, not the old one" "$(magenta "$work/echo-after.png")" none
        set -- $(timed_shot "$work/echo-after.png")
        echo "     a settled screenshot of it: $1 ms ($(field "r.get('settled')" <"$work/shot.json"))"
        check "a settled one waits only for the settling, and shows the window" "$2 $3 $([ "$1" -lt 3000 ] && echo fast)" "True 0 fast"
    else
        set -- $(timed_shot "$work/echo-after.png")
        echo "     the first screenshot after the login ($to page): $1 ms"
        check "after the login the first picture comes at once and shows the window ($to)" "$2 $3 $([ "$1" -lt 1500 ] && echo fast)" "True 0 fast"
        check "the new page, not the old one" "$(magenta "$work/echo-after.png")" none
    fi
    others "after the login ($to)"
done
# Right after the click, as a batch does it.
nav "https://example.test:$HTTPS_PORT/echo-login?to=dashboard&batch=1" "Echo Login"
ag focus_element --role "password text" >/dev/null
start=$(date +%s%3N)
echo '{"actions": [{"action": "type", "from_command": ["printf", "SECRETecho"], "expect_domain": "example.test", "expect_password": true},
    {"action": "click_element", "role": "button", "name": "Continue"}], "screenshot": true}' | ag batch -o "$work/echo-batch.png" >"$work/echo-batch.json"
end=$(date +%s%3N)
echo "     a batch that logs in and ends with a screenshot: $((end - start)) ms"
check "a login batch ends with a picture" "$(field "r['success'], 'file' in r" <"$work/echo-batch.json")" "True True"
check "which never shows the old page" "$(magenta "$work/echo-batch.png")" none
# In a terminal, once unlocked.
ag launch "foot -T term sh -c 'stty -echo; cat >/dev/null'" >/dev/null
wait_for 'ag windows | grep -q "\"term\""'
sleep 0.3
check "typed into a terminal" "$(ag type --command --expect-title term printf SECRETterm | field "r['success']")" True
set -- $(timed_shot "$work/term-on.png")
echo "     a screenshot with the terminal still guarded: $1 ms"
check "a picture at once, the terminal covered" "$2 $3 $([ "$1" -lt 1500 ] && echo fast)" "True 1 fast"
ag unlock_screenshots >/dev/null
set -- $(timed_shot "$work/term-off.png")
echo "     a screenshot after unlock_screenshots: $1 ms"
check "after unlock_screenshots at once and whole" "$2 $3 $([ "$1" -lt 1500 ] && echo fast)" "True 0 fast"
ag i3_command '[title="^term$"] kill' >/dev/null
wait_for '! ag windows | grep -q "\"term\""'

echo "== every way to take a picture covers the page"
nav "https://example.test:$HTTPS_PORT/echo-login?to=dashboard&modes=1" "Echo Login"
ag focus_element --role "password text" >/dev/null
check "typed into a page that shows it" "$(ag type --command --expect-domain example.test --expect-password printf SECRETmodes | field "r['success']")" True
for mode in reaction input none; do
    ag screenshot -o "$work/mode.png" --settle $mode >"$work/mode.json"
    ag zoom 0 0 1280 800 --settle $mode -o "$work/mode-zoom.png" >"$work/mode-zoom.json"
    check "a screenshot and a zoom with --settle $mode cover it" "$(field "r['success'], r.get('redacted') == [$chr_win_id]" <"$work/mode.json") $(field "r['success'], r.get('redacted') == [$chr_win_id]" <"$work/mode-zoom.json") $(magenta "$work/mode.png") $(magenta "$work/mode-zoom.png")" "True True True True none none"
    # Typing more makes the page draw it, which ends the wait for a change there.
    echo '{"actions": [{"action": "key", "text": "x"}, {"action": "wait_for_change", "region": [0, 0, 1280, 800], "timeout": 2}],
        "zoom": [0, 0, 1280, 800], "settle": "'$mode'"}' | ag batch -o "$work/mode-batch.png" >"$work/mode-batch.json"
    check "a batch that waits for a change in a region and ends with a zoom ($mode) covers it" "$(field "r['success'], r.get('redacted') == [$chr_win_id]" <"$work/mode-batch.json") $(magenta "$work/mode-batch.png")" "True True none"
done
ag unlock_screenshots >/dev/null

echo "== no secrets into X11 windows"
# Xwayland keeps their titles for X11 tools (wmctrl -l), where ri3 cannot hide what a program puts there.
: >"$work/x11-typed"
ag launch "xterm -T x11-term -e sh -c 'stty -echo -icanon; cat >$work/x11-typed'" >/dev/null
wait_for 'ag windows | grep -q "\"x11-term\""'
sleep 0.3
check "an X11 window says so" "$(ag windows | field "[w['x11'] for w in r['windows'] if w['title']=='x11-term']")" "[True]"
check "a secret into it is refused" "$(ag type --command --expect-title x11-term printf SECRETx11 | field "r['success'], r['code']")" "False x11_unsupported"
sleep 0.3
check "and it got nothing" "$(cat "$work/x11-typed")" ""
ag i3_command '[title="^x11-term$"] kill' >/dev/null
wait_for '! ag windows | grep -q "\"x11-term\""'

echo "== two windows of one browser with the same title"
# (A query of its own, as the address bar would complete /login to /login-nav, which it has seen.)
nav "https://example.test:$HTTPS_PORT/login?twin=1" "Login example.test"
seen=$(events "print(len(ev))")
ag launch "$chromium --new-window https://example.test:$HTTPS_PORT/login?autofocus=1" >/dev/null
wait_for '[ "$(ag windows | field "sum(w[\"title\"] == \"Login example.test - Chromium\" for w in r[\"windows\"])")" = 2 ]'
sleep 0.5
check "a secret is refused when the window cannot be told apart" "$(ag type --command --expect-domain example.test --expect-password printf SECRETtwin | field "r['success'], r['code']")" "False ambiguous_window"
ag key ctrl+w >/dev/null
wait_for '[ "$(ag windows | field "len(r[\"windows\"])")" = 2 ]'
check "nothing was typed into either" "$(events "print(len(ev))")" "$seen"

echo "== bounds and plain http"
nav "https://example.test:$HTTPS_PORT/big-tree" "Big Tree"
# (A browser busy with a large page may not answer in time whether a page lifted before came back: refused then.)
wait_for '[ "$(ag elements --role button | field "r[\"success\"]")" = True ]'
check "large tree bounded and truncated" "$(ag elements --role button | field "r['success'], r['truncated'], r['count'] <= 100")" "True True True"

# Plain HTTP rejected by default, allowed only for explicit http://localhost / http://127.0.0.1.
nav "http://127.0.0.1:$HTTP_PORT/login" "Login 127.0.0.1"
ag focus_element --role "password text" >/dev/null
check "http rejected without explicit localhost allowance" "$(ag type --command --expect-domain 127.0.0.1 --expect-password printf SECRETnope | field "r['success'], r['code']")" "False domain_mismatch"
check "explicit expect_url http://127.0.0.1 allowed" "$(ag type --command --expect-url "http://127.0.0.1:$HTTP_PORT/login" --expect-password printf SECRETlocal | field "r['success']")" True

echo "== MCP accessibility tools"
python3 - "$R" "$HTTP_PORT" "$log" <<'PY'
import json, subprocess, sys
server = subprocess.Popen([sys.argv[1], "mcp", "--session", "a11y"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
log = open(sys.argv[3], "a")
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
for req in ("elements", "click_element", "focus_element", "set_text", "unlock_screenshots"):
    assert req in names, f"missing MCP tool {req}"
assert call("unlock_screenshots")["success"]
els = call("elements", interactive=True)
assert els["success"] and els["a11y"] and any(e["role"] == "password text" for e in els["elements"]), els
foc = call("focus_element", role="password text")
assert foc["success"], foc
untargeted = call("type", from_command=["printf", "SECRETmcpnone"])
assert untargeted["code"] == "invalid_params", untargeted
plain = call("type", text="x", expect_domain="example.test")
assert plain["code"] == "invalid_params", plain
typed = call("type", from_command=["printf", "SECRETmcp"], expect_url=f"http://127.0.0.1:{sys.argv[2]}/login", expect_password=True)
assert typed["success"], typed
shot = call("screenshot")
assert shot["success"] and shot.get("redacted"), shot
print("ok   MCP tools elements/focus_element/type+expect_url/unlock_screenshots: True")
server.terminate()
PY

check "no secret in anything the agent got" "$(grep -c SECRET "$log")" 0

echo "== cleanup"
check "session stops cleanly" "$($R session stop a11y | field "r['success']")" True
kill "$SRV_PID" "$USER_GTK_PID" 2>/dev/null || true
rm -rf "$work"
echo "== $fails failures"
$M exit >/dev/null
