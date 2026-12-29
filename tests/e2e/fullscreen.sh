#!/bin/sh
# Fullscreen as people use it: a window in tabs next to another one, on a scaled monitor that does not start at 0,0, by
# the binding and by the window itself. What counts is the picture: the tree and the window can agree on fullscreen
# while the screen is black. Runs as an agent session (see run-all.sh), so it can type.
M=/src/target/debug/ri3-msg
A="/src/target/debug/ri3-agent --session fullscreen"
E=/src/target/e2e
T=/src/target/debug/examples/test_client
F=/src/target/debug/examples/foreign_toplevels
DIR=$(mktemp -d /dev/shm/ri3-fullscreen.XXXXXX)
fails=0
check() { # description got want
    if [ "$2" = "$3" ]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'"; fails=$((fails + 1)); fi
}
eventually() { # description want command…: checks that the command prints that before long
    what=$1 want=$2
    shift 2
    for _ in $(seq 50); do [ "$("$@")" = "$want" ] && break; sleep 0.1; done
    check "$what" "$("$@")" "$want"
}
color() { # output: the color that covers it, if one does
    grim -o "HEADLESS-$1" "$DIR/shot.png"
    python3 /src/tests/e2e/png.py "$DIR/shot.png" | sed -n 's/^[0-9x]* \([0-9a-f]*\):100%.*/\1/p'
}
tree() { $M -t get_tree | python3 /src/tests/e2e/places.py; }
run() { $M "$1" >/dev/null; }
open() { # title color
    foot -T "$1" -o "colors-dark.background=$2" -o cursor.color="$2 $2" sh -c 'printf "\033[?25l"; exec sleep 120' &
    for _ in $(seq 50); do tree | grep -q "\b$1\b" && break; sleep 0.1; done
}

run 'workspace 1'
open other 101010
run 'workspace 3'
open left aa0000
open a 00aa00
run 'split v; layout tabbed'
open b 0000aa
open c aaaa00
check "a window next to tabs" "$(tree)" "1: other 3: left T[a b c*]"

# By the binding.
$A key super+f >/dev/null
eventually "the binding makes a tab fullscreen" aaaa00 color 2
check "on its whole monitor" "$(tree)" "1: other 3: left T[a b c*(1280x720+1280+0)]"
check "the other monitor is not covered" "$(color 1)" ""
$A key super+f >/dev/null
eventually "and back" "1: other 3: left T[a b c*]" tree
check "with everything else" "$(color 2)" ""
run '[title="^a$"] fullscreen enable'
eventually "a hidden tab" 00aa00 color 2
check "comes to the front" "$(tree)" "1: other 3: left T[a*(1280x720+1280+0) b c]"
open new 00aaaa
check "a new window opens behind it" "$(color 2)" 00aa00
run 'workspace 1'
sleep 0.3
check "it waits there while the focus is elsewhere" "$(color 2)" 00aa00
run 'workspace 3; workspace 4'
sleep 0.3
check "and goes with its workspace" "$(color 2)" ""
run 'workspace 3'
eventually "and comes back with it" 00aa00 color 2
run 'fullscreen disable; [title="^new$"] kill; layout stacking; [title="^b$"] focus; fullscreen enable'
eventually "in a stack" 0000aa color 2
run 'fullscreen disable; focus parent; fullscreen enable'
sleep 0.5
check "a whole container with its titles" "$(tree)" "1: other 3: left S[a b c](1280x720+1280+0)"
run 'fullscreen disable; focus child; fullscreen enable global'
eventually "on all monitors" 0000aa color 2
check "on all monitors" "$(color 1)" 0000aa
run 'fullscreen disable; floating enable; fullscreen enable'
eventually "a floating window" 0000aa color 2
run 'fullscreen disable; floating disable; layout tabbed; [title="^left$"] focus; split v; focus right'
run '[title="^left$"] fullscreen enable'
eventually "alone in a split" aa0000 color 2
run 'fullscreen disable'

# By the window itself.
foot --fullscreen -T opens -o colors-dark.background=aa00aa -o cursor.color="aa00aa aa00aa" sh -c 'printf "\033[?25l"; exec sleep 120' &
eventually "a window that opens fullscreen" aa00aa color 2
run 'kill'
xterm -fullscreen -T x11 -bg '#305070' -fg '#305070' -cr '#305070' -e sleep 120 &
eventually "an X11 window that does" 305070 color 2
check "on its whole monitor, too" "$(tree | grep -o 'x11.*)')" "x11*(1280x720+1280+0)"
x11=$($M -t get_tree | python3 -c "
import json, sys
def f(n): return n if n['name'] == 'x11' else next(filter(None, map(f, n['nodes'] + n['floating_nodes'])), None)
print(f(json.load(sys.stdin))['window'])")
told_x11() { xprop -id "$x11" _NET_WM_STATE | grep -c FULLSCREEN; }
run 'fullscreen disable'
eventually "an X11 window hears when it ends" 0 told_x11
run 'fullscreen enable'
eventually "and that the command makes it fullscreen, as in i3" 1 told_x11
run 'kill'
run '[title="^b$"] focus'
mkfifo "$DIR/orders"
$T fullscreen client <"$DIR/orders" >"$DIR/sizes" &
exec 3>"$DIR/orders"
for _ in $(seq 50); do tree | grep -q client && break; sleep 0.1; done
sleep 0.3
# Also `focus`, once the client drew its first picture: not looked at.
sizes() { tr -d '\0' <"$DIR/sizes" | grep -v focus; } # emptied while the client writes it, it begins with zeros
size=$(sizes | tail -n 1)
answers() { sizes | tr '\n' ','; }
order() { # order: what the client is told next
    : >"$DIR/sizes"
    echo "$1" >&3
    for _ in $(seq 30); do [ -s "$DIR/sizes" ] && break; sleep 0.1; done
    sleep 0.2
    answers
}
check "a window asks for it" "$(order enter)" "1280x720 fullscreen,"
check "and is shown" "$(color 2)" 208020
check "asking again gets an answer too" "$(order enter)" "1280x720 fullscreen,"
check "it leaves" "$(order leave)" "$size,"
check "leaving again gets an answer too" "$(order leave)" "$size,"
check "asking for the other monitor" "$(order "enter HEADLESS-1")" "1280x720 fullscreen,"
eventually "moves it there with the focus" "1: other client*(1280x720+0+0) 3: V[left] T[a b c]" tree
check "and shows it there" "$(color 1)" 208020
order "enter HEADLESS-2" >/dev/null
eventually "and over to this one" 208020 color 2
$A key super+f >/dev/null
covers() { tree | grep -c 'client\*('; }
told() { tail -n 1 "$DIR/sizes" | grep -c fullscreen; }
eventually "the user can end it" 0 covers
eventually "and the window hears of it" 0 told
$F fullscreen client HEADLESS-1
eventually "a taskbar can ask for a monitor too" 208020 color 1
exec 3>&-
run '[title="^client$"] kill; workspace 3; [title="^b$"] focus'
sleep 0.5

echo "== $fails failures"
rm -rf "$DIR"
$M exit >/dev/null
