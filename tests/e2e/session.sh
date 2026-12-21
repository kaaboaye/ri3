#!/bin/sh
# An agent session keeps to itself: its services do not touch the user's, it finds the user's sockets, and nothing is
# left of it however it ends. Also what `launch` and `i3_command` report. Runs on a bus like the user's, where
# $XDG_DATA_HOME (see run-all.sh) has services that a second start would harm; here they only write down that they were
# started, and hang like the keyring does.
M=/src/target/debug/ri3-msg
R=/src/target/debug/ri3-agent
A="$R --session iso"
E=/src/target/e2e
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
field() { python3 -c "import json, sys; r = json.load(sys.stdin); print(*[$1])"; }
wait_for() { for _ in $(seq 100); do eval "$1" && return; sleep 0.1; done; echo "FAIL in vain for 10 s: $1"; fails=$((fails + 1)); }
title() { $A windows | field "next((w['title'].removesuffix(' - Chromium') for w in r['windows'] if w['app_id'] == 'chromium'), '')"; }
# Processes that have the session's directory in their environment.
processes() { grep -lsz "session-iso" /proc/[0-9]*/environ | cut -d/ -f3; }
members() { processes | wc -l; }
traces() { ls -A "$XDG_RUNTIME_DIR" "$XDG_RUNTIME_DIR/ri3" | grep -v "AGENTS.md"; }

work=$(mktemp -d /dev/shm/ri3-session.XXXXXX)
mkdir -p "$XDG_DATA_HOME/dbus-1/services"
for name in org.freedesktop.secrets org.freedesktop.Notifications org.freedesktop.impl.portal.desktop.darkman ca.desrt.dconf; do
    printf '[D-BUS Service]\nName=%s\nExec=/bin/sh -c "echo %s >>%s/started; exec sleep 60"\n' \
        "$name" "$name" "$work" >"$XDG_DATA_HOME/dbus-1/services/$name.service"
done
: >"$work/started"
# A daemon of the user's: a socket that answers.
cat >"$work/daemon.py" <<'PY'
import os, socket, sys
path, answer = sys.argv[1:]
os.makedirs(os.path.dirname(path), exist_ok=True)
if os.path.lexists(path): os.remove(path)
server = socket.socket(socket.AF_UNIX); server.bind(path); server.listen()
while True:
    client, _ = server.accept(); client.sendall(answer.encode()); client.close()
PY
cat >"$work/ask.py" <<'PY'
import os, socket, sys
client = socket.socket(socket.AF_UNIX)
try: client.connect(os.environ["XDG_RUNTIME_DIR"] + "/" + sys.argv[1]); print(client.recv(99).decode())
except OSError as err: print(err.strerror)
PY
ask() { $A launch "python3 $work/ask.py $1 >$work/answer" >/dev/null; cat "$work/answer"; }
daemon() { python3 "$work/daemon.py" "$XDG_RUNTIME_DIR/$1" "$2" & wait_for "[ -S $XDG_RUNTIME_DIR/$1 ]"; }
# The user's portal prefers dark.
python3 -m dbusmock --session org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.Settings \
    >$E/session-portal.log 2>&1 &
gdbus wait --session --timeout 10 org.freedesktop.portal.Desktop
mock() { gdbus call --session -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop -m "org.freedesktop.DBus.Mock.$@" >/dev/null; }
mock AddMethod '' ReadAll as 'a{sa{sv}}' 'ret = {"org.freedesktop.appearance": {"color-scheme": dbus.UInt32(1)}}'
daemon before.sock before
daemon darkman/control.sock "the user's"
foot -T user-window sh -c 'exec sleep 120' &
wait_for '$M -t get_tree | grep -q user-window'
traces >"$work/before"
: >$E/session-user.log

echo "== services and sockets"
$R session start iso >/dev/null
check "a socket from before the session" "$(ask before.sock)" before
daemon app/after.sock after
wait_for '[ -S "$XDG_RUNTIME_DIR/ri3/session-iso/app/after.sock" ]'
check "one of an app started later" "$(ask app/after.sock)" after
$A launch "python3 $work/daemon.py \$XDG_RUNTIME_DIR/darkman/control.sock second &" >/dev/null
check "a second daemon in the session" "$(ask darkman/control.sock)" second
check "the user's goes on" "$(python3 "$work/ask.py" darkman/control.sock)" "the user's"
$A launch "echo \$XDG_RUNTIME_DIR \$WAYLAND_DISPLAY; ls -A \$XDG_RUNTIME_DIR" | field "r['output']" >"$work/inside"
# 1Password's `op` proves who it is by its group.
check "setgid programs keep their rights" "$($A launch 'grep NoNewPrivs /proc/self/status' | field "*r['output'].split()")" "NoNewPrivs: 0"
check "no display of the user's inside" "$(grep -c "^$WAYLAND_DISPLAY\$" "$work/inside")" 0
# This ri3 runs without Xwayland (run-all.sh), so its session has no X11 either, and no X11 display of its own.
check "no X11 in the session of a ri3 without it" "$($A launch 'echo "[$DISPLAY]"' | field "r['output'].strip()")" "[]"

echo "== a browser"
echo '<title>loading</title><script>
const dark = matchMedia("(prefers-color-scheme: dark)"), show = () => document.title = dark.matches ? "dark" : "light"
dark.onchange = show; setTimeout(show, 300)</script>' >"$work/index.html"
python3 -m http.server -d "$work" -b 127.0.0.1 8471 >/dev/null 2>&1 &
start=$(date +%s)
$A launch "chromium --no-sandbox --test-type --no-first-run --disable-gpu http://127.0.0.1:8471/" >"$work/launched"
check "launch tells the window" "$(field "*[w['app_id'] for w in r['windows']]" <"$work/launched")" chromium
wait_for '[ "$(title)" = dark ]'
check "a page opens at once, in the user's colors" "$(title) $(($(date +%s) - start < 10))" "dark 1"
mock AddMethod '' ReadAll as 'a{sa{sv}}' 'ret = {"org.freedesktop.appearance": {"color-scheme": dbus.UInt32(2)}}'
mock EmitSignal org.freedesktop.portal.Settings SettingChanged ssv "[<'org.freedesktop.appearance'>, <'color-scheme'>, <uint32 2>]"
wait_for '[ "$(title)" = light ]'
check "and follows changes" "$(title)" light
check "services of the user's the session started" "$(sort -u "$work/started")" ""
check "its portal" "$(for p in $(processes); do cat "/proc/$p/comm"; done | grep xdg- | sort | tr '\n' ' ')" "xdg-desktop-por xdg-desktop-por "

echo "== launch and i3_command"
launch() { $A launch "$@" | field "r['success'], r.get('exit_status'), *(r.get('output') or '').strip().splitlines()[-1:]"; }
check "a syntax error" "$(launch 'echo (')" "False 2 /bin/sh: -c: line 1: \`echo ('"
check "no such program" "$(launch no-such-program)" "False 127 /bin/sh: line 1: no-such-program: command not found"
check "a failure" "$(launch 'echo first; echo why >&2; exit 3')" "False 3 why"
check "killed" "$(launch 'kill -9 $$')" "False 137"
check "done without a window" "$(launch 'echo fine')" "True None fine"
check "a window of a program in the background" "$($A launch 'foot -T later sh -c "exec sleep 60" &' | field "*[w['title'] for w in r['windows']]")" later
user=$($M -t get_workspaces)
check "a command" "$($A i3_command '[title="later"] focus; workspace 7' | field "r['success'], len(r['results'])")" "True 2"
check "ran in the session" "$(RI3SOCK="$XDG_RUNTIME_DIR/ri3/agent-iso.sock" $M -t get_workspaces | field "*[w['name'] for w in r if w['focused']]")" 7
check "and not in the user's ri3" "$([ "$user" = "$($M -t get_workspaces)" ] && echo same)" same
check "a wrong one" "$($A i3_command 'no such command' | field "r['success'], r['error'][:8]")" "False Expected"

echo "== stopping"
$A launch "setsid sh -c 'trap \"\" TERM HUP; while :; do sleep 1; done' &" >/dev/null
start=$(date +%s%N)
check "stop" "$($R session stop iso | field "r['success']")" True
echo "     took $((($(date +%s%N) - start) / 1000000)) ms" >&2
check "Chromium ended properly" "$(grep -o '"exit_type":"[^"]*"' "${XDG_STATE_HOME:-$HOME/.local/state}/ri3/sessions/iso/config/chromium/Default/Preferences")" '"exit_type":"Normal"'
check "processes left" "$(members)" 0
rm "$XDG_RUNTIME_DIR/app/after.sock" && rmdir "$XDG_RUNTIME_DIR/app" # the user's app
check "files left" "$(traces | diff "$work/before" -)" ""
check "sessions" "$($R session list | field "r['sessions']")" "[]"

echo "== when something crashes"
# The process that looks after the session is the last one to go, after the files.
gone() { wait_for '[ "$(pgrep -fc -- "--agent-session iso")" = 0 ]'; check "$1" "$(members)$(traces | diff "$work/before" -)" 0; }
$R session start iso >/dev/null
$A launch "foot -T x sh -c 'exec sleep 60'" >/dev/null
kill -KILL "$(pgrep -f -- '--agent iso --supervisor')"
gone "the session's ri3: nothing is left"
$R session start iso >/dev/null
$A launch "foot -T x sh -c 'exec sleep 60'" >/dev/null
kill -KILL "$(pgrep -f -- '--agent-session iso')"
wait_for '[ "$(members)" = 0 ]'
check "the process that looks after it: starts again" "$($R session start iso | field "r['success']")" True
$A i3_command exit >/dev/null
gone "exit, inside"
$R session start iso >/dev/null
$M '[class="ri3-agent" title="^iso "] kill' >/dev/null
gone "closed by the user"
for end in "$M exit" "kill -KILL \$(pgrep -f -- '--headless-outputs 640x48[0]')"; do
    mkdir -p -m 700 "$work/run"
    XDG_RUNTIME_DIR="$work/run" /src/target/debug/ri3 --backend headless --headless-outputs 640x480 --no-xwayland -c /src/tests/e2e/test.config \
        --exec "$R session start iso >$work/started; $A launch 'foot sh -c \"exec sleep 60\"' >>$work/started; $end" 2>>$E/session-user.log
    wait_for '[ "$(pgrep -fc -- "--agent-session iso")" = 0 ]'
    check "the user's ri3: $(echo "$end" | cut -d' ' -f1 | xargs basename)" "$(grep -c '"success":true' "$work/started") $(members) $(ls "$work/run/ri3" | grep -c iso)" "2 0 0"
done
long=$(printf 'a%.0s' $(seq 64))
check "a name that is too long for sockets here" "$($R session start "$long" | field "r['success'], 'too long' in r['error']")" "False True"
check "no NameLost errors when sessions end" "$(grep -c 'Failed to parse.*NameLost' "$E/session.log" "$E/session-user.log" | awk -F: '{s+=$2} END {print s}')" 0

rm -rf "$work"
echo "== $fails failures"
kill $(jobs -p) 2>/dev/null
$M exit >/dev/null
