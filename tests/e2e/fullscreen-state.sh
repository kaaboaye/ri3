#!/bin/sh
# Who made a Wayland window fullscreen decides what it is told. The `fullscreen` command gives it the whole monitor and
# leaves it in its usual state (tiled), so apps keep their tabs and toolbars as X11 apps did under i3; only a window that
# asks itself is told it is fullscreen. Under ri3-session (see run-all.sh), which keeps the window while ri3 restarts:
# none of it changes then.
M=/src/target/debug/ri3-msg
T=/src/target/debug/examples/test_client
DIR=$(mktemp -d /dev/shm/ri3-fullscreen-state.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
tree() { $M -t get_tree | python3 /src/tests/e2e/places.py; }
run() { $M "$1" >/dev/null; }
# The client prints each configure it gets: `<w>x<h>`, and ` fullscreen` if it is told so. And `focus`, not looked at.
sizes() { tr -d '\0' <"$DIR/sizes" | grep -v focus; } # emptied while the client writes it, it begins with zeros
told() { sizes | tail -n 1; }
# What the client is told after doing something: an order to it (`enter`, `leave`) or a command to ri3.
after() { # order|command what
    : >"$DIR/sizes"
    if [ "$1" = order ]; then echo "$2" >&3; else run "$2"; fi
    # Generous: right after a restart, on a busy machine, the answer may take seconds.
    for _ in $(seq 100); do [ -s "$DIR/sizes" ] && break; sleep 0.1; done
    sleep 0.2
    sizes | tr '\n' ','
}
restart() { # afterwards told() is what the new ri3 told the window
    : >"$DIR/sizes"
    $M restart >/dev/null
    sleep 2
    # The tree has the window's place before the window is back: it is back once it has its first configure.
    for _ in $(seq 100); do [ -s "$DIR/sizes" ] && break; sleep 0.1; done
    sleep 0.3
}
covers() { tree | grep -c 'client\*(1280x720+1280+0)'; }
# What IPC clients see: i3's `fullscreen_mode` of the client's container.
mode() {
    $M -t get_tree | python3 -c "
import json, sys
def f(n): return n if n['name'] == 'client' else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
print(f(json.load(sys.stdin))['fullscreen_mode'])"
}

run 'workspace 3'
foot -T left sh -c 'exec sleep 120' &
for _ in $(seq 50); do tree | grep -q left && break; sleep 0.1; done
mkfifo "$DIR/orders"
$T fullscreen client <"$DIR/orders" >"$DIR/sizes" &
exec 3>"$DIR/orders"
for _ in $(seq 50); do tree | grep -q client && break; sleep 0.1; done
sleep 0.3
tile=$(told)
check "a window in a tile" "$(tree)" "3: left client*"

# The command.
check "the command gives it the whole monitor, not the state" "$(after command 'fullscreen toggle')" "1280x720,"
check "it covers the monitor" "$(covers)" 1
check "IPC clients see a fullscreen container" "$(mode)" 1
check "the window leaving what it was not told is answered" "$(after order leave)" "1280x720,"
check "and changes nothing" "$(covers)" 1
check "asking in the command's fullscreen tells it" "$(after order enter)" "1280x720 fullscreen,"
check "leaving that gets back to the command's" "$(after order leave)" "1280x720,"
check "which still covers the monitor" "$(covers)" 1
after order enter >/dev/null
check "the command ends both" "$(after command 'fullscreen toggle')" "$tile,"
check "and the window is back in its tile" "$(tree)" "3: left client*"

# The window itself.
check "a window that asks is told" "$(after order enter)" "1280x720 fullscreen,"
check "and covers the monitor" "$(covers)" 1
restart
check "a restart keeps what it was told" "$(told)" "1280x720 fullscreen"
check "and its place" "$(covers)" 1
check "the command ends it after a restart too" "$(after command 'fullscreen toggle')" "$tile,"
restart
check "another restart does not bring it back" "$(told)" "$tile"
check "nor its place" "$(tree)" "3: left client*"

# Both, over a restart.
after command 'fullscreen toggle' >/dev/null
restart
check "the command's fullscreen stays one over a restart" "$(told)" "1280x720"
check "covering the monitor" "$(covers)" 1
after order enter >/dev/null
restart
check "so does the window's in it" "$(told)" "1280x720 fullscreen"
check "and leaving it still gets back to the command's" "$(after order leave)" "1280x720,"
check "on the whole monitor" "$(covers)" 1
check "IPC clients see a fullscreen container all along" "$(mode)" 1
after command 'fullscreen disable' >/dev/null

# In tabs, where its tile is narrower and below the tab bar. Chromium places its "press Esc" notice before it has an
# answer, from the size it had (see docs/moving-from-i3.md), so the first answer has to be the whole monitor.
run '[title="^client$"] focus; split v; layout tabbed'
foot -T tab sh -c 'exec sleep 120' &
for _ in $(seq 50); do tree | grep -q 'tab client\|client tab' && break; sleep 0.1; done
run '[title="^client$"] focus'
sleep 0.3
check "a window in tabs" "$(tree)" "3: left T[client* tab]"
tab=$(told)
check "asking there is answered with the whole monitor at once" "$(after order enter)" "1280x720 fullscreen,"
check "which it covers" "$(covers)" 1
check "leaving gets it back into its tab" "$(after order leave)" "$tab,"
check "below the tab bar" "$(tree)" "3: left T[client* tab]"

exec 3>&-
run '[title="^client$"] kill'
sleep 0.5
echo "== $fails failures"
rm -rf "$DIR"
$M exit >/dev/null
